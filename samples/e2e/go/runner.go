// Shared Go runner for the KylinDriver sample apps (`sample-*-go-test`).
//
// It drives the golden cross-language corpus (`test/case_lists/core.json`)
// through the Go binding (`wrappers/go`) and writes the frozen E2E report
// consumed by `test/runners/report.py` (`XL-01` … `XL-04`). The WebDAV provider
// is the shared fixture hosted by `test/e2e/sample_stub.py`, so the Go lane
// observes exactly the remote behaviour the other samples do.
//
// Exit codes: 0 pass, 1 a case failed, 2 setup failed.
package e2e

import (
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"sort"
	"strings"

	"github.com/KylinLab/KylinDriver/wrappers/go"
)

const reportSchema = 1

type corpusCase struct {
	ID            string   `json:"id"`
	Op            string   `json:"op"`
	Path          string   `json:"path"`
	PayloadUTF8   string   `json:"payload_utf8"`
	PayloadB64    string   `json:"payload_base64"`
	SHA256        string   `json:"sha256"`
	ExpectedPaths []string `json:"expected_paths"`
	ExpectError   string   `json:"expect_error"`
}

type corpus struct {
	Cases []corpusCase `json:"cases"`
}

type caseResult struct {
	ID     string `json:"id"`
	Status string `json:"status"`
	Detail string `json:"detail"`
	Code   string `json:"code,omitempty"`
}

type report struct {
	Schema         int               `json:"schema"`
	Platform       string            `json:"platform"`
	Language       string            `json:"language"`
	WrapperVersion string            `json:"wrapper_version"`
	CoreVersion    string            `json:"core_version"`
	Cases          []caseResult      `json:"cases"`
	Hashes         map[string]string `json:"hashes"`
	ListOrder      []string          `json:"list_order"`
}

func repoRoot() string {
	_, file, _, ok := runtime.Caller(0)
	if !ok {
		return ""
	}
	return filepath.Clean(filepath.Join(filepath.Dir(file), "..", "..", ".."))
}

func platformSlug() string {
	arch := "x64"
	if runtime.GOARCH == "arm64" {
		arch = "arm64"
	}
	switch runtime.GOOS {
	case "windows":
		return "windows-" + arch
	case "darwin":
		return "darwin-" + arch
	}
	return "linux-" + arch
}

func payloadOf(c corpusCase) []byte {
	if c.PayloadUTF8 != "" {
		return []byte(c.PayloadUTF8)
	}
	if c.PayloadB64 != "" {
		data, err := base64.StdEncoding.DecodeString(c.PayloadB64)
		if err != nil {
			panic(err)
		}
		return data
	}
	return []byte("x")
}

func digest(data []byte) string {
	sum := sha256.Sum256(data)
	return hex.EncodeToString(sum[:])
}

func runCase(provider *kylindriver.Provider, c corpusCase) (any, error) {
	switch c.Op {
	case "put":
		return nil, provider.Put(c.Path, payloadOf(c))
	case "get":
		return provider.Get(c.Path)
	case "list":
		return provider.List(c.Path)
	case "delete":
		return nil, provider.Delete(c.Path)
	}
	return nil, fmt.Errorf("unknown corpus op %q", c.Op)
}

func collect(provider *kylindriver.Provider, c corpus) ([]caseResult, map[string]string, []string, error) {
	results := make([]caseResult, 0, len(c.Cases))
	hashes := map[string]string{}
	var listOrder []string

	for _, testCase := range c.Cases {
		result, err := runCase(provider, testCase)
		if err != nil {
			var kdErr *kylindriver.Error
			if !errors.As(err, &kdErr) {
				return nil, nil, nil, err
			}
			if testCase.ExpectError == "" {
				results = append(results, caseResult{ID: testCase.ID, Status: "fail", Detail: err.Error()})
				continue
			}
			if kdErr.Code.Name() != testCase.ExpectError {
				results = append(results, caseResult{
					ID: testCase.ID, Status: "fail",
					Detail: fmt.Sprintf("expected %s, got %s", testCase.ExpectError, kdErr.Code.Name()),
				})
				continue
			}
			results = append(results, caseResult{
				ID: testCase.ID, Status: "pass", Detail: "typed error matched", Code: kdErr.Code.Name(),
			})
			continue
		}

		if testCase.ExpectError != "" {
			results = append(results, caseResult{
				ID: testCase.ID, Status: "fail",
				Detail: fmt.Sprintf("expected %s, operation succeeded", testCase.ExpectError),
			})
			continue
		}

		if testCase.Op == "get" && testCase.SHA256 != "" {
			got := digest(result.([]byte))
			if got != testCase.SHA256 {
				results = append(results, caseResult{
					ID: testCase.ID, Status: "fail",
					Detail: fmt.Sprintf("sha256 %s != %s", got, testCase.SHA256),
				})
				continue
			}
		}
		if testCase.ExpectedPaths != nil {
			page := result.(kylindriver.ListPage)
			paths := make([]string, 0, len(page.Items))
			for _, item := range page.Items {
				paths = append(paths, item.Path)
			}
			if strings.Join(paths, "\x00") != strings.Join(testCase.ExpectedPaths, "\x00") {
				results = append(results, caseResult{
					ID: testCase.ID, Status: "fail",
					Detail: fmt.Sprintf("paths %v != %v", paths, testCase.ExpectedPaths),
				})
				continue
			}
		}

		switch testCase.Op {
		case "put":
			hashes[testCase.Path] = digest(payloadOf(testCase))
		case "get":
			hashes[testCase.Path] = digest(result.([]byte))
		case "list":
			if testCase.Path == "" {
				page := result.(kylindriver.ListPage)
				listOrder = make([]string, 0, len(page.Items))
				for _, item := range page.Items {
					listOrder = append(listOrder, item.Path)
				}
			}
		}
		results = append(results, caseResult{ID: testCase.ID, Status: "pass", Detail: "operation matched the corpus"})
	}
	return results, hashes, listOrder, nil
}

func errorTextCases() []caseResult {
	abi := kylindriver.Version()
	status := "pass"
	if abi != 0x100 {
		status = "fail"
	}
	results := []caseResult{{
		ID: "XE-01", Status: status, Detail: fmt.Sprintf("abi_version=0x%04x", abi),
	}}

	var missing []string
	for code := kylindriver.Code(0); code <= 12; code++ {
		if kylindriver.ErrorMessage(code) == "" {
			missing = append(missing, fmt.Sprintf("%d", code))
		}
	}
	textStatus := "pass"
	if len(missing) > 0 {
		textStatus = "fail"
	}
	results = append(results, caseResult{
		ID: "XE-19", Status: textStatus, Detail: "codes_without_text=[" + strings.Join(missing, ",") + "]",
	})
	return results
}

// Main runs the corpus and writes the report; it is the process entry point.
func Main(args []string) int {
	flags := flag.NewFlagSet("kylindriver-e2e-go", flag.ContinueOnError)
	flags.SetOutput(os.Stderr)
	flags.Bool("self-test", false, "accepted for the sample contract; the corpus always runs")
	reportPath := flags.String("report", "", "report path")
	platform := flags.String("platform", "", "override the <os>-<arch> slug")
	if err := flags.Parse(args); err != nil {
		return 2
	}

	dav := os.Getenv("KYLINDRIVER_E2E_STUB")
	if dav == "" {
		fmt.Fprintln(os.Stderr, "KYLINDRIVER_E2E_STUB must point at test/e2e/sample_stub.py --json")
		return 2
	}

	root := repoRoot()
	slug := *platform
	if slug == "" {
		slug = os.Getenv("KYLINDRIVER_PLATFORM")
	}
	if slug == "" {
		slug = platformSlug()
	}
	target := *reportPath
	if target == "" {
		target = os.Getenv("KYLINDRIVER_REPORT_PATH")
	}
	if target == "" {
		target = filepath.Join(root, "build", "reports", "report-"+slug+"-go.json")
	}

	raw, err := os.ReadFile(filepath.Join(root, "test", "case_lists", "core.json"))
	if err != nil {
		fmt.Fprintf(os.Stderr, "cannot read the corpus: %v\n", err)
		return 2
	}
	var c corpus
	if err := json.Unmarshal(raw, &c); err != nil {
		fmt.Fprintf(os.Stderr, "cannot parse the corpus: %v\n", err)
		return 2
	}

	if os.Getenv("KYLINDRIVER_CRED_STORE") == "" {
		os.Setenv("KYLINDRIVER_CRED_STORE", "memory")
	}
	dataDir, err := os.MkdirTemp("", "kylindriver-go-sample-")
	if err != nil {
		fmt.Fprintf(os.Stderr, "cannot create the data dir: %v\n", err)
		return 2
	}
	defer os.RemoveAll(dataDir)

	client, err := kylindriver.NewClient(kylindriver.Config{
		DataDir: dataDir, IntervalMs: 0, OnReconnect: true, MeteredOK: true, LogLevel: 2,
	})
	if err != nil {
		fmt.Fprintf(os.Stderr, "cannot create the client: %v\n", err)
		return 2
	}
	defer client.Close()

	provider, err := client.Connect(kylindriver.ConnectRequest{
		Kind: "webdav", Label: "Sample DAV", Endpoint: dav,
		Username: "alice", Password: "app-password",
	})
	if err != nil {
		fmt.Fprintf(os.Stderr, "cannot connect the provider: %v\n", err)
		return 2
	}

	results, hashes, listOrder, err := collect(provider, c)
	if err != nil {
		fmt.Fprintf(os.Stderr, "cannot run the corpus: %v\n", err)
		return 2
	}
	results = append(results, errorTextCases()...)

	keys := make([]string, 0, len(hashes))
	for key := range hashes {
		keys = append(keys, key)
	}
	sort.Strings(keys)
	sortedHashes := make(map[string]string, len(hashes))
	for _, key := range keys {
		sortedHashes[key] = hashes[key]
	}

	failed := 0
	for _, entry := range results {
		fmt.Printf("%4s %s: %s\n", entry.Status, entry.ID, entry.Detail)
		if entry.Status == "fail" {
			failed++
		}
	}

	document := report{
		Schema:         reportSchema,
		Platform:       slug,
		Language:       "go",
		WrapperVersion: envOr("KYLINDRIVER_WRAPPER_VERSION", "0.1.0"),
		CoreVersion:    envOr("KYLINDRIVER_CORE_VERSION", "unknown"),
		Cases:          results,
		Hashes:         sortedHashes,
		ListOrder:      listOrder,
	}
	if document.ListOrder == nil {
		document.ListOrder = []string{}
	}
	encoded, err := json.MarshalIndent(document, "", "  ")
	if err != nil {
		fmt.Fprintf(os.Stderr, "cannot encode the report: %v\n", err)
		return 2
	}
	if err := os.MkdirAll(filepath.Dir(target), 0o755); err != nil {
		fmt.Fprintf(os.Stderr, "cannot create the report dir: %v\n", err)
		return 2
	}
	if err := os.WriteFile(target, append(encoded, '\n'), 0o644); err != nil {
		fmt.Fprintf(os.Stderr, "cannot write the report: %v\n", err)
		return 2
	}
	fmt.Printf("report: %s\n", target)
	if failed > 0 {
		return 1
	}
	return 0
}

func envOr(name, fallback string) string {
	if value := os.Getenv(name); value != "" {
		return value
	}
	return fallback
}
