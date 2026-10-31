//! Error codes and the typed error used across the core.
//!
//! The numeric table is append-only and part of the C ABI (tech_design.md §3.8).

use std::fmt;
use std::os::raw::c_char;

/// C ABI result code. `KD_OK` is 0; every other value is a failure.
pub type kd_result = i32;

pub const KD_OK: kd_result = 0;
pub const KD_E_INVALID_ARG: kd_result = 1;
pub const KD_E_BUFFER_TOO_SMALL: kd_result = 2;
pub const KD_E_NOT_FOUND: kd_result = 3;
pub const KD_E_PROVIDER_UNAVAILABLE: kd_result = 4;
pub const KD_E_AUTH_REQUIRED: kd_result = 5;
pub const KD_E_NETWORK: kd_result = 6;
pub const KD_E_STALE: kd_result = 7;
pub const KD_E_VAULT: kd_result = 8;
pub const KD_E_QUEUE_FULL: kd_result = 9;
pub const KD_E_STORAGE: kd_result = 10;
pub const KD_E_UNSUPPORTED: kd_result = 11;
pub const KD_E_INTERNAL: kd_result = 12;

/// Symbolic form of a `kd_result`, used inside the crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KdCode {
    Ok = 0,
    InvalidArg = 1,
    BufferTooSmall = 2,
    NotFound = 3,
    ProviderUnavailable = 4,
    AuthRequired = 5,
    Network = 6,
    Stale = 7,
    Vault = 8,
    QueueFull = 9,
    Storage = 10,
    Unsupported = 11,
    Internal = 12,
}

impl KdCode {
    pub fn as_i32(self) -> i32 {
        self as i32
    }

    pub fn from_i32(code: i32) -> KdCode {
        match code {
            0 => KdCode::Ok,
            1 => KdCode::InvalidArg,
            2 => KdCode::BufferTooSmall,
            3 => KdCode::NotFound,
            4 => KdCode::ProviderUnavailable,
            5 => KdCode::AuthRequired,
            6 => KdCode::Network,
            7 => KdCode::Stale,
            8 => KdCode::Vault,
            9 => KdCode::QueueFull,
            10 => KdCode::Storage,
            11 => KdCode::Unsupported,
            _ => KdCode::Internal,
        }
    }

    /// Only these codes are retried by the sync engine (tech_design.md §6.2).
    pub fn retryable(self) -> bool {
        matches!(
            self,
            KdCode::Network | KdCode::Stale | KdCode::Storage | KdCode::QueueFull
        )
    }
}

impl fmt::Display for KdCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            KdCode::Ok => "KD_OK",
            KdCode::InvalidArg => "KD_E_INVALID_ARG",
            KdCode::BufferTooSmall => "KD_E_BUFFER_TOO_SMALL",
            KdCode::NotFound => "KD_E_NOT_FOUND",
            KdCode::ProviderUnavailable => "KD_E_PROVIDER_UNAVAILABLE",
            KdCode::AuthRequired => "KD_E_AUTH_REQUIRED",
            KdCode::Network => "KD_E_NETWORK",
            KdCode::Stale => "KD_E_STALE",
            KdCode::Vault => "KD_E_VAULT",
            KdCode::QueueFull => "KD_E_QUEUE_FULL",
            KdCode::Storage => "KD_E_STORAGE",
            KdCode::Unsupported => "KD_E_UNSUPPORTED",
            KdCode::Internal => "KD_E_INTERNAL",
        };
        f.write_str(name)
    }
}

/// Typed error carrying a stable ABI code and a human-readable message.
#[derive(Debug, Clone)]
pub struct KdError {
    pub code: KdCode,
    pub message: String,
}

impl KdError {
    pub fn new(code: KdCode, message: impl Into<String>) -> KdError {
        KdError {
            code,
            message: message.into(),
        }
    }

    pub fn invalid(message: impl Into<String>) -> KdError {
        KdError::new(KdCode::InvalidArg, message)
    }

    pub fn not_found(message: impl Into<String>) -> KdError {
        KdError::new(KdCode::NotFound, message)
    }

    pub fn unavailable(message: impl Into<String>) -> KdError {
        KdError::new(KdCode::ProviderUnavailable, message)
    }

    pub fn unsupported(message: impl Into<String>) -> KdError {
        KdError::new(KdCode::Unsupported, message)
    }

    pub fn network(message: impl Into<String>) -> KdError {
        KdError::new(KdCode::Network, message)
    }

    pub fn stale(message: impl Into<String>) -> KdError {
        KdError::new(KdCode::Stale, message)
    }

    pub fn storage(message: impl Into<String>) -> KdError {
        KdError::new(KdCode::Storage, message)
    }

    pub fn vault(message: impl Into<String>) -> KdError {
        KdError::new(KdCode::Vault, message)
    }

    pub fn auth(message: impl Into<String>) -> KdError {
        KdError::new(KdCode::AuthRequired, message)
    }

    pub fn internal(message: impl Into<String>) -> KdError {
        KdError::new(KdCode::Internal, message)
    }
}

impl fmt::Display for KdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for KdError {}

pub type Result<T> = std::result::Result<T, KdError>;

#[cfg(feature = "native")]
impl From<rusqlite::Error> for KdError {
    fn from(err: rusqlite::Error) -> KdError {
        KdError::storage(format!("sqlite: {err}"))
    }
}

impl From<std::io::Error> for KdError {
    fn from(err: std::io::Error) -> KdError {
        KdError::storage(format!("io: {err}"))
    }
}

impl From<serde_json::Error> for KdError {
    fn from(err: serde_json::Error) -> KdError {
        KdError::storage(format!("json: {err}"))
    }
}

impl From<url::ParseError> for KdError {
    fn from(err: url::ParseError) -> KdError {
        KdError::invalid(format!("url: {err}"))
    }
}

#[cfg(feature = "native")]
impl From<reqwest::Error> for KdError {
    fn from(err: reqwest::Error) -> KdError {
        KdError::network(format!("http: {err}"))
    }
}

/// Static message for `kd_error_message`. Returned pointer stays valid forever.
pub fn error_message_ptr(code: kd_result) -> *const c_char {
    let bytes: &'static [u8] = match code {
        0 => b"success\0",
        1 => b"invalid argument\0",
        2 => b"buffer too small\0",
        3 => b"not found\0",
        4 => b"provider unavailable on this platform\0",
        5 => b"authentication required\0",
        6 => b"network failure\0",
        7 => b"stale version marker\0",
        8 => b"vault error\0",
        9 => b"queue full\0",
        10 => b"local storage failure\0",
        11 => b"operation not supported\0",
        _ => b"internal error\0",
    };
    bytes.as_ptr() as *const c_char
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_stable() {
        assert_eq!(KdCode::Ok.as_i32(), 0);
        assert_eq!(KdCode::InvalidArg.as_i32(), 1);
        assert_eq!(KdCode::Internal.as_i32(), 12);
        for code in 0..=12 {
            assert_eq!(KdCode::from_i32(code).as_i32(), code);
        }
        assert_eq!(KdCode::from_i32(99).as_i32(), 12);
    }

    #[test]
    fn messages_are_non_null() {
        for code in 0..=12 {
            let ptr = error_message_ptr(code);
            assert!(!ptr.is_null());
            let text = unsafe { std::ffi::CStr::from_ptr(ptr) };
            assert!(!text.to_bytes().is_empty());
        }
        let unknown = unsafe { std::ffi::CStr::from_ptr(error_message_ptr(999)) };
        assert_eq!(unknown.to_str().unwrap(), "internal error");
    }

    #[test]
    fn retry_classification() {
        assert!(KdCode::Network.retryable());
        assert!(KdCode::Stale.retryable());
        assert!(KdCode::Storage.retryable());
        assert!(KdCode::QueueFull.retryable());
        assert!(!KdCode::Vault.retryable());
        assert!(!KdCode::InvalidArg.retryable());
        assert!(!KdCode::AuthRequired.retryable());
    }
}
