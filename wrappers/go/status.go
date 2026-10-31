package kylindriver

import (
	"errors"
	"sync"
	"time"
)

// UIStatus is one of the four card states (ui_design §4.6).
type UIStatus string

const (
	UIIdle         UIStatus = "idle"
	UISyncing      UIStatus = "syncing"
	UIProblem      UIStatus = "problem"
	UISignInNeeded UIStatus = "sign_in_needed"
)

// Snapshot is the card state a host renders. Snapshots are values: the
// controller replaces them, so a listener that keeps one keeps the state it was
// published with.
type Snapshot struct {
	Status UIStatus
	// TargetName is the provider's display name, or "" before a chooser pick.
	TargetName string
	Pending    uint32
	// Detail is the plain §4.6 sentence for a failure; "" otherwise.
	Detail string
	// Diagnostic is the core's own technical message. It stays in the expanded
	// detail row and never becomes the headline or subtitle.
	Diagnostic string
	// LastSync is the end of the last pass that reached idle; zero before one.
	LastSync time.Time
	// VaultOn drives the privacy-lock glyph (§4.5).
	VaultOn bool
}

// PlainStatusDetail is the §4.6 sentence for a failure. The core's message
// (URLs, "access token expired", …) is technical, so it is not used here.
func PlainStatusDetail(kind StatusKind, code Code) string {
	if kind == StatusAuthRequired || code == CodeAuthRequired {
		return "Please sign in again."
	}
	switch code {
	case CodeNetwork:
		return "Couldn't reach the drive."
	case CodeStorage:
		return "Couldn't save on this device."
	case CodeVault:
		return "Your privacy passphrase is needed."
	case CodeQueueFull:
		return "This device is busy. We'll retry shortly."
	default:
		return "Something went wrong. We'll try again."
	}
}

// UIStatusFor maps one event to a card state. An unknown future kind folds into
// problem rather than silently disappearing.
func UIStatusFor(event StatusEvent) UIStatus {
	// An auth failure is a sign-in problem whichever kind carries it: the queue
	// flush reports it as `error` with KD_E_AUTH_REQUIRED.
	if event.ErrorCode == CodeAuthRequired {
		return UISignInNeeded
	}
	switch event.Kind {
	case StatusIdle:
		return UIIdle
	case StatusSyncing, StatusProgress:
		return UISyncing
	case StatusError:
		return UIProblem
	case StatusAuthRequired:
		return UISignInNeeded
	default:
		return UIProblem
	}
}

// StatusControllerOptions configures a controller. The zero value is usable.
type StatusControllerOptions struct {
	// Initial seeds the snapshot before any event arrives.
	Initial Snapshot
	// OnRetry is the app's "Try again" action, usually a sync pass.
	OnRetry func() error
	// OnSignIn is the app's "Sign in" action. It is separate from OnRetry
	// because a sync pass can only fail again with auth_required.
	OnSignIn func() error
	// TargetName labels the card's "Saved to <name>" line.
	TargetName string
}

// StatusController turns status events into card snapshots and publishes them
// to listeners. It is safe for concurrent use: events arrive on the client's
// dispatcher goroutine while the UI thread reads Snapshot and drives Retry,
// SignIn, SetTargetName and SetVaultOn.
type StatusController struct {
	mu sync.Mutex
	// current is the committed state. Every mutation of it happens under mu, so
	// two concurrent updates cannot clobber each other.
	current Snapshot
	// dirty marks a committed change that no listener has seen yet, and
	// delivering says one goroutine is running the delivery loop. Together they
	// give the controller a single deliverer that always hands out the newest
	// committed snapshot — the guarantee a mutex held across the listener loop
	// would give without deadlocking a re-entrant listener.
	dirty      bool
	delivering bool

	listeners []listener
	nextID    uint64
	onRetry   func() error
	onSignIn  func() error

	client   *Client
	attached bool
	// subGen invalidates an in-flight dispatch on release: every Detach or
	// re-Attach bumps it, so a generation-checked subscription drops an event the
	// core's dispatcher had already dequeued for a previous binding.
	subGen uint64
}

// listener is one registered callback with the id RemoveListener takes. An id is
// used because a function value cannot be compared in Go: two closures from the
// same literal share a code pointer, so identity by pointer would remove the
// wrong one.
type listener struct {
	id uint64
	fn func(Snapshot)
}

// NewStatusController returns a controller in the idle state.
func NewStatusController(options StatusControllerOptions) *StatusController {
	initial := options.Initial
	if initial.Status == "" {
		initial.Status = UIIdle
	}
	if options.TargetName != "" {
		initial.TargetName = options.TargetName
	}
	return &StatusController{
		current:  initial,
		onRetry:  options.OnRetry,
		onSignIn: options.OnSignIn,
	}
}

// Snapshot is the state to render. Always readable, before and after attach.
func (c *StatusController) Snapshot() Snapshot {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.current
}

// AddListener registers a callback and returns the id RemoveListener takes.
// Listeners run on whichever goroutine committed the change, so a UI listener
// must marshal to its own thread.
func (c *StatusController) AddListener(fn func(Snapshot)) uint64 {
	if fn == nil {
		return 0
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	c.nextID++
	c.listeners = append(c.listeners, listener{id: c.nextID, fn: fn})
	return c.nextID
}

// RemoveListener drops the listener with that id.
func (c *StatusController) RemoveListener(id uint64) {
	c.mu.Lock()
	defer c.mu.Unlock()
	for index, existing := range c.listeners {
		if existing.id == id {
			c.listeners = append(c.listeners[:index], c.listeners[index+1:]...)
			return
		}
	}
}

// Attach subscribes to a client and seeds the card from the event the core
// retained. One controller holds at most one subscription: attaching a second
// client releases the first, because the core keeps a single subscriber.
func (c *StatusController) Attach(client *Client) error {
	if client == nil {
		return &Error{Code: CodeInvalidArg, Operation: "attach", Message: "client is nil"}
	}
	c.release()
	c.mu.Lock()
	gen := c.subGen + 1
	c.subGen = gen
	c.mu.Unlock()
	// Subscribe through a generation-checked closure, not c.ApplyEvent directly: if
	// the core's dispatcher already dequeued an event when a later Detach or
	// re-Attach runs, that stale event must not land on the new card state.
	if err := client.OnStatus(func(event StatusEvent) { c.applyIfCurrent(gen, event) }); err != nil {
		return err
	}
	c.mu.Lock()
	c.client = client
	c.attached = true
	c.mu.Unlock()

	retained, err := client.LastStatus()
	if err != nil && !isNotFound(err) {
		// The subscribe already succeeded, so an attach that reports failure has to
		// undo it: a host that sees an error here will not call Detach, and the
		// subscription plus its dispatcher goroutine would leak.
		c.release()
		return err
	}
	if err == nil && retained.Kind != StatusIdle {
		c.ApplyEvent(retained)
		return nil
	}
	c.publishBaseline()
	return nil
}

// Detach stops listening and publishes a clean idle baseline, so a card that
// stays on screen does not keep showing the previous client's error.
func (c *StatusController) Detach() {
	c.release()
	c.publishBaseline()
}

func (c *StatusController) release() {
	c.mu.Lock()
	client := c.client
	attached := c.attached
	c.subGen++ // invalidate any in-flight dispatch of this subscription
	c.client = nil
	c.attached = false
	c.mu.Unlock()
	if attached && client != nil {
		_ = client.OffStatus()
	}
}

// applyIfCurrent runs ApplyEvent only while `gen` is still the live subscription,
// so an event the dispatcher delivered after a Detach or re-Attach is dropped
// instead of landing on the new card state.
func (c *StatusController) applyIfCurrent(gen uint64, event StatusEvent) {
	c.mu.Lock()
	current := c.attached && c.subGen == gen
	c.mu.Unlock()
	if current {
		c.ApplyEvent(event)
	}
}

// publishBaseline is the state right after an attach or detach with nothing to
// show: idle, no pending work, and no carry-over error text or sync stamp —
// that stamp belonged to the client the card showed before.
//
// It is published, not only written into the field: a host renders the last
// snapshot its listener received, so a re-bind that only stored the baseline
// would keep the previous client's headline on screen until this client's first
// event — a whole periodic pass away, or never.
func (c *StatusController) publishBaseline() {
	c.update(func(current *Snapshot) bool {
		if current.Status == UIIdle && current.Pending == 0 && current.Detail == "" &&
			current.Diagnostic == "" && current.LastSync.IsZero() {
			return false
		}
		*current = Snapshot{Status: UIIdle, TargetName: current.TargetName, VaultOn: current.VaultOn}
		return true
	})
}

// ApplyEvent maps one event and publishes the resulting snapshot.
func (c *StatusController) ApplyEvent(event StatusEvent) {
	ui := UIStatusFor(event)
	failing := ui == UIProblem || ui == UISignInNeeded
	c.update(func(current *Snapshot) bool {
		// A fresh snapshot rather than a field patch: a stale error detail must
		// not survive the card returning to idle or syncing.
		next := Snapshot{
			Status:     ui,
			TargetName: current.TargetName,
			Pending:    event.Pending,
			LastSync:   current.LastSync,
			VaultOn:    current.VaultOn,
		}
		if failing {
			next.Detail = PlainStatusDetail(event.Kind, event.ErrorCode)
			next.Diagnostic = event.Message
		}
		if ui == UIIdle {
			next.LastSync = time.Now()
		}
		*current = next
		return true
	})
}

// SetVaultOn reflects the privacy-lock state in the card's glyph.
func (c *StatusController) SetVaultOn(enabled bool) {
	c.update(func(current *Snapshot) bool {
		if current.VaultOn == enabled {
			return false
		}
		current.VaultOn = enabled
		return true
	})
}

// SetTargetName sets the "Saved to <name>" label.
func (c *StatusController) SetTargetName(name string) {
	c.update(func(current *Snapshot) bool {
		if current.TargetName == name {
			return false
		}
		current.TargetName = name
		return true
	})
}

// Retry runs the app's retry action. A failing retry reverts the card to the
// problem state with plain wording instead of leaving it on "Syncing…".
func (c *StatusController) Retry() {
	c.mu.Lock()
	action := c.onRetry
	c.mu.Unlock()
	if action == nil {
		return
	}
	// A retry must not keep the previous error text under a "Syncing…" headline.
	c.update(func(current *Snapshot) bool {
		*current = Snapshot{
			Status:     UISyncing,
			TargetName: current.TargetName,
			Pending:    current.Pending,
			LastSync:   current.LastSync,
			VaultOn:    current.VaultOn,
		}
		return true
	})
	if err := action(); err != nil {
		c.publishFailedAction(err)
	}
}

// SignIn runs the app's "Sign in" action (§4.6). It is separate from Retry
// because a sync pass can only fail again with auth_required: the host has to
// run the OAuth flow.
func (c *StatusController) SignIn() {
	c.mu.Lock()
	action := c.onSignIn
	c.mu.Unlock()
	if action == nil {
		return
	}
	// The flow itself finishes out of band (a browser round trip), so its result
	// arrives as a status event. Only a failure to start it is immediate, and it
	// is reported the way a failed retry is.
	if err := action(); err != nil {
		c.publishFailedAction(err)
	}
}

// publishFailedAction is the shared outcome of a failing Retry or SignIn.
func (c *StatusController) publishFailedAction(err error) {
	var coreError *Error
	if errors.As(err, &coreError) {
		c.publishProblem(StatusError, coreError.Code, coreError.Message)
		return
	}
	c.publishProblem(StatusError, -1, err.Error())
}

func (c *StatusController) publishProblem(kind StatusKind, code Code, diagnostic string) {
	c.update(func(current *Snapshot) bool {
		*current = Snapshot{
			Status:     UIProblem,
			TargetName: current.TargetName,
			Pending:    current.Pending,
			Detail:     PlainStatusDetail(kind, code),
			Diagnostic: diagnostic,
			LastSync:   current.LastSync,
			VaultOn:    current.VaultOn,
		}
		return true
	})
}

// update commits a change and makes sure it reaches the listeners.
//
// `mutate` runs under the controller lock, so reading and replacing the snapshot
// is one step: two goroutines updating different fields cannot lose one of the
// changes. It returns false to report that nothing changed, which publishes
// nothing — a card must not repaint for a no-op.
func (c *StatusController) update(mutate func(*Snapshot) bool) {
	c.mu.Lock()
	if !mutate(&c.current) {
		c.mu.Unlock()
		return
	}
	c.dirty = true
	already := c.delivering
	c.delivering = true
	c.mu.Unlock()
	if already {
		// A delivery loop is running; it re-reads `current`, so this change goes
		// out on its next round instead of recursing here.
		return
	}
	c.drain()
}

// drain is that single delivery loop: it hands out the newest committed snapshot
// until nothing has been committed since the last round.
//
// One loop rather than a publish-per-goroutine matters because listeners run
// outside the lock: with concurrent publishers, each delivery could otherwise
// read the snapshot, lose the lock to a newer commit, and then hand out the
// older one — a card would show a state that `Snapshot()` no longer reports.
// A listener that updates the controller itself is served by the same rule: its
// change is picked up by the round after, never delivered twice and never
// recursively.
func (c *StatusController) drain() {
	for {
		c.mu.Lock()
		if !c.dirty {
			c.delivering = false
			c.mu.Unlock()
			return
		}
		c.dirty = false
		snapshot := c.current
		listeners := append([]listener{}, c.listeners...)
		c.mu.Unlock()
		for _, entry := range listeners {
			entry.fn(snapshot)
		}
	}
}

func isNotFound(err error) bool {
	var coreError *Error
	return errors.As(err, &coreError) && coreError.Code == CodeNotFound
}
