//! OHOS credential store backed by the HUKS universal keystore.
//!
//! HUKS owns a device-bound AES-256-GCM key per credential alias, so the
//! credential JSON never reaches the filesystem in clear text. The store writes
//! a small envelope next to the rest of the client data:
//!
//! ```text
//! "KDHK" | version (1 byte) | nonce (12 bytes) | AE tag (16 bytes) | ciphertext
//! ```
//!
//! The `OH_Huks_*` symbols come from `libhuks_ndk.z.so`. `build.rs` adds that
//! link only for `target_env = "ohos"`, so every other target is unaffected.
//! The module is compiled for OHOS only; a device is required to exercise it.

use crate::cred::CredStore;
use crate::error::{KdCode, KdError, Result};
use rand::RngCore;
use sha2::{Digest, Sha256};
use std::ffi::c_char;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::ptr;

const OH_HUKS_SUCCESS: i32 = 0;
const OH_HUKS_ERR_CODE_ITEM_NOT_EXIST: i32 = 12000011;

const OH_HUKS_TAG_TYPE_UINT: u32 = 2 << 28;
const OH_HUKS_TAG_TYPE_BYTES: u32 = 5 << 28;

const OH_HUKS_TAG_ALGORITHM: u32 = OH_HUKS_TAG_TYPE_UINT | 1;
const OH_HUKS_TAG_PURPOSE: u32 = OH_HUKS_TAG_TYPE_UINT | 2;
const OH_HUKS_TAG_KEY_SIZE: u32 = OH_HUKS_TAG_TYPE_UINT | 3;
const OH_HUKS_TAG_PADDING: u32 = OH_HUKS_TAG_TYPE_UINT | 5;
const OH_HUKS_TAG_BLOCK_MODE: u32 = OH_HUKS_TAG_TYPE_UINT | 6;
const OH_HUKS_TAG_NONCE: u32 = OH_HUKS_TAG_TYPE_BYTES | 9;
const OH_HUKS_TAG_AE_TAG: u32 = OH_HUKS_TAG_TYPE_BYTES | 10009;

const OH_HUKS_ALG_AES: u32 = 20;
const OH_HUKS_KEY_PURPOSE_ENCRYPT: u32 = 1;
const OH_HUKS_KEY_PURPOSE_DECRYPT: u32 = 2;
const OH_HUKS_AES_KEY_SIZE_256: u32 = 256;
const OH_HUKS_MODE_GCM: u32 = 32;
const OH_HUKS_PADDING_NONE: u32 = 0;

const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
const MAGIC: &[u8; 4] = b"KDHK";
const VERSION: u8 = 1;

/// `struct OH_Huks_Blob` from `native_huks_type.h`.
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct OhHuksBlob {
    size: u32,
    data: *mut u8,
}

/// The anonymous union inside `struct OH_Huks_Param`. Naming the union does not
/// change its layout.
#[repr(C)]
#[allow(dead_code)]
union OhHuksParamValue {
    bool_param: bool,
    int32_param: i32,
    uint32_param: u32,
    uint64_param: u64,
    blob: OhHuksBlob,
}

/// `struct OH_Huks_Param`.
#[repr(C)]
#[allow(dead_code)]
struct OhHuksParam {
    tag: u32,
    value: OhHuksParamValue,
}

/// `struct OH_Huks_ParamSet`. `params` is a C flexible array member; Rust never
/// indexes it, it only has to sit at the right offset.
#[repr(C)]
#[allow(dead_code)]
struct OhHuksParamSet {
    param_set_size: u32,
    params_cnt: u32,
    params: [OhHuksParam; 0],
}

/// `struct OH_Huks_Result`.
#[repr(C)]
#[allow(dead_code)]
struct OhHuksResult {
    error_code: i32,
    error_msg: *const c_char,
    data: *mut u8,
}

extern "C" {
    fn OH_Huks_InitParamSet(param_set: *mut *mut OhHuksParamSet) -> OhHuksResult;
    fn OH_Huks_AddParams(
        param_set: *mut OhHuksParamSet,
        params: *const OhHuksParam,
        count: u32,
    ) -> OhHuksResult;
    fn OH_Huks_BuildParamSet(param_set: *mut *mut OhHuksParamSet) -> OhHuksResult;
    fn OH_Huks_FreeParamSet(param_set: *mut *mut OhHuksParamSet);
    fn OH_Huks_IsKeyItemExist(
        alias: *const OhHuksBlob,
        param_set: *const OhHuksParamSet,
    ) -> OhHuksResult;
    fn OH_Huks_GenerateKeyItem(
        alias: *const OhHuksBlob,
        param_set: *const OhHuksParamSet,
        out_param_set: *mut OhHuksParamSet,
    ) -> OhHuksResult;
    fn OH_Huks_DeleteKeyItem(
        alias: *const OhHuksBlob,
        param_set: *const OhHuksParamSet,
    ) -> OhHuksResult;
    fn OH_Huks_InitSession(
        alias: *const OhHuksBlob,
        param_set: *const OhHuksParamSet,
        handle: *mut OhHuksBlob,
        token: *mut OhHuksBlob,
    ) -> OhHuksResult;
    fn OH_Huks_FinishSession(
        handle: *const OhHuksBlob,
        param_set: *const OhHuksParamSet,
        in_data: *const OhHuksBlob,
        out_data: *mut OhHuksBlob,
    ) -> OhHuksResult;
    fn OH_Huks_AbortSession(
        handle: *const OhHuksBlob,
        param_set: *const OhHuksParamSet,
    ) -> OhHuksResult;
}

enum Value<'a> {
    Uint(u32),
    Bytes(&'a [u8]),
}

/// Owns a HUKS parameter set for the duration of one operation.
struct ParamSet {
    raw: *mut OhHuksParamSet,
    /// Keeps the `OH_Huks_Param` array alive: HUKS reads it during
    /// `OH_Huks_BuildParamSet` and some NDK versions keep the pointer.
    _params: Vec<OhHuksParam>,
}

impl Drop for ParamSet {
    fn drop(&mut self) {
        unsafe { OH_Huks_FreeParamSet(&mut self.raw) };
    }
}

fn param_set(params: &[(u32, Value<'_>)]) -> Result<ParamSet> {
    let mut raw: *mut OhHuksParamSet = ptr::null_mut();
    check(
        unsafe { OH_Huks_InitParamSet(&mut raw) },
        "initialise parameter set",
    )?;

    let array: Vec<OhHuksParam> = params
        .iter()
        .map(|(tag, value)| OhHuksParam {
            tag: *tag,
            value: match value {
                Value::Uint(value) => OhHuksParamValue {
                    uint32_param: *value,
                },
                Value::Bytes(bytes) => OhHuksParamValue {
                    blob: OhHuksBlob {
                        size: bytes.len() as u32,
                        data: bytes.as_ptr() as *mut u8,
                    },
                },
            },
        })
        .collect();
    let built = check(
        unsafe { OH_Huks_AddParams(raw, array.as_ptr(), array.len() as u32) },
        "add parameter",
    )
    .and_then(|()| {
        check(
            unsafe { OH_Huks_BuildParamSet(&mut raw) },
            "build parameter set",
        )
    });

    match built {
        Ok(()) => Ok(ParamSet {
            raw,
            _params: array,
        }),
        Err(err) => {
            unsafe { OH_Huks_FreeParamSet(&mut raw) };
            Err(err)
        }
    }
}

fn check(result: OhHuksResult, step: &str) -> Result<()> {
    if result.error_code == OH_HUKS_SUCCESS {
        Ok(())
    } else {
        Err(code_error(result.error_code, step))
    }
}

fn code_error(code: i32, step: &str) -> KdError {
    KdError::storage(format!("HUKS {step} failed: {code}"))
}

fn alias_blob(alias: &str) -> OhHuksBlob {
    OhHuksBlob {
        size: alias.len() as u32,
        data: alias.as_ptr() as *mut u8,
    }
}

/// OHOS credential store: HUKS keys in the device keystore, ciphertext files in
/// the app-private data directory. Keys are hashed, so a `cred_ref` never hits
/// the filesystem verbatim and the HUKS alias stays inside the 64-character cap.
pub struct OhosHuksStore {
    dir: PathBuf,
}

impl OhosHuksStore {
    pub fn new(dir: &Path) -> Result<OhosHuksStore> {
        fs::create_dir_all(dir)?;
        Ok(OhosHuksStore {
            dir: dir.to_path_buf(),
        })
    }

    fn alias(key: &str) -> String {
        format!("kd-{}", hex(&Sha256::digest(key.as_bytes())[..16]))
    }

    fn path(&self, key: &str) -> PathBuf {
        self.dir
            .join(format!("{}.bin", hex(&Sha256::digest(key.as_bytes()))))
    }
}

impl CredStore for OhosHuksStore {
    fn store(&self, key: &str, value: &str) -> Result<()> {
        let alias = Self::alias(key);
        ensure_key(&alias)?;

        let mut nonce = [0u8; NONCE_LEN];
        rand::thread_rng().fill_bytes(&mut nonce);
        let (cipher, tag) = encrypt(&alias, &nonce, value.as_bytes())?;

        let mut envelope = Vec::with_capacity(MAGIC.len() + 1 + NONCE_LEN + TAG_LEN + cipher.len());
        envelope.extend_from_slice(MAGIC);
        envelope.push(VERSION);
        envelope.extend_from_slice(&nonce);
        envelope.extend_from_slice(&tag);
        envelope.extend_from_slice(&cipher);
        write_atomic(&self.path(key), &envelope)
    }

    fn load(&self, key: &str) -> Result<Option<String>> {
        let raw = match fs::read(self.path(key)) {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        let envelope = Envelope::parse(&raw)?;
        match decrypt(&Self::alias(key), &envelope) {
            Ok(plain) => Ok(Some(plain)),
            // The ciphertext survived a key deletion: the credential is gone for
            // good, and reporting "no entry" lets the caller re-authenticate.
            Err(err) if err.code == KdCode::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    fn delete(&self, key: &str) -> Result<()> {
        match fs::remove_file(self.path(key)) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        let alias = Self::alias(key);
        let blob = alias_blob(&alias);
        match unsafe { OH_Huks_DeleteKeyItem(&blob, ptr::null()) }.error_code {
            OH_HUKS_SUCCESS | OH_HUKS_ERR_CODE_ITEM_NOT_EXIST => Ok(()),
            code => Err(code_error(code, "delete key")),
        }
    }
}

fn ensure_key(alias: &str) -> Result<()> {
    let blob = alias_blob(alias);
    match unsafe { OH_Huks_IsKeyItemExist(&blob, ptr::null()) }.error_code {
        OH_HUKS_SUCCESS => return Ok(()),
        OH_HUKS_ERR_CODE_ITEM_NOT_EXIST => {}
        code => return Err(code_error(code, "look up key")),
    }

    let params = param_set(&[
        (OH_HUKS_TAG_ALGORITHM, Value::Uint(OH_HUKS_ALG_AES)),
        (OH_HUKS_TAG_KEY_SIZE, Value::Uint(OH_HUKS_AES_KEY_SIZE_256)),
        (
            OH_HUKS_TAG_PURPOSE,
            Value::Uint(OH_HUKS_KEY_PURPOSE_ENCRYPT | OH_HUKS_KEY_PURPOSE_DECRYPT),
        ),
        (OH_HUKS_TAG_BLOCK_MODE, Value::Uint(OH_HUKS_MODE_GCM)),
        (OH_HUKS_TAG_PADDING, Value::Uint(OH_HUKS_PADDING_NONE)),
    ])?;
    check(
        unsafe { OH_Huks_GenerateKeyItem(&blob, params.raw, ptr::null_mut()) },
        "generate key",
    )
}

fn encrypt(alias: &str, nonce: &[u8], plaintext: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
    let params = param_set(&[
        (OH_HUKS_TAG_ALGORITHM, Value::Uint(OH_HUKS_ALG_AES)),
        (OH_HUKS_TAG_KEY_SIZE, Value::Uint(OH_HUKS_AES_KEY_SIZE_256)),
        (
            OH_HUKS_TAG_PURPOSE,
            Value::Uint(OH_HUKS_KEY_PURPOSE_ENCRYPT),
        ),
        (OH_HUKS_TAG_BLOCK_MODE, Value::Uint(OH_HUKS_MODE_GCM)),
        (OH_HUKS_TAG_PADDING, Value::Uint(OH_HUKS_PADDING_NONE)),
        (OH_HUKS_TAG_NONCE, Value::Bytes(nonce)),
    ])?;
    let mut handle: u64 = 0;
    let handle_blob = open_session(alias, &params, &mut handle, "open encryption session")?;

    // GCM keeps the plaintext length and appends the 16-byte AE tag, and
    // `OH_Huks_FinishSession` has no out-parameter-set channel to return it.
    let mut out = vec![0u8; plaintext.len() + TAG_LEN];
    let mut out_blob = OhHuksBlob {
        size: out.len() as u32,
        data: out.as_mut_ptr(),
    };
    let input = OhHuksBlob {
        size: plaintext.len() as u32,
        data: plaintext.as_ptr() as *mut u8,
    };
    let result = unsafe { OH_Huks_FinishSession(&handle_blob, params.raw, &input, &mut out_blob) };
    if result.error_code != OH_HUKS_SUCCESS {
        unsafe { OH_Huks_AbortSession(&handle_blob, params.raw) };
        return Err(code_error(result.error_code, "encrypt credential"));
    }
    out.truncate((out_blob.size as usize).min(out.len()));
    if out.len() != plaintext.len() + TAG_LEN {
        return Err(KdError::vault(format!(
            "HUKS returned {} bytes; expected {} ciphertext and {TAG_LEN} tag bytes",
            out.len(),
            plaintext.len()
        )));
    }
    let tag = out.split_off(plaintext.len());
    Ok((out, tag))
}

fn decrypt(alias: &str, envelope: &Envelope<'_>) -> Result<String> {
    let params = param_set(&[
        (OH_HUKS_TAG_ALGORITHM, Value::Uint(OH_HUKS_ALG_AES)),
        (OH_HUKS_TAG_KEY_SIZE, Value::Uint(OH_HUKS_AES_KEY_SIZE_256)),
        (
            OH_HUKS_TAG_PURPOSE,
            Value::Uint(OH_HUKS_KEY_PURPOSE_DECRYPT),
        ),
        (OH_HUKS_TAG_BLOCK_MODE, Value::Uint(OH_HUKS_MODE_GCM)),
        (OH_HUKS_TAG_PADDING, Value::Uint(OH_HUKS_PADDING_NONE)),
        (OH_HUKS_TAG_NONCE, Value::Bytes(envelope.nonce)),
        (OH_HUKS_TAG_AE_TAG, Value::Bytes(envelope.tag)),
    ])?;

    let mut handle: u64 = 0;
    let handle_blob = open_session(alias, &params, &mut handle, "open decryption session")?;

    let mut out = vec![0u8; envelope.cipher.len()];
    let mut out_blob = OhHuksBlob {
        size: out.len() as u32,
        data: out.as_mut_ptr(),
    };
    let input = OhHuksBlob {
        size: envelope.cipher.len() as u32,
        data: envelope.cipher.as_ptr() as *mut u8,
    };
    let result = unsafe { OH_Huks_FinishSession(&handle_blob, params.raw, &input, &mut out_blob) };
    if result.error_code != OH_HUKS_SUCCESS {
        unsafe { OH_Huks_AbortSession(&handle_blob, params.raw) };
        return Err(code_error(result.error_code, "decrypt credential"));
    }
    out.truncate((out_blob.size as usize).min(out.len()));
    String::from_utf8(out).map_err(|_| KdError::vault("decrypted credential is not UTF-8"))
}

/// Opens a HUKS session. `handle` lives on the caller's frame and the returned
/// blob points at it, so the pair stays valid for the whole call chain.
fn open_session(
    alias: &str,
    params: &ParamSet,
    handle: &mut u64,
    step: &str,
) -> Result<OhHuksBlob> {
    let mut handle_blob = OhHuksBlob {
        size: std::mem::size_of::<u64>() as u32,
        data: handle as *mut u64 as *mut u8,
    };
    let result = unsafe {
        OH_Huks_InitSession(
            &alias_blob(alias),
            params.raw,
            &mut handle_blob,
            ptr::null_mut(),
        )
    };
    match result.error_code {
        OH_HUKS_SUCCESS => Ok(handle_blob),
        // A deleted key cannot be revived; the caller re-authenticates instead.
        OH_HUKS_ERR_CODE_ITEM_NOT_EXIST => Err(KdError::not_found(format!(
            "HUKS key is missing; cannot {step}"
        ))),
        code => Err(code_error(code, step)),
    }
}

struct Envelope<'a> {
    nonce: &'a [u8],
    tag: &'a [u8],
    cipher: &'a [u8],
}

impl<'a> Envelope<'a> {
    fn parse(raw: &'a [u8]) -> Result<Envelope<'a>> {
        let header = MAGIC.len() + 1 + NONCE_LEN + TAG_LEN;
        if raw.len() < header || &raw[..MAGIC.len()] != &MAGIC[..] {
            return Err(KdError::vault("credential envelope is corrupt"));
        }
        let version = raw[MAGIC.len()];
        if version != VERSION {
            return Err(KdError::vault(format!(
                "credential envelope version {version} is not supported"
            )));
        }
        let nonce_at = MAGIC.len() + 1;
        let tag_at = nonce_at + NONCE_LEN;
        Ok(Envelope {
            nonce: &raw[nonce_at..tag_at],
            tag: &raw[tag_at..header],
            cipher: &raw[header..],
        })
    }
}

/// Writes through a unique temporary file so a crash cannot leave a truncated
/// credential behind; the rename is atomic within the app-private directory.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_file_name(format!(".{}.tmp", uuid::Uuid::new_v4()));
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}
