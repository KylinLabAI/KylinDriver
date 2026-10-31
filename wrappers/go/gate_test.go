package kylindriver

import (
	"sync"
	"testing"
	"time"
)

// The Close-vs-in-flight drain is only a real guarantee if removing it breaks
// something. gateHook parks a counted native call right after it enters the gate;
// a concurrent Close must then wait for it rather than free the handle the parked
// call is about to use. Delete the `for c.inFlight > 0 { c.drained.Wait() }` loop
// from Close and this test crashes on a freed client — which is the point.
func TestCloseWaitsForAnInFlightCall(t *testing.T) {
	client := newTestClient(t)

	entered := make(chan struct{})
	release := make(chan struct{})
	var once sync.Once
	client.gateHook = func() {
		once.Do(func() {
			close(entered)
			<-release
		})
	}

	callDone := make(chan error, 1)
	go func() {
		_, _, err := client.QueueStats()
		callDone <- err
	}()

	select {
	case <-entered:
	case <-time.After(5 * time.Second):
		t.Fatal("the parked call never entered the gate")
	}

	closed := make(chan struct{})
	go func() {
		_ = client.Close()
		close(closed)
	}()

	// Close has marked the client closed but must not have returned yet: the
	// parked call still holds an in-flight slot. If the drain is gone, Close has
	// already freed the handle the parked call is about to dereference.
	select {
	case <-closed:
		t.Fatal("Close freed the client while a call was in flight")
	case <-time.After(200 * time.Millisecond):
		// Still blocked on the drain — correct. Let the call finish.
	}
	close(release)

	select {
	case <-closed:
	case <-time.After(5 * time.Second):
		t.Fatal("Close did not return after the in-flight call retired")
	}
	if err := <-callDone; err != nil {
		t.Fatalf("the parked call failed instead of completing on a live handle: %v", err)
	}
}

// The provider gate must drain the same way: a Put in flight cannot have its
// provider freed underneath it by a concurrent Close. gateHook parks the Put
// right after begin() has taken the provider slot (so inFlight is already 1 and
// the pointer is captured); provider.Close must then wait for it. Remove the
// provider drain loop and this test crashes on a freed `kd_provider`.
func TestProviderCloseWaitsForAnInFlightCall(t *testing.T) {
	server := startStub(t)
	client := newTestClient(t)
	provider := connectStub(t, client, server)

	// Seed one object so a Put has real work to do.
	if err := provider.Put("gate.txt", []byte("hello")); err != nil {
		t.Fatalf("seed Put: %v", err)
	}

	inProvider := make(chan struct{})
	release := make(chan struct{})
	var once sync.Once
	provider.gateHook = func() {
		once.Do(func() {
			close(inProvider)
			<-release
		})
	}

	putDone := make(chan error, 1)
	go func() {
		putDone <- provider.Put("gate.txt", []byte("world"))
	}()

	select {
	case <-inProvider:
	case <-time.After(5 * time.Second):
		t.Fatal("the parked Put never entered the provider gate")
	}

	closed := make(chan struct{})
	go func() {
		_ = provider.Close()
		close(closed)
	}()

	select {
	case <-closed:
		close(release)
		t.Fatal("provider Close freed the handle while a call was in flight")
	case <-time.After(200 * time.Millisecond):
	}
	close(release)

	select {
	case <-closed:
	case <-time.After(5 * time.Second):
		t.Fatal("provider Close did not return after the in-flight call retired")
	}
	if err := <-putDone; err != nil {
		t.Fatalf("the parked Put failed instead of completing on a live handle: %v", err)
	}
}
