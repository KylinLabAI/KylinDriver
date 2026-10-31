package kylindriver

import (
	"bufio"
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"testing"
	"time"
)

// The integration tests drive the real core against the same in-memory WebDAV
// stub the Python wrapper uses (wrappers/python/tests/webdav_server.py). The
// stub is started as a child process rather than reimplemented here, so one
// server definition covers both wrappers.

type stubServer struct {
	url  string
	stop func() error
	cmd  *exec.Cmd
}

func startStub(t *testing.T) *stubServer {
	t.Helper()
	python, err := exec.LookPath("python3")
	if err != nil {
		t.Skip("python3 is not installed; the shared WebDAV stub cannot start")
	}
	_, file, _, ok := runtime.Caller(0)
	if !ok {
		t.Fatal("cannot locate the test file")
	}
	root := filepath.Dir(filepath.Dir(filepath.Dir(file)))
	stub := filepath.Join(root, "wrappers", "python", "tests")
	if _, err := os.Stat(filepath.Join(stub, "webdav_server.py")); err != nil {
		// Not a skip: the stub ships with this repo, so its absence means the
		// suite is running from the wrong place — and a silently skipped
		// integration test proves nothing.
		t.Fatalf("shared WebDAV stub not found at %s: %v", stub, err)
	}

	script := `
import sys
sys.path.insert(0, sys.argv[1])
from webdav_server import DavServer
server = DavServer()
print(server.url, flush=True)
for _line in sys.stdin:
    break
server.close()
`
	cmd := exec.Command(python, "-c", script, stub)
	stdin, err := cmd.StdinPipe()
	if err != nil {
		t.Fatalf("stdin pipe: %v", err)
	}
	stdout, err := cmd.StdoutPipe()
	if err != nil {
		t.Fatalf("stdout pipe: %v", err)
	}
	cmd.Stderr = os.Stderr
	if err := cmd.Start(); err != nil {
		t.Fatalf("start stub: %v", err)
	}
	scanner := bufio.NewScanner(stdout)
	if !scanner.Scan() {
		_ = cmd.Process.Kill()
		t.Fatalf("the stub printed no URL (err: %v)", scanner.Err())
	}
	server := &stubServer{url: scanner.Text(), stop: stdin.Close, cmd: cmd}
	t.Cleanup(func() {
		_ = stdin.Close()
		_ = cmd.Wait()
	})
	return server
}

func newTestClient(t *testing.T) *Client {
	t.Helper()
	config := DefaultConfig(t.TempDir())
	// Nothing here waits for the periodic pass: each test drives its own. (A zero
	// interval would not disable it — the core keeps 60_000 when the field is 0.)
	config.IntervalMs = 0
	client, err := NewClient(config)
	if err != nil {
		t.Fatalf("NewClient: %v", err)
	}
	t.Cleanup(func() { _ = client.Close() })
	return client
}

func connectStub(t *testing.T, client *Client, server *stubServer) *Provider {
	t.Helper()
	provider, err := client.Connect(ConnectRequest{
		Kind:     "webdav",
		Label:    "Test DAV",
		Endpoint: server.url,
		Username: "alice",
		Password: "app-password",
	})
	if err != nil {
		t.Fatalf("Connect: %v", err)
	}
	return provider
}

// waitForDownload uploads whatever is queued and reads `path` back from a second
// client, which has no local copy and therefore has to fetch it from the stub.
// Uploads and downloads are asynchronous, so this retries rather than sleeping
// for a guessed duration.
func waitForDownload(t *testing.T, reader *Provider, path string, want []byte) {
	t.Helper()
	deadline := time.Now().Add(20 * time.Second)
	var lastErr error
	for time.Now().Before(deadline) {
		got, err := reader.Get(path)
		if err == nil && string(got) == string(want) {
			return
		}
		lastErr = err
		_ = reader.Sync(SyncOptions{})
		time.Sleep(100 * time.Millisecond)
	}
	t.Fatalf("the upload never reached the stub for %q (last error: %v)", path, lastErr)
}

func TestIntegrationRoundTripListAndDelete(t *testing.T) {
	server := startStub(t)
	client := newTestClient(t)
	provider := connectStub(t, client, server)

	payload := []byte("hello KylinDriver\n")
	if err := provider.Put("notes/hello.txt", payload); err != nil {
		t.Fatalf("Put: %v", err)
	}
	got, err := provider.Get("notes/hello.txt")
	if err != nil {
		t.Fatalf("Get: %v", err)
	}
	if string(got) != string(payload) {
		t.Fatalf("Get returned %q", got)
	}

	page, err := provider.List("")
	if err != nil {
		t.Fatalf("List: %v", err)
	}
	var found *ListItem
	for index := range page.Items {
		if page.Items[index].Path == "notes/hello.txt" {
			found = &page.Items[index]
		}
	}
	if found == nil {
		t.Fatalf("listing has no entry for notes/hello.txt: %+v", page.Items)
	}
	if found.Size != int64(len(payload)) || !found.Local {
		t.Fatalf("listing entry = %+v", *found)
	}
	if page.Next != "" {
		t.Fatalf("the core returns one page, but next = %q", page.Next)
	}

	// A non-ASCII path and a nested folder, the same shape the shared corpus
	// uses: the wrapper passes the UTF-8 bytes straight through.
	unicodePath := "文档/笔记.txt"
	if err := provider.Put(unicodePath, []byte("你好，KylinDriver\n")); err != nil {
		t.Fatalf("Put unicode: %v", err)
	}
	if got, err := provider.Get(unicodePath); err != nil || string(got) != "你好，KylinDriver\n" {
		t.Fatalf("Get unicode = %q, %v", got, err)
	}
	nested, err := provider.List("文档")
	if err != nil {
		t.Fatalf("List 文档: %v", err)
	}
	if len(nested.Items) != 1 || nested.Items[0].Path != unicodePath {
		t.Fatalf("List 文档 = %+v", nested.Items)
	}

	// A second client in a fresh data directory fetches the file from the stub:
	// that is what proves the pass uploaded it rather than only storing it
	// locally.
	reader := connectStub(t, newTestClient(t), server)
	waitForDownload(t, reader, "notes/hello.txt", payload)

	if err := provider.Delete("notes/hello.txt"); err != nil {
		t.Fatalf("Delete: %v", err)
	}
	// The delete is queued and applied by a pass, so poll the local listing
	// instead of assuming it landed the moment Delete returned. Get is not used
	// here: it fetches on a cache miss, so it would race the pending upload and
	// report bytes that are on their way out.
	deadline := time.Now().Add(20 * time.Second)
	for {
		page, err := provider.List("")
		if err != nil {
			t.Fatalf("List after Delete: %v", err)
		}
		stillListed := false
		for _, item := range page.Items {
			if item.Path == "notes/hello.txt" {
				stillListed = true
			}
		}
		if !stillListed {
			return
		}
		if time.Now().After(deadline) {
			t.Fatal("the delete never reached the local store: the path is still listed")
		}
		_ = provider.Sync(SyncOptions{})
		time.Sleep(100 * time.Millisecond)
	}
}

func TestIntegrationLargePayloadRoundTrips(t *testing.T) {
	server := startStub(t)
	client := newTestClient(t)
	provider := connectStub(t, client, server)

	// Far larger than a listing page, so Get's two-step ask-for-length then read
	// has to allocate from the length the core reported.
	payload := make([]byte, 200*1024)
	for index := range payload {
		payload[index] = byte(index % 251)
	}
	if err := provider.Put("big/blob.bin", payload); err != nil {
		t.Fatalf("Put: %v", err)
	}
	got, err := provider.Get("big/blob.bin")
	if err != nil {
		t.Fatalf("Get: %v", err)
	}
	if len(got) != len(payload) {
		t.Fatalf("Get returned %d bytes, want %d", len(got), len(payload))
	}
	for index := range payload {
		if got[index] != payload[index] {
			t.Fatalf("byte %d differs after the round trip", index)
		}
	}

	reader := connectStub(t, newTestClient(t), server)
	waitForDownload(t, reader, "big/blob.bin", payload)
}

func TestIntegrationStatusEventReachesTheController(t *testing.T) {
	server := startStub(t)
	client := newTestClient(t)
	provider := connectStub(t, client, server)

	controller := NewStatusController(StatusControllerOptions{TargetName: "Test DAV"})
	if err := controller.Attach(client); err != nil {
		t.Fatalf("Attach: %v", err)
	}
	// The listener is added after Attach on purpose: Attach itself publishes the
	// initial baseline, and counting that would let this test pass even if no
	// event ever crossed the C callback.
	delivered := make(chan Snapshot, 16)
	controller.AddListener(func(snapshot Snapshot) { delivered <- snapshot })

	if err := provider.Put("a.txt", []byte("hello")); err != nil {
		t.Fatalf("Put: %v", err)
	}
	if err := provider.Sync(SyncOptions{}); err != nil {
		t.Fatalf("Sync: %v", err)
	}

	deadline := time.After(20 * time.Second)
	for {
		select {
		case snapshot := <-delivered:
			if snapshot.Status == UIProblem || snapshot.Status == UISignInNeeded {
				t.Fatalf("the card reported a failure: %+v", snapshot)
			}
			// Any published snapshot proves the event crossed the C callback
			// into the dispatcher goroutine and the controller.
			return
		case <-deadline:
			t.Fatal("no status event reached the controller within 20s")
		}
	}
}

func TestIntegrationDetachStopsDelivery(t *testing.T) {
	server := startStub(t)
	client := newTestClient(t)
	provider := connectStub(t, client, server)

	controller := NewStatusController(StatusControllerOptions{})
	if err := controller.Attach(client); err != nil {
		t.Fatalf("Attach: %v", err)
	}
	controller.Detach()

	delivered := make(chan Snapshot, 8)
	controller.AddListener(func(snapshot Snapshot) { delivered <- snapshot })

	if err := provider.Put("a.txt", []byte("hello")); err != nil {
		t.Fatalf("Put: %v", err)
	}
	if err := provider.Sync(SyncOptions{}); err != nil {
		t.Fatalf("Sync: %v", err)
	}

	// Detach has to unsubscribe, not merely forget the client: otherwise the
	// previous client keeps publishing into a card that now shows another one.
	select {
	case snapshot := <-delivered:
		t.Fatalf("a detached controller still received %+v", snapshot)
	case <-time.After(1500 * time.Millisecond):
	}
}

func TestIntegrationProviderRemoveDropsTheHandle(t *testing.T) {
	server := startStub(t)
	client := newTestClient(t)
	provider := connectStub(t, client, server)

	if err := provider.Remove(); err != nil {
		t.Fatalf("Remove: %v", err)
	}
	if _, err := provider.Get("anything.txt"); !errors.Is(err, ErrClosed) {
		t.Fatalf("Get after Remove = %v, want ErrClosed", err)
	}
	// A second Remove has nothing left to disconnect. Like the Python and Node
	// wrappers, it reports the closed handle instead of silently succeeding.
	if err := provider.Remove(); !errors.Is(err, ErrClosed) {
		t.Fatalf("second Remove = %v, want ErrClosed", err)
	}
	if _, err := client.Providers(); err != nil {
		t.Fatalf("Providers after Remove: %v", err)
	}
}

func TestIntegrationClientRefusesAReusedHandle(t *testing.T) {
	client := newTestClient(t)
	if err := client.Close(); err != nil {
		t.Fatalf("Close: %v", err)
	}
	if err := client.Close(); err != nil {
		t.Fatalf("second Close must be a no-op, got %v", err)
	}
	if _, err := client.Providers(); !errors.Is(err, ErrClosed) {
		t.Fatalf("Providers after Close = %v, want ErrClosed", err)
	}
	if _, _, err := client.QueueStats(); !errors.Is(err, ErrClosed) {
		t.Fatalf("QueueStats after Close = %v, want ErrClosed", err)
	}
	if err := client.OnStatus(func(StatusEvent) {}); !errors.Is(err, ErrClosed) {
		t.Fatalf("OnStatus after Close = %v, want ErrClosed", err)
	}
}

func TestIntegrationCoreVersionAndProviders(t *testing.T) {
	client := newTestClient(t)
	version := Version()
	if version == 0 {
		t.Fatal("Version() returned 0")
	}
	rows, err := client.Providers()
	if err != nil {
		t.Fatalf("Providers: %v", err)
	}
	if len(rows) == 0 {
		t.Fatal("the provider table is empty")
	}
	// Every row must be pickable by the chooser once it is available, and the
	// chooser must never list a row the core did not.
	model := NewPickProviderModel(rows, "")
	if got := len(model.Head().Rows); got != len(rows) {
		t.Fatalf("the chooser rendered %d rows for %d providers", got, len(rows))
	}
	if len(ErrorMessage(CodeNetwork)) == 0 {
		t.Fatal("ErrorMessage returned an empty string")
	}
}
