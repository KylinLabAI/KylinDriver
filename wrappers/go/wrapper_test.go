package kylindriver

import (
	"errors"
	"fmt"
	"strings"
	"sync"
	"testing"
	"time"
)

func TestCodeNamesAndErrors(t *testing.T) {
	// ErrClosed is a lifecycle bug in the caller, not a core argument error, so
	// it must not collapse into ErrInvalidArg.
	if errors.Is(ErrClosed, ErrInvalidArg) {
		t.Fatal("ErrClosed must not match ErrInvalidArg")
	}
	if CodeClosed == CodeInvalidArg {
		t.Fatal("the wrapper-only code has to stay outside the ABI range")
	}
	closed := ErrClosed.Error()
	if !strings.HasPrefix(closed, "KD_E_CLOSED") {
		t.Fatalf("ErrClosed renders as %q", closed)
	}

	if got := CodeNetwork.Name(); got != "KD_E_NETWORK" {
		t.Fatalf("CodeNetwork.Name() = %q", got)
	}
	if got := Code(99).Name(); got != "KD_UNKNOWN_99" {
		t.Fatalf("unknown code name = %q", got)
	}

	err := &Error{Code: CodeNotFound, Operation: "get", Message: "no such path"}
	if got := err.Error(); got != "KD_E_NOT_FOUND during get: no such path" {
		t.Fatalf("Error() = %q", got)
	}
	if !errors.Is(err, ErrNotFound) {
		t.Fatal("errors.Is must match by code")
	}
	if errors.Is(err, ErrNetwork) {
		t.Fatal("a different code must not match")
	}
}

func TestPlainStatusDetail(t *testing.T) {
	cases := []struct {
		kind StatusKind
		code Code
		want string
	}{
		{StatusAuthRequired, CodeOK, "Please sign in again."},
		{StatusError, CodeAuthRequired, "Please sign in again."},
		{StatusError, CodeNetwork, "Couldn't reach the drive."},
		{StatusError, CodeStorage, "Couldn't save on this device."},
		{StatusError, CodeVault, "Your privacy passphrase is needed."},
		{StatusError, CodeQueueFull, "This device is busy. We'll retry shortly."},
		{StatusError, CodeInternal, "Something went wrong. We'll try again."},
	}
	for _, test := range cases {
		if got := PlainStatusDetail(test.kind, test.code); got != test.want {
			t.Errorf("PlainStatusDetail(%v, %v) = %q, want %q", test.kind, test.code, got, test.want)
		}
	}
}

func TestUIStatusFor(t *testing.T) {
	cases := []struct {
		event StatusEvent
		want  UIStatus
	}{
		{StatusEvent{Kind: StatusIdle}, UIIdle},
		{StatusEvent{Kind: StatusSyncing}, UISyncing},
		{StatusEvent{Kind: StatusProgress, Pending: 2}, UISyncing},
		{StatusEvent{Kind: StatusError, ErrorCode: CodeNetwork}, UIProblem},
		// The queue flush reports an auth failure as `error`, so the code wins.
		{StatusEvent{Kind: StatusError, ErrorCode: CodeAuthRequired}, UISignInNeeded},
		{StatusEvent{Kind: StatusAuthRequired}, UISignInNeeded},
		{StatusEvent{Kind: StatusKind(42)}, UIProblem},
	}
	for _, test := range cases {
		if got := UIStatusFor(test.event); got != test.want {
			t.Errorf("UIStatusFor(%+v) = %q, want %q", test.event, got, test.want)
		}
	}
}

func TestControllerPublishesFailureThenClearsItOnIdle(t *testing.T) {
	controller := NewStatusController(StatusControllerOptions{TargetName: "Home NAS"})
	var seen []Snapshot
	controller.AddListener(func(snapshot Snapshot) { seen = append(seen, snapshot) })

	controller.ApplyEvent(StatusEvent{
		Kind:      StatusError,
		Pending:   3,
		ErrorCode: CodeNetwork,
		Message:   "https://dav.example.com: connection refused",
	})

	problem := controller.Snapshot()
	if problem.Status != UIProblem {
		t.Fatalf("status = %q, want problem", problem.Status)
	}
	if problem.Detail != "Couldn't reach the drive." {
		t.Fatalf("detail = %q; the core's text must not become the subtitle", problem.Detail)
	}
	if problem.Diagnostic != "https://dav.example.com: connection refused" {
		t.Fatalf("diagnostic = %q; the technical text belongs in the detail row", problem.Diagnostic)
	}
	if problem.Pending != 3 || problem.TargetName != "Home NAS" {
		t.Fatalf("snapshot lost its context: %+v", problem)
	}

	controller.ApplyEvent(StatusEvent{Kind: StatusIdle})

	idle := controller.Snapshot()
	if idle.Status != UIIdle {
		t.Fatalf("status = %q, want idle", idle.Status)
	}
	if idle.Detail != "" || idle.Diagnostic != "" {
		t.Fatalf("a stale error survived idle: %+v", idle)
	}
	if idle.LastSync.IsZero() {
		t.Fatal("reaching idle must stamp the last sync time")
	}
	if len(seen) != 2 {
		t.Fatalf("listener saw %d snapshots, want 2", len(seen))
	}
}

func TestControllerRetryFallsBackToProblem(t *testing.T) {
	retried := 0
	controller := NewStatusController(StatusControllerOptions{
		OnRetry: func() error {
			retried++
			return &Error{Code: CodeNetwork, Message: "dial tcp: refused"}
		},
	})
	controller.ApplyEvent(StatusEvent{Kind: StatusError, ErrorCode: CodeNetwork, Message: "first"})
	controller.Retry()

	if retried != 1 {
		t.Fatalf("retry action ran %d times", retried)
	}
	snapshot := controller.Snapshot()
	if snapshot.Status != UIProblem {
		t.Fatalf("status = %q; a failing retry must not leave the card on syncing", snapshot.Status)
	}
	if snapshot.Detail != "Couldn't reach the drive." || snapshot.Diagnostic != "dial tcp: refused" {
		t.Fatalf("retry failure wording = %q / %q", snapshot.Detail, snapshot.Diagnostic)
	}
}

func TestControllerTargetVaultAndListeners(t *testing.T) {
	controller := NewStatusController(StatusControllerOptions{})
	events := 0
	listener := func(Snapshot) { events++ }
	id := controller.AddListener(listener)

	controller.SetTargetName("Home NAS")
	controller.SetTargetName("Home NAS") // no change, no publish
	controller.SetVaultOn(true)
	controller.SetVaultOn(true) // no change, no publish

	if got := controller.Snapshot(); got.TargetName != "Home NAS" || !got.VaultOn {
		t.Fatalf("snapshot = %+v", got)
	}
	if events != 2 {
		t.Fatalf("published %d times, want 2 (each real change once)", events)
	}

	controller.RemoveListener(id + 1) // an unknown id removes nothing
	controller.SetTargetName("Halfway")
	if events != 3 {
		t.Fatalf("an unknown id removed a listener (%d publications)", events)
	}
	controller.RemoveListener(id)
	controller.SetTargetName("Other")
	if events != 3 {
		t.Fatalf("a removed listener still ran (%d)", events)
	}
}

func TestRemoveListenerDistinguishesClosures(t *testing.T) {
	// Two closures built from the same literal share a code pointer, so an
	// identity-by-pointer removal would drop the wrong one.
	counts := [2]int{}
	controller := NewStatusController(StatusControllerOptions{})
	build := func(index int) func(Snapshot) {
		return func(Snapshot) { counts[index]++ }
	}
	controller.AddListener(build(0))
	secondID := controller.AddListener(build(1))
	controller.RemoveListener(secondID)

	controller.SetTargetName("Home NAS")
	if counts[0] != 1 || counts[1] != 0 {
		t.Fatalf("listener counts = %v, want [1 0]", counts)
	}
}

func TestControllerDetachPublishesBaseline(t *testing.T) {
	controller := NewStatusController(StatusControllerOptions{TargetName: "Home NAS"})
	controller.ApplyEvent(StatusEvent{Kind: StatusError, Pending: 4, ErrorCode: CodeNetwork, Message: "boom"})
	controller.Detach()

	snapshot := controller.Snapshot()
	if snapshot.Status != UIIdle || snapshot.Pending != 0 {
		t.Fatalf("detach snapshot = %+v", snapshot)
	}
	if snapshot.Detail != "" || snapshot.Diagnostic != "" || !snapshot.LastSync.IsZero() {
		t.Fatalf("detach kept the previous client's error or stamp: %+v", snapshot)
	}
	if snapshot.TargetName != "Home NAS" {
		t.Fatalf("detach dropped the target label: %+v", snapshot)
	}
}

func TestCardText(t *testing.T) {
	cases := []struct {
		snapshot Snapshot
		want     CardText
	}{
		{Snapshot{Status: UIIdle}, CardText{"✓", "All caught up", "Saved"}},
		{Snapshot{Status: UIIdle, TargetName: "Home NAS"}, CardText{"✓", "All caught up", "Saved to Home NAS"}},
		{Snapshot{Status: UISyncing}, CardText{"⇄", "Syncing…", "Checking for changes…"}},
		{Snapshot{Status: UISyncing, Pending: 1}, CardText{"⇄", "Syncing…", "1 item waiting"}},
		{Snapshot{Status: UISyncing, Pending: 3}, CardText{"⇄", "Syncing…", "3 items waiting"}},
		{Snapshot{Status: UIProblem}, CardText{"⚠", "Problem syncing", "Couldn't reach the drive."}},
		{Snapshot{Status: UIProblem, Detail: "Couldn't save on this device."}, CardText{"⚠", "Problem syncing", "Couldn't save on this device."}},
		{Snapshot{Status: UISignInNeeded}, CardText{"🔑", "Sign-in needed", "Please sign in again."}},
		{Snapshot{Status: UIStatus("future")}, CardText{"⚠", "Problem syncing", "Something went wrong. We'll try again."}},
	}
	for _, test := range cases {
		if got := StatusCardText(test.snapshot); got != test.want {
			t.Errorf("StatusCardText(%+v) = %+v, want %+v", test.snapshot, got, test.want)
		}
	}
}

func TestDetailLinesAndGlyphs(t *testing.T) {
	stamp := time.Date(2026, 10, 31, 9, 5, 7, 0, time.Local)
	snapshot := Snapshot{
		Status:     UIProblem,
		TargetName: "Home NAS",
		Pending:    2,
		Detail:     "Couldn't reach the drive.",
		Diagnostic: "HTTP 503 from https://dav.example.com",
		LastSync:   stamp,
		VaultOn:    true,
	}
	lines := StatusDetailLines(snapshot)
	want := []string{
		"Target: Home NAS",
		"Pending: 2",
		"Last sync: 09:05:07",
		"Couldn't reach the drive.",
		"HTTP 503 from https://dav.example.com",
	}
	if strings.Join(lines, "|") != strings.Join(want, "|") {
		t.Fatalf("detail lines = %q, want %q", lines, want)
	}
	if LockGlyph(snapshot) != "🔒" {
		t.Fatal("an enabled vault must show the lock glyph")
	}
	if LockGlyph(Snapshot{}) != "" {
		t.Fatal("a disabled vault must show no glyph")
	}

	// The technical message is the last line, and nothing else appears when the
	// card has no failure to show.
	minimal := StatusDetailLines(Snapshot{Status: UIIdle, TargetName: "Home NAS"})
	if strings.Join(minimal, "|") != "Target: Home NAS|Pending: 0" {
		t.Fatalf("idle detail lines = %q", minimal)
	}
}

func TestEveryCommittedSnapshotReachesTheListener(t *testing.T) {
	// The delivery loop is the single deliverer, so no publication can be lost by
	// a concurrent publisher aborting mid-loop: the last committed state must
	// reach the listener.
	controller := NewStatusController(StatusControllerOptions{})
	var mu sync.Mutex
	delivered := []string{}
	controller.AddListener(func(snapshot Snapshot) {
		mu.Lock()
		delivered = append(delivered, snapshot.TargetName)
		mu.Unlock()
		time.Sleep(200 * time.Microsecond)
	})

	var group sync.WaitGroup
	for worker := 0; worker < 8; worker++ {
		group.Add(1)
		go func(worker int) {
			defer group.Done()
			for round := 0; round < 50; round++ {
				controller.SetTargetName(fmt.Sprintf("worker%d-round%d", worker, round))
			}
		}(worker)
	}
	group.Wait()

	final := controller.Snapshot().TargetName
	deadline := time.Now().Add(2 * time.Second)
	for {
		mu.Lock()
		seen := false
		for _, name := range delivered {
			if name == final {
				seen = true
			}
		}
		mu.Unlock()
		if seen {
			return
		}
		if time.Now().After(deadline) {
			t.Fatalf("the final snapshot %q was never delivered (%d deliveries)", final, len(delivered))
		}
		time.Sleep(10 * time.Millisecond)
	}
}

func TestChooserRowsAndSelection(t *testing.T) {
	rows := []ProviderInfo{
		{Kind: "webdav", Label: "WebDAV", DisplayName: "WebDAV / NAS", Available: true},
		{Kind: "icloud", Label: "iCloud", DisplayName: "iCloud Drive (CloudKit container)", Available: true},
		{Kind: "huawei_drive", Label: "HUAWEI Drive", DisplayName: "HUAWEI Drive", Available: false},
	}
	model := NewPickProviderModel(rows, "webdav")
	head := model.Head()

	if head.Headline != "Choose where your data is saved" {
		t.Fatalf("headline = %q", head.Headline)
	}
	if len(head.Rows) != 3 {
		t.Fatalf("rendered %d rows, want 3", len(head.Rows))
	}
	// §3.12: the iCloud row must not repeat the core's container-scoped name.
	if head.Rows[1].Title != "This app's space in your iCloud" {
		t.Fatalf("icloud title = %q", head.Rows[1].Title)
	}
	if head.Rows[1].Descriptor != "No access to the rest of iCloud Drive" {
		t.Fatalf("icloud descriptor = %q", head.Rows[1].Descriptor)
	}
	if !head.Rows[0].Current || head.Rows[0].CurrentBadge != "currently saving here" {
		t.Fatalf("current badge missing: %+v", head.Rows[0])
	}
	if head.Rows[2].Enabled {
		t.Fatal("an unavailable connector must render disabled")
	}
	if model.CanContinue() {
		t.Fatal("Continue must start disabled")
	}

	// The host hands back the row it drew.
	if !model.Select(head.Rows[0]) {
		t.Fatal("a rendered, available row must select")
	}
	if chosen, ok := model.Selection(); !ok || chosen.Kind != "webdav" {
		t.Fatalf("selection = %+v, ok = %v", chosen, ok)
	}
	if !model.CanContinue() {
		t.Fatal("Continue must enable once a usable row is picked")
	}
	if !model.SelectKind("icloud") {
		t.Fatal("SelectKind must behave like Select")
	}
	if model.Select(head.Rows[2]) {
		t.Fatal("an unavailable row must not be selectable")
	}
	if model.Select(ProviderRow{Kind: "dropbox"}) {
		t.Fatal("a kind the core did not list must not be selectable")
	}
	if model.SelectedKind() != "icloud" {
		t.Fatalf("a rejected selection changed the state to %q", model.SelectedKind())
	}
	if ProviderDescriptor("future_kind") != "" {
		t.Fatal("an unknown kind must describe itself with an empty line")
	}
}
