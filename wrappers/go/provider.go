package kylindriver

/*
#include <stdlib.h>
#include "kylindriver.h"
*/
import "C"

import (
	"encoding/json"
	"math"
	"sync"
	"unsafe"
)

// ListItem is one entry of a listing, as the core serializes it.
type ListItem struct {
	Path   string  `json:"path"`
	Size   int64   `json:"size"`
	State  string  `json:"state"`
	Marker *string `json:"marker"`
	// Local reports whether the bytes are present on this device.
	Local bool `json:"local"`
}

// ListPage is the core's listing document. `Next` is empty because the core
// returns every match in one page (kd_list always answers `next: null`).
type ListPage struct {
	Items []ListItem `json:"items"`
	Next  string     `json:"next"`
}

// SyncOptions mirrors `kd_sync_options`.
type SyncOptions struct {
	// RestoreProbe re-runs the provider probe before the pass.
	RestoreProbe bool
}

// Provider is a connected provider handle. Close releases the handle; Remove
// also deletes the provider's configuration and credentials.
//
// Its native calls run inside the same counted in-flight gate the client uses
// (see client.go): begin() borrows the client slot and takes a provider slot,
// and Close/Remove wait for those slots to drain before freeing the provider, so
// a call racing a close cannot dereference a freed `kd_provider`.
type Provider struct {
	client *Client
	mu     sync.Mutex
	// drained is signalled when inFlight hits 0 so Close/Remove can wait out a
	// call that already captured ptr. Lock order is client then provider.
	drained  *sync.Cond
	inFlight int
	ptr      *C.kd_provider
	closed   bool
	// gateHook parks a counted call right after it takes the provider slot.
	// Test-only, for the same reason as the client's: to force a Close-vs-in-flight
	// interleaving deterministically.
	gateHook func()
}

// begin borrows the client gate, then takes a provider slot, and returns both
// live pointers plus a release func to defer. A non-error result keeps the
// provider pointer valid until release runs, because Close/Remove drain the
// in-flight count before freeing it.
func (p *Provider) begin() (*C.kd_client, *C.kd_provider, func(), error) {
	client, err := p.client.enter()
	if err != nil {
		return nil, nil, nil, err
	}
	p.mu.Lock()
	if p.closed || p.ptr == nil {
		p.mu.Unlock()
		p.client.retire()
		return nil, nil, nil, ErrClosed
	}
	p.inFlight++
	prov := p.ptr
	hook := p.gateHook
	p.mu.Unlock()
	if hook != nil {
		hook()
	}
	release := func() {
		p.mu.Lock()
		p.inFlight--
		if p.inFlight == 0 {
			p.drained.Broadcast()
		}
		p.mu.Unlock()
		p.client.retire()
	}
	return client, prov, release, nil
}

// Close releases the handle without deleting the provider or its credentials.
// It drains the in-flight gate before freeing, so a concurrent call on this
// provider never uses a freed pointer.
func (p *Provider) Close() error {
	p.mu.Lock()
	if p.closed {
		p.mu.Unlock()
		return nil
	}
	p.closed = true
	for p.inFlight > 0 {
		p.drained.Wait()
	}
	handle := p.ptr
	p.ptr = nil
	p.mu.Unlock()
	if handle != nil {
		C.kd_provider_free(handle)
	}
	// The handle no longer exists, so the client must stop owning this row. When
	// Close runs from Client.Close the list is already emptied, making this a
	// no-op; when a host closes one provider on a live client it stops the list
	// growing on each cycle.
	p.client.forget(p)
	return nil
}

// Remove deletes this provider's configuration and stored credentials. The core
// frees the handle on success *and* on failure, so the pointer is dropped before
// the call is examined: a returning error must not leave a dangling handle for
// Close or for the next call. The client slot is borrowed so its handle stays
// alive across disconnect, and this provider's own in-flight calls are drained
// first.
func (p *Provider) Remove() error {
	client, err := p.client.enter()
	if err != nil {
		return err
	}
	defer p.client.retire()

	p.mu.Lock()
	p.closed = true
	for p.inFlight > 0 {
		p.drained.Wait()
	}
	handle := p.ptr
	p.ptr = nil
	p.mu.Unlock()
	if handle == nil {
		return ErrClosed
	}
	err = check(C.kd_provider_disconnect(client, handle), "provider_disconnect")
	p.client.forget(p)
	return err
}

// Put writes bytes into the local store; the sync worker uploads them.
func (p *Provider) Put(path string, data []byte) error {
	client, handle, release, err := p.begin()
	if err != nil {
		return err
	}
	defer release()
	uri := C.CString(path)
	defer C.free(unsafe.Pointer(uri))
	var payload *C.uint8_t
	if len(data) > 0 {
		payload = (*C.uint8_t)(unsafe.Pointer(&data[0]))
	}
	return check(C.kd_put(client, handle, uri, payload, C.uint64_t(len(data))), "put")
}

// Get reads bytes from the local store, downloading them on a cache miss. The
// first call only asks for the length, so this is the same two-step capacity
// protocol kd_get documents — not a fixed-size buffer.
func (p *Provider) Get(path string) ([]byte, error) {
	client, handle, release, err := p.begin()
	if err != nil {
		return nil, err
	}
	defer release()
	uri := C.CString(path)
	defer C.free(unsafe.Pointer(uri))

	var needed C.uint64_t
	code := C.kd_get(client, handle, uri, nil, 0, &needed)
	if code != C.KD_E_BUFFER_TOO_SMALL && code != C.KD_OK {
		return nil, newError(code, "get")
	}
	if uint64(needed) == 0 {
		return []byte{}, nil
	}
	if uint64(needed) > math.MaxInt32 {
		// `C.GoBytes` takes an int, so a length that cannot be represented in one
		// is refused rather than silently truncated.
		return nil, &Error{Code: CodeUnsupported, Operation: "get", Message: "object too large to read in one call"}
	}
	buffer := C.malloc(C.size_t(needed))
	if buffer == nil {
		return nil, &Error{Code: CodeInternal, Operation: "get", Message: "out of memory"}
	}
	defer C.free(buffer)
	if err := check(C.kd_get(client, handle, uri, (*C.uint8_t)(buffer), needed, &needed), "get"); err != nil {
		return nil, err
	}
	return C.GoBytes(buffer, C.int(needed)), nil
}

// List returns the core's listing document for a prefix.
func (p *Provider) List(prefix string) (ListPage, error) {
	client, handle, release, err := p.begin()
	if err != nil {
		return ListPage{}, err
	}
	defer release()
	cprefix := C.CString(prefix)
	defer C.free(unsafe.Pointer(cprefix))

	var page C.kd_list_page
	var needed C.uint32_t
	code := C.kd_list(client, handle, cprefix, &page, nil, 0, &needed)
	if code != C.KD_E_BUFFER_TOO_SMALL && code != C.KD_OK {
		return ListPage{}, newError(code, "list")
	}
	if uint32(needed) == 0 {
		return ListPage{Items: []ListItem{}}, nil
	}
	if uint32(needed) > math.MaxInt32 {
		return ListPage{}, &Error{Code: CodeUnsupported, Operation: "list", Message: "listing too large to read in one call"}
	}
	buffer := C.malloc(C.size_t(needed))
	if buffer == nil {
		return ListPage{}, &Error{Code: CodeInternal, Operation: "list", Message: "out of memory"}
	}
	defer C.free(buffer)
	if err := check(C.kd_list(client, handle, cprefix, &page, (*C.char)(buffer), needed, &needed), "list"); err != nil {
		return ListPage{}, err
	}
	// Unmarshalling the exact bytes the core wrote, rather than relying on the
	// struct fields of kd_list_page, keeps this wrapper in step with the core's
	// JSON schema.
	document := C.GoBytes(buffer, C.int(needed))
	var decoded ListPage
	if err := json.Unmarshal(document, &decoded); err != nil {
		return ListPage{}, &Error{Code: CodeInternal, Operation: "list", Message: "malformed listing: " + err.Error()}
	}
	if decoded.Items == nil {
		decoded.Items = []ListItem{}
	}
	return decoded, nil
}

// Delete removes a path locally and on the provider.
func (p *Provider) Delete(path string) error {
	client, handle, release, err := p.begin()
	if err != nil {
		return err
	}
	defer release()
	uri := C.CString(path)
	defer C.free(unsafe.Pointer(uri))
	return check(C.kd_delete(client, handle, uri), "delete")
}

// Sync requests a pass now. The periodic schedule keeps running either way.
func (p *Provider) Sync(options SyncOptions) error {
	client, handle, release, err := p.begin()
	if err != nil {
		return err
	}
	defer release()
	var raw C.kd_sync_options
	raw.restore_probe = C.bool(options.RestoreProbe)
	return check(C.kd_sync(client, handle, &raw), "sync")
}

// VaultEnable turns on envelope encryption for this provider.
func (p *Provider) VaultEnable(passphrase string) error {
	return p.vault("vault_enable", passphrase, true)
}

// VaultDisable turns envelope encryption off; the passphrase must match.
func (p *Provider) VaultDisable(passphrase string) error {
	return p.vault("vault_disable", passphrase, false)
}

func (p *Provider) vault(operation, passphrase string, enable bool) error {
	client, handle, release, err := p.begin()
	if err != nil {
		return err
	}
	defer release()
	secret := C.CString(passphrase)
	defer C.free(unsafe.Pointer(secret))
	if enable {
		return check(C.kd_vault_enable(client, handle, secret), operation)
	}
	return check(C.kd_vault_disable(client, handle, secret), operation)
}

// VaultStatus reports whether encryption is on for this provider.
func (p *Provider) VaultStatus() (bool, error) {
	client, handle, release, err := p.begin()
	if err != nil {
		return false, err
	}
	defer release()
	var enabled C.bool
	if err := check(C.kd_vault_status(client, handle, &enabled), "vault_status"); err != nil {
		return false, err
	}
	return bool(enabled), nil
}
