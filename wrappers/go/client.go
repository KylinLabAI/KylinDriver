package kylindriver

/*
#cgo CFLAGS: -I${SRCDIR}/../../build/include
#cgo LDFLAGS: -L${SRCDIR}/../../target/release -L${SRCDIR}/../../target/debug -lkylindriver
#include <stdlib.h>
#include <string.h>
#include "kylindriver.h"

// Exported by callback.go. Declared here so the C side can take its address;
// the preamble below defines nothing else, because a file that uses //export
// must not carry definitions.
extern void kdGoStatusEvent(void *user, const struct kd_status_event *event);

static kd_result kd_go_status_subscribe(struct kd_client *client, void *user) {
    return kd_status_subscribe(client, (kd_status_cb)&kdGoStatusEvent, user);
}
*/
import "C"

import (
	"math"
	"strconv"
	"sync"
	"sync/atomic"
	"unsafe"
)

// StatusKind is a `kd_status_event.kind` value (§3.10).
type StatusKind int32

const (
	StatusIdle         StatusKind = 0
	StatusSyncing      StatusKind = 1
	StatusProgress     StatusKind = 2
	StatusError        StatusKind = 3
	StatusAuthRequired StatusKind = 4
)

// String is the wire name of the kind, or `unknown_<n>` for a newer core's kind.
func (k StatusKind) String() string {
	switch k {
	case StatusIdle:
		return "idle"
	case StatusSyncing:
		return "syncing"
	case StatusProgress:
		return "progress"
	case StatusError:
		return "error"
	case StatusAuthRequired:
		return "auth_required"
	default:
		return "unknown_" + strconv.Itoa(int(k))
	}
}

// StatusEvent is one decoded `kd_status_event`.
type StatusEvent struct {
	Kind       StatusKind
	ProviderID string
	Pending    uint32
	Total      uint32
	// ErrorCode is `CodeOK` when the event carries no failure.
	ErrorCode Code
	// Message is the core's own technical text; it must not reach the card's
	// headline — see PlainStatusDetail.
	Message string
}

// Config mirrors `kd_client_config`. Use DefaultConfig for the core's own
// defaults; a literal struct is taken as given for every field except
// IntervalMs, which the core applies only when it is greater than zero.
type Config struct {
	// DataDir is the local state directory. Required.
	DataDir string
	// IntervalMs is the periodic pass interval. Default 60_000. A zero does NOT
	// disable the pass: the core keeps its own 60_000 when this field is 0.
	IntervalMs uint64
	// OnReconnect starts a pass when the network comes back. Default true.
	OnReconnect bool
	// MeteredOK allows passes on a metered connection. Default true.
	MeteredOK bool
	// LogLevel is 0..4 (error, warn, info, debug, trace). Default 2.
	LogLevel int32
}

// DefaultConfig is Config with the same values `ClientConfig::new` uses, so a
// host that only wants a data directory keeps the core's behaviour.
func DefaultConfig(dataDir string) Config {
	return Config{
		DataDir:     dataDir,
		IntervalMs:  60_000,
		OnReconnect: true,
		MeteredOK:   true,
		LogLevel:    2,
	}
}

// ProviderInfo is one row of the compiled-in provider table.
type ProviderInfo struct {
	Kind        string
	Label       string
	DisplayName string
	// Available is the runtime probe result, not a compile-time flag.
	Available bool
}

// ProbeResult is `kd_provider_probe`'s answer.
type ProbeResult struct {
	Available bool
	Detail    string
}

// ConnectRequest mirrors `kd_connect_request`. Empty optional fields stay null
// in the ABI, which is what the core expects for "not supplied".
type ConnectRequest struct {
	Kind     string
	Label    string
	Endpoint string
	Username string
	Password string
}

// Client is one local-first storage client. It owns its sync worker, so Close
// must be called (a deferred Close is enough).
type Client struct {
	mu sync.Mutex
	// drained is signalled when inFlight hits 0 so Close can wait out every
	// native call that captured ptr. The mutex is never held across a *counted*
	// kd_* call: kd_client_free joins the sync worker, so holding it there would
	// deadlock the join. (OnStatus/OffStatus do hold it across kd_status_subscribe
	// and kd_status_unsubscribe — safe, because those calls neither re-enter Go nor
	// block on the join, so they just serialize with Close.) Lock order is always
	// client then provider (a provider call takes the client slot first), so the
	// two gates cannot deadlock each other.
	drained   *sync.Cond
	inFlight  int
	ptr       *C.kd_client
	closed    bool
	providers []*Provider
	// gateHook parks a counted call right after it enters the gate. Test-only:
	// it forces the Close-vs-in-flight interleaving a plain goroutine race cannot
	// reproduce, so the drain is a failable guarantee rather than a comment.
	gateHook func()

	// idMemory is C memory holding the registry id the status trampoline reads.
	// It is a C pointer, never a Go pointer, so the core may keep it.
	idMemory    unsafe.Pointer
	handler     func(StatusEvent)
	dispatching bool
	events      chan StatusEvent
	done        chan struct{}

	id uint64
}

var (
	clientIDs  atomic.Uint64
	registryMu sync.RWMutex
	registry   = map[uint64]*Client{}
)

func (c *Client) register() uint64 {
	id := clientIDs.Add(1)
	registryMu.Lock()
	registry[id] = c
	registryMu.Unlock()
	return id
}

func (c *Client) unregister() {
	registryMu.Lock()
	delete(registry, c.id)
	registryMu.Unlock()
}

func lookupClient(id uint64) *Client {
	registryMu.RLock()
	client := registry[id]
	registryMu.RUnlock()
	return client
}

// NewClient creates the client and its data directory.
func NewClient(cfg Config) (*Client, error) {
	if cfg.DataDir == "" {
		return nil, &Error{Code: CodeInvalidArg, Operation: "client_new", Message: "DataDir is required"}
	}
	dir := C.CString(cfg.DataDir)
	defer C.free(unsafe.Pointer(dir))

	var raw C.kd_client_config
	raw.data_dir = dir
	raw.interval_ms = C.uint64_t(cfg.IntervalMs)
	raw.on_reconnect = C.bool(cfg.OnReconnect)
	raw.metered_ok = C.bool(cfg.MeteredOK)
	raw.log_level = C.int32_t(cfg.LogLevel)

	var handle *C.kd_client
	if err := check(C.kd_client_new(&raw, &handle), "client_new"); err != nil {
		return nil, err
	}
	if handle == nil {
		// The core answered OK without a handle. Treat it as the internal error
		// it is instead of handing the host a nil client.
		return nil, &Error{Code: CodeInternal, Operation: "client_new", Message: "core returned no handle"}
	}

	c := &Client{
		ptr:    handle,
		events: make(chan StatusEvent, 64),
		done:   make(chan struct{}),
	}
	c.drained = sync.NewCond(&c.mu)
	c.id = c.register()
	return c, nil
}

// Version is the packed core version (`0x00MMmmpp`).
func Version() uint32 {
	return uint32(C.kd_version())
}

// ErrorMessage is the core's static text for a code.
func ErrorMessage(code Code) string {
	return C.GoString(C.kd_error_message(C.kd_result(code)))
}

// Close frees the providers this client still owns, then the client itself.
// `kd_client_free` joins the sync worker, so no callback can run afterwards.
//
// Close drains the in-flight gate first: it marks the client closed (so later
// calls are refused) and waits for every native call that already captured the
// pointer to retire, then frees OUTSIDE the lock. A concurrent call therefore
// never dereferences a freed handle.
func (c *Client) Close() error {
	c.mu.Lock()
	if c.closed {
		c.mu.Unlock()
		return nil
	}
	c.closed = true
	for c.inFlight > 0 {
		c.drained.Wait()
	}
	providers := c.providers
	c.providers = nil
	handle := c.ptr
	c.ptr = nil
	c.handler = nil
	c.unregister()
	c.mu.Unlock()

	var firstErr error
	for _, provider := range providers {
		if err := provider.Close(); err != nil && firstErr == nil {
			firstErr = err
		}
	}
	if handle != nil {
		// Best effort: a failing unsubscribe must not keep the client alive.
		_ = C.kd_status_unsubscribe(handle)
		C.kd_client_free(handle)
	}
	close(c.done)
	if c.idMemory != nil {
		C.free(c.idMemory)
		c.idMemory = nil
	}
	return firstErr
}

// enter marks a native call in flight and returns the live core pointer, or
// ErrClosed once Close has begun. Every caller must pair a non-error result with
// a deferred retire(); the returned pointer stays valid until then, because
// Close waits for the in-flight count to drain before freeing it.
func (c *Client) enter() (*C.kd_client, error) {
	c.mu.Lock()
	if c.closed || c.ptr == nil {
		c.mu.Unlock()
		return nil, ErrClosed
	}
	c.inFlight++
	handle := c.ptr
	hook := c.gateHook
	c.mu.Unlock()
	if hook != nil {
		hook()
	}
	return handle, nil
}

// retire releases one in-flight call, waking Close when the last one finishes.
func (c *Client) retire() {
	c.mu.Lock()
	c.inFlight--
	if c.inFlight == 0 {
		c.drained.Broadcast()
	}
	c.mu.Unlock()
}

// forget drops a provider the client no longer owns because its handle was just
// freed. Without it the list grows on every Connect/Remove cycle; Close still
// iterates a snapshot taken under the lock, so this never races that teardown.
func (c *Client) forget(p *Provider) {
	c.mu.Lock()
	defer c.mu.Unlock()
	for index, existing := range c.providers {
		if existing == p {
			c.providers = append(c.providers[:index], c.providers[index+1:]...)
			return
		}
	}
}

// Providers lists the compiled-in providers, `available` already resolved by
// the runtime probe.
func (c *Client) Providers() ([]ProviderInfo, error) {
	handle, err := c.enter()
	if err != nil {
		return nil, err
	}
	defer c.retire()
	var count C.uint32_t
	if err := check(C.kd_provider_count(handle, &count), "provider_count"); err != nil {
		return nil, err
	}
	rows := make([]ProviderInfo, 0, int(count))
	for index := C.uint32_t(0); index < count; index++ {
		var info C.kd_provider_info
		if err := check(C.kd_provider_info_get(handle, index, &info), "provider_info"); err != nil {
			return nil, err
		}
		rows = append(rows, ProviderInfo{
			Kind:        C.GoString(&info.kind[0]),
			Label:       C.GoString(&info.label[0]),
			DisplayName: C.GoString(&info.display_name[0]),
			Available:   bool(info.available),
		})
	}
	return rows, nil
}

// Probe asks the core whether a provider can be used right now.
func (c *Client) Probe(kind string) (ProbeResult, error) {
	handle, err := c.enter()
	if err != nil {
		return ProbeResult{}, err
	}
	defer c.retire()
	ckind := C.CString(kind)
	defer C.free(unsafe.Pointer(ckind))
	var out C.kd_probe_result
	if err := check(C.kd_provider_probe(handle, ckind, &out), "provider_probe"); err != nil {
		return ProbeResult{}, err
	}
	return ProbeResult{Available: bool(out.available), Detail: C.GoString(&out.detail[0])}, nil
}

// Connect stores the provider's configuration and returns its handle. The
// provider is owned by the client: Close on either releases it.
func (c *Client) Connect(request ConnectRequest) (*Provider, error) {
	handle, err := c.enter()
	if err != nil {
		return nil, err
	}
	defer c.retire()
	kind := C.CString(request.Kind)
	defer C.free(unsafe.Pointer(kind))
	var raw C.kd_connect_request
	raw.kind = kind
	var cleaned []*C.char
	freeOpt := func(value string, slot **C.char) {
		if value == "" {
			return
		}
		allocated := C.CString(value)
		*slot = allocated
		cleaned = append(cleaned, allocated)
	}
	freeOpt(request.Label, &raw.label)
	freeOpt(request.Endpoint, &raw.endpoint)
	freeOpt(request.Username, &raw.username)
	freeOpt(request.Password, &raw.password)
	defer func() {
		for _, allocated := range cleaned {
			C.free(unsafe.Pointer(allocated))
		}
	}()

	var out *C.kd_provider
	if err := check(C.kd_provider_connect(handle, &raw, &out), "provider_connect"); err != nil {
		return nil, err
	}
	provider := &Provider{client: c, ptr: out}
	provider.drained = sync.NewCond(&provider.mu)
	c.mu.Lock()
	if c.closed {
		// Close marked the client closed while this connect ran (it is waiting on
		// the in-flight count this call holds), and it emptied c.providers before
		// waiting. This handle is in nobody's list, so free it here rather than
		// leak it or append it to a list about to be freed.
		c.mu.Unlock()
		C.kd_provider_free(out)
		return nil, ErrClosed
	}
	c.providers = append(c.providers, provider)
	c.mu.Unlock()
	return provider, nil
}

// OAuthStart builds the PKCE authorize URL. The core answers the first call
// with KD_E_BUFFER_TOO_SMALL and the needed length, so this is one checked
// retry rather than a fixed-size guess.
func (c *Client) OAuthStart(kind string) (string, error) {
	handle, err := c.enter()
	if err != nil {
		return "", err
	}
	defer c.retire()
	ckind := C.CString(kind)
	defer C.free(unsafe.Pointer(ckind))

	var needed C.uint32_t
	code := C.kd_provider_oauth_start(handle, ckind, nil, 0, &needed)
	if code != C.KD_E_BUFFER_TOO_SMALL && code != C.KD_OK {
		return "", newError(code, "oauth_start")
	}
	if needed == 0 {
		return "", nil
	}
	if uint32(needed) > math.MaxInt32 {
		// `C.GoStringN` takes an int, so a length that cannot be represented in
		// one is refused rather than truncated.
		return "", &Error{Code: CodeUnsupported, Operation: "oauth_start", Message: "url too long to read"}
	}
	buffer := C.malloc(C.size_t(needed))
	if buffer == nil {
		return "", &Error{Code: CodeInternal, Operation: "oauth_start", Message: "out of memory"}
	}
	defer C.free(buffer)
	if err := check(C.kd_provider_oauth_start(handle, ckind, (*C.char)(buffer), needed, &needed), "oauth_start"); err != nil {
		return "", err
	}
	return C.GoStringN((*C.char)(buffer), C.int(needed)), nil
}

// OAuthComplete finishes the PKCE exchange for the redirect URL the browser
// handed back.
func (c *Client) OAuthComplete(redirectURL string) error {
	handle, err := c.enter()
	if err != nil {
		return err
	}
	defer c.retire()
	url := C.CString(redirectURL)
	defer C.free(unsafe.Pointer(url))
	return check(C.kd_provider_oauth_complete(handle, url), "oauth_complete")
}

// QueueStats is the offline queue depth and the age of its oldest entry (0 when
// empty).
func (c *Client) QueueStats() (pending uint32, oldestMs uint64, err error) {
	handle, err := c.enter()
	if err != nil {
		return 0, 0, err
	}
	defer c.retire()
	var outPending C.uint32_t
	var outOldest C.uint64_t
	if err := check(C.kd_queue_stats(handle, &outPending, &outOldest), "queue_stats"); err != nil {
		return 0, 0, err
	}
	return uint32(outPending), uint64(outOldest), nil
}

// OnStatus subscribes to status events. The handler runs on this wrapper's own
// goroutine, in enqueue order, never on the core's worker thread — a handler
// that calls back into the client therefore cannot deadlock against the pass it
// is reporting. A slow handler drops events once 64 are queued; the card is a
// state display, and `LastStatus` always returns the newest event.
func (c *Client) OnStatus(handler func(StatusEvent)) error {
	if handler == nil {
		return &Error{Code: CodeInvalidArg, Operation: "status_subscribe", Message: "handler is nil"}
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.closed || c.ptr == nil {
		return ErrClosed
	}
	if c.idMemory == nil {
		memory := C.malloc(C.size_t(unsafe.Sizeof(C.uintptr_t(0))))
		if memory == nil {
			return &Error{Code: CodeInternal, Operation: "status_subscribe", Message: "out of memory"}
		}
		*(*C.uintptr_t)(memory) = C.uintptr_t(c.id)
		c.idMemory = memory
	}
	c.handler = handler
	if !c.dispatching {
		c.dispatching = true
		go c.dispatch()
	}
	if err := check(C.kd_go_status_subscribe(c.ptr, c.idMemory), "status_subscribe"); err != nil {
		c.handler = nil
		return err
	}
	return nil
}

// OffStatus stops delivery and drops whatever the trampoline had already
// queued. The core's own unsubscribe is go-forward only; this wrapper's queue is
// drained here so a dispatcher that was blocked inside a slow handler cannot
// hand those events to the next OnStatus.
func (c *Client) OffStatus() error {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.closed || c.ptr == nil {
		return ErrClosed
	}
	c.handler = nil
	// A dispatcher parked in `handler` may leave entries behind; without this
	// drain they would reach the next subscriber of this client.
drain:
	for {
		select {
		case <-c.events:
		default:
			break drain
		}
	}
	return check(C.kd_status_unsubscribe(c.ptr), "status_unsubscribe")
}

// LastStatus is the most recent event the core retained. It reports
// ErrNotFound before the first event, which is what an attaching host needs to
// distinguish "idle" from "no news yet".
func (c *Client) LastStatus() (StatusEvent, error) {
	handle, err := c.enter()
	if err != nil {
		return StatusEvent{}, err
	}
	defer c.retire()
	var raw C.kd_status_event
	if err := check(C.kd_status_last(handle, &raw), "status_last"); err != nil {
		return StatusEvent{}, err
	}
	return decodeEvent(&raw), nil
}

func (c *Client) dispatch() {
	for {
		select {
		case <-c.done:
			return
		case event := <-c.events:
			c.mu.Lock()
			handler := c.handler
			c.mu.Unlock()
			if handler == nil {
				continue
			}
			// No lock is held here: the handler may call OffStatus, Retry or
			// Close, all of which take it.
			handler(event)
		}
	}
}

func decodeEvent(raw *C.kd_status_event) StatusEvent {
	return StatusEvent{
		Kind:       StatusKind(raw.kind),
		ProviderID: C.GoString(&raw.provider_id[0]),
		Pending:    uint32(raw.pending),
		Total:      uint32(raw.total),
		ErrorCode:  Code(raw.error_code),
		Message:    C.GoString(&raw.message[0]),
	}
}

func check(code C.kd_result, operation string) error {
	if code == C.KD_OK {
		return nil
	}
	return newError(code, operation)
}

func newError(code C.kd_result, operation string) error {
	return &Error{Code: Code(code), Operation: operation, Message: ErrorMessage(Code(code))}
}
