package kylindriver

import "testing"

// These tests drive a real client (no WebDAV stub needed) to pin the controller
// transitions that only happen when a client is involved: what an attach
// publishes, and that a retry announces itself before running.

func TestAttachPublishesBaselineEvenAfterAnError(t *testing.T) {
	client := newTestClient(t)
	controller := NewStatusController(StatusControllerOptions{TargetName: "Home NAS"})
	controller.ApplyEvent(StatusEvent{Kind: StatusError, Pending: 2, ErrorCode: CodeNetwork, Message: "boom"})

	var seen []Snapshot
	controller.AddListener(func(snapshot Snapshot) { seen = append(seen, snapshot) })
	if err := controller.Attach(client); err != nil {
		t.Fatalf("Attach: %v", err)
	}

	snapshot := controller.Snapshot()
	if snapshot.Status != UIIdle || snapshot.Pending != 0 {
		t.Fatalf("attach snapshot = %+v, want an idle baseline", snapshot)
	}
	if snapshot.Detail != "" || snapshot.Diagnostic != "" {
		t.Fatalf("a re-bind kept the previous error: %+v", snapshot)
	}
	// Detach used to write the baseline into the field without publishing, so a
	// host that renders the last snapshot it received kept the old error on
	// screen until the next pass — a whole interval away, or never.
	if len(seen) == 0 {
		t.Fatal("attach published nothing")
	}
	if seen[len(seen)-1] != snapshot {
		t.Fatalf("the published snapshot %+v differs from Snapshot() %+v", seen[len(seen)-1], snapshot)
	}
}

func TestRetryPublishesSyncingBeforeTheAction(t *testing.T) {
	var during Snapshot
	var controller *StatusController
	controller = NewStatusController(StatusControllerOptions{
		OnRetry: func() error {
			during = controller.Snapshot()
			return nil
		},
	})
	controller.ApplyEvent(StatusEvent{Kind: StatusError, Pending: 4, ErrorCode: CodeNetwork, Message: "boom"})
	controller.Retry()

	if during.Status != UISyncing {
		t.Fatalf("the card was %q while the retry ran, want syncing", during.Status)
	}
	if during.Detail != "" || during.Diagnostic != "" {
		t.Fatalf("the previous error survived into the retry: %+v", during)
	}
}

func TestSignInRunsTheActionAndReportsAFailedStart(t *testing.T) {
	calls := 0
	controller := NewStatusController(StatusControllerOptions{
		OnSignIn: func() error {
			calls++
			return nil
		},
	})
	controller.ApplyEvent(StatusEvent{Kind: StatusAuthRequired})
	controller.SignIn()
	if calls != 1 {
		t.Fatalf("the sign-in action ran %d times", calls)
	}
	if controller.Snapshot().Status != UISignInNeeded {
		t.Fatal("a successful sign-in start must not change the card")
	}

	failing := NewStatusController(StatusControllerOptions{
		OnSignIn: func() error { return &Error{Code: CodeNetwork, Message: "no browser"} },
	})
	failing.ApplyEvent(StatusEvent{Kind: StatusAuthRequired})
	failing.SignIn()
	snapshot := failing.Snapshot()
	if snapshot.Status != UIProblem || snapshot.Detail != "Couldn't reach the drive." || snapshot.Diagnostic != "no browser" {
		t.Fatalf("a failed sign-in start = %+v", snapshot)
	}

	// No action means no publish: an unwired card must not invent a state.
	unwired := NewStatusController(StatusControllerOptions{})
	unwired.ApplyEvent(StatusEvent{Kind: StatusAuthRequired})
	unwired.SignIn()
	if unwired.Snapshot().Status != UISignInNeeded {
		t.Fatalf("an unwired SignIn changed the card to %q", unwired.Snapshot().Status)
	}
}

func TestListenerMayCallBackIntoTheController(t *testing.T) {
	// The documented host pattern: a listener reacts to the state by updating it.
	// The update must join the running delivery loop rather than nest inside it,
	// and both commits still have to reach the listener.
	var controller *StatusController
	depth, maxDepth, deliveries := 0, 0, 0
	controller = NewStatusController(StatusControllerOptions{})
	controller.AddListener(func(snapshot Snapshot) {
		deliveries++
		depth++
		if depth > maxDepth {
			maxDepth = depth
		}
		if snapshot.TargetName == "" {
			controller.SetTargetName("Home NAS")
		}
		depth--
	})
	controller.SetVaultOn(true)

	if maxDepth != 1 {
		t.Fatalf("deliveries nested %d deep, want a single delivery loop", maxDepth)
	}
	if deliveries != 2 {
		t.Fatalf("delivered %d snapshots, want 2 (the vault change and the label it caused)", deliveries)
	}
	final := controller.Snapshot()
	if final.TargetName != "Home NAS" || !final.VaultOn {
		t.Fatalf("the re-entrant update did not land: %+v", final)
	}
}
