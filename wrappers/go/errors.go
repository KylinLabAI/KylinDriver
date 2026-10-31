package kylindriver

import (
	"fmt"
	"strconv"
)

// itoa formats an unsigned count without pulling fmt into the render path.
func itoa(value uint64) string {
	return strconv.FormatUint(value, 10)
}

// Code is a `kd_result` value from the C ABI.
type Code int32

// The core's result codes. `CodeOK` is the only success value.
const (
	CodeOK Code = 0

	CodeInvalidArg          Code = 1
	CodeBufferTooSmall      Code = 2
	CodeNotFound            Code = 3
	CodeProviderUnavailable Code = 4
	CodeAuthRequired        Code = 5
	CodeNetwork             Code = 6
	CodeStale               Code = 7
	CodeVault               Code = 8
	CodeQueueFull           Code = 9
	CodeStorage             Code = 10
	CodeUnsupported         Code = 11
	CodeInternal            Code = 12
)

// CodeClosed is wrapper-only: no core call returns it, and it sits outside the
// ABI's range so a host can tell "you used a closed handle" (a lifecycle bug)
// from "the core rejected an argument" (a caller bug).
const CodeClosed Code = -1

var codeNames = map[Code]string{
	CodeOK:                  "KD_OK",
	CodeInvalidArg:          "KD_E_INVALID_ARG",
	CodeBufferTooSmall:      "KD_E_BUFFER_TOO_SMALL",
	CodeNotFound:            "KD_E_NOT_FOUND",
	CodeProviderUnavailable: "KD_E_PROVIDER_UNAVAILABLE",
	CodeAuthRequired:        "KD_E_AUTH_REQUIRED",
	CodeNetwork:             "KD_E_NETWORK",
	CodeStale:               "KD_E_STALE",
	CodeVault:               "KD_E_VAULT",
	CodeQueueFull:           "KD_E_QUEUE_FULL",
	CodeStorage:             "KD_E_STORAGE",
	CodeUnsupported:         "KD_E_UNSUPPORTED",
	CodeInternal:            "KD_E_INTERNAL",
}

// Name is the symbolic name of the code, or `KD_UNKNOWN_<n>` for a value this
// wrapper does not know yet.
func (c Code) Name() string {
	if name, ok := codeNames[c]; ok {
		return name
	}
	if c == CodeClosed {
		return "KD_E_CLOSED"
	}
	return fmt.Sprintf("KD_UNKNOWN_%d", int32(c))
}

// Error is a typed core failure. `errors.As(err, &kdErr)` gives the code.
type Error struct {
	Code      Code
	Operation string
	// Message is the core's own text (technical, e.g. a URL or a status line).
	Message string
}

func (e *Error) Error() string {
	name := e.Code.Name()
	if e.Operation != "" {
		return fmt.Sprintf("%s during %s: %s", name, e.Operation, e.Message)
	}
	return fmt.Sprintf("%s: %s", name, e.Message)
}

// Is matches by code, so `errors.Is(err, kylindriver.ErrNotFound)` works.
func (e *Error) Is(target error) bool {
	other, ok := target.(*Error)
	return ok && other.Code == e.Code
}

// Sentinel values for the failures a host branches on. Compare with
// `errors.Is(err, ErrAuthRequired)`.
var (
	ErrInvalidArg          = &Error{Code: CodeInvalidArg}
	ErrNotFound            = &Error{Code: CodeNotFound}
	ErrProviderUnavailable = &Error{Code: CodeProviderUnavailable}
	ErrAuthRequired        = &Error{Code: CodeAuthRequired}
	ErrNetwork             = &Error{Code: CodeNetwork}
	ErrStale               = &Error{Code: CodeStale}
	ErrVault               = &Error{Code: CodeVault}
	ErrQueueFull           = &Error{Code: CodeQueueFull}
	ErrStorage             = &Error{Code: CodeStorage}
	ErrUnsupported         = &Error{Code: CodeUnsupported}
	ErrInternal            = &Error{Code: CodeInternal}
)

// ErrClosed is returned by any call on a client or provider that has been
// closed. It never comes from the core, and its Code (CodeClosed) is distinct
// from CodeInvalidArg.
var ErrClosed = &Error{Code: CodeClosed, Message: "handle is closed"}
