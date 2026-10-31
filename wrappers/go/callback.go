package kylindriver

/*
#include "kylindriver.h"
*/
import "C"

import "unsafe"

// kdGoStatusEvent is the C-visible trampoline the core calls on its own worker
// thread. It does the minimum: copy the event out, queue it, return. The user's
// handler runs on the dispatcher goroutine (client.go), so nothing here touches
// user code or takes the client lock.
//
// `user` points at C memory holding this client's registry id — never a Go
// pointer, which the core would be allowed to hold past the call.
//
//export kdGoStatusEvent
func kdGoStatusEvent(user unsafe.Pointer, event *C.kd_status_event) {
	if user == nil || event == nil {
		return
	}
	client := lookupClient(uint64(*(*C.uintptr_t)(user)))
	if client == nil {
		return
	}
	// A dropped event is acceptable — the card is a state display and
	// `LastStatus` always returns the newest one; blocking here would stall the
	// core's worker instead.
	select {
	case client.events <- decodeEvent(event):
	default:
	}
}
