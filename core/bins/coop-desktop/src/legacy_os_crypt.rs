//! @layer L4
//! @purpose Native Win32 DPAPI + BCrypt AES-256-GCM decryptor for legacy Electron OSCrypt, catalog & cookies
//! @invariants Zero external crypto crates; zero PowerShell; zero unwrap/expect/todo; never logs secrets; <= 600 LOC
//! @public-surface OsCryptError, LegacyCookie, unwrap_local_state_key, decrypt_v10, strip_chromium_v24_domain_hash, import_legacy_connection_catalog, read_legacy_partition_cookies

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering, compiler_fence};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};

use crate::keyring_store::DesktopKeyringStore;

const DPAPI_PREFIX: &[u8] = b"DPAPI";
const V10_PREFIX: &[u8] = b"v10";
const GCM_NONCE_LEN: usize = 12;
const GCM_TAG_LEN: usize = 16;
const AES_KEY_LEN: usize = 32;
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, thiserror::Error)]
pub enum OsCryptError {
    #[error("OSCrypt decryption is only implemented on Windows")]
    UnsupportedPlatform,
    #[error("unsupported Chromium app-bound v20 encrypted key")]
    UnsupportedAppBoundV20,
    #[error("invalid Local State JSON: {0}")]
    InvalidLocalState(String),
    #[error("invalid OSCrypt payload: {0}")]
    InvalidPayload(&'static str),
    #[error("invalid partition name `{0}`")]
    InvalidPartition(String),
    #[error("Win32 {api} failed with code 0x{code:08x}")]
    Win32 { api: &'static str, code: u32 },
    #[error("decrypted payload is not valid UTF-8")]
    InvalidUtf8,
    #[error("keyring error: {0}")]
    Keyring(#[from] crate::keyring_store::KeyringError),
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io error during {op}: {source}")]
    Io { op: &'static str, #[source] source: std::io::Error },
}

#[derive(Clone, PartialEq, Eq)]
pub struct LegacyCookie {
    pub host_key: String,
    pub name: String,
    pub value: String,
    pub path: String,
    pub expires_utc: i64,
    pub is_secure: bool,
    pub is_httponly: bool,
    pub samesite: i64,
}

impl fmt::Debug for LegacyCookie {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LegacyCookie")
            .field("host_key", &self.host_key)
            .field("name", &self.name)
            .field("value", &"<redacted>")
            .field("path", &self.path)
            .field("expires_utc", &self.expires_utc)
            .field("is_secure", &self.is_secure)
            .field("is_httponly", &self.is_httponly)
            .field("samesite", &self.samesite)
            .finish()
    }
}

#[derive(Deserialize)]
struct LocalStateJson {
    os_crypt: Option<OsCryptJson>,
}

#[derive(Deserialize)]
struct OsCryptJson {
    encrypted_key: Option<String>,
    app_bound_encrypted_key: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyCatalogJson {
    encrypted_catalog: String,
}

pub(crate) fn zeroize_bytes(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        // SAFETY: `b` is a valid, uniquely borrowed byte within `buf`.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

/// Strips Chromium v24+ SHA-256(host_key) 32-byte domain hash prefix if present.
pub fn strip_chromium_v24_domain_hash<'a>(host_key: &str, plaintext: &'a [u8]) -> &'a [u8] {
    if plaintext.len() >= 32 {
        let digest = Sha256::digest(host_key.as_bytes());
        if &plaintext[..32] == digest.as_slice() {
            return &plaintext[32..];
        }
    }
    plaintext
}

/// Parses `<local_state_path>` (`os_crypt.encrypted_key`), strips `"DPAPI"`, and unwraps via Win32 DPAPI.
pub fn unwrap_local_state_key(local_state_path: &Path) -> Result<[u8; AES_KEY_LEN], OsCryptError> {
    let raw_text = fs::read_to_string(local_state_path)
        .map_err(|source| OsCryptError::Io { op: "read Local State", source })?;
    let parsed: LocalStateJson = serde_json::from_str(&raw_text)
        .map_err(|e| OsCryptError::InvalidLocalState(e.to_string()))?;
    let os_crypt = parsed
        .os_crypt
        .ok_or_else(|| OsCryptError::InvalidLocalState(String::from("missing os_crypt object")))?;
    let Some(b64_key) = os_crypt.encrypted_key.filter(|s| !s.is_empty()) else {
        if os_crypt.app_bound_encrypted_key.is_some() {
            return Err(OsCryptError::UnsupportedAppBoundV20);
        }
        return Err(OsCryptError::InvalidLocalState(String::from("missing encrypted_key")));
    };
    let mut decoded = BASE64
        .decode(b64_key.trim())
        .map_err(|_| OsCryptError::InvalidPayload("invalid base64 encrypted_key"))?;
    if decoded.len() <= DPAPI_PREFIX.len() || &decoded[..DPAPI_PREFIX.len()] != DPAPI_PREFIX {
        zeroize_bytes(&mut decoded);
        return Err(OsCryptError::InvalidPayload("missing DPAPI prefix"));
    }
    let res = dpapi_unprotect(&decoded[DPAPI_PREFIX.len()..]);
    zeroize_bytes(&mut decoded);
    let mut key_bytes = res?;
    if key_bytes.len() != AES_KEY_LEN {
        zeroize_bytes(&mut key_bytes);
        return Err(OsCryptError::InvalidPayload("unwrapped key is not 32 bytes"));
    }
    let mut key = [0u8; AES_KEY_LEN];
    key.copy_from_slice(&key_bytes);
    zeroize_bytes(&mut key_bytes);
    Ok(key)
}

/// Decrypts a Chromium OSCrypt `v10 || 12B nonce || ciphertext || 16B GCM tag` blob via Win32 BCrypt.
pub fn decrypt_v10(key: &[u8; AES_KEY_LEN], blob: &[u8]) -> Result<Vec<u8>, OsCryptError> {
    if blob.len() < V10_PREFIX.len() + GCM_NONCE_LEN + GCM_TAG_LEN
        || &blob[..V10_PREFIX.len()] != V10_PREFIX
    {
        return Err(OsCryptError::InvalidPayload("blob missing v10 prefix or truncated"));
    }
    let nonce_start = V10_PREFIX.len();
    let nonce_end = nonce_start + GCM_NONCE_LEN;
    let tag_start = blob.len() - GCM_TAG_LEN;
    let nonce = &blob[nonce_start..nonce_end];
    let ciphertext = &blob[nonce_end..tag_start];
    let tag = &blob[tag_start..];
    bcrypt_gcm_decrypt(key, nonce, ciphertext, tag)
}

/// Encrypts a payload into Chromium OSCrypt `v10` format using Win32 BCrypt (used in round-trip tests).
#[cfg(windows)]
pub fn encrypt_v10(
    key: &[u8; AES_KEY_LEN],
    nonce: &[u8; GCM_NONCE_LEN],
    plaintext: &[u8],
) -> Result<Vec<u8>, OsCryptError> {
    win32::bcrypt_gcm_encrypt(key, nonce, plaintext)
}

/// Wraps bytes with Win32 DPAPI (`CRYPTPROTECT_UI_FORBIDDEN`) for current user (used in round-trip tests).
#[cfg(windows)]
pub fn dpapi_protect(plaintext: &[u8]) -> Result<Vec<u8>, OsCryptError> {
    win32::dpapi_protect(plaintext)
}

/// Imports legacy `<home_dir>/userdata/connection-catalog.json` into `keyring` if absent.
/// Never modifies or deletes the legacy source file.
pub fn import_legacy_connection_catalog(
    home_dir: &Path,
    keyring: &DesktopKeyringStore,
) -> Result<bool, OsCryptError> {
    if let Some(existing) = keyring.get_connection_catalog()?
        && !existing.is_empty()
    {
        return Ok(false);
    }
    let catalog_path = home_dir.join("userdata").join("connection-catalog.json");
    if !catalog_path.is_file() {
        return Ok(false);
    }
    let raw = fs::read_to_string(&catalog_path)
        .map_err(|source| OsCryptError::Io { op: "read connection-catalog.json", source })?;
    let parsed: LegacyCatalogJson = serde_json::from_str(&raw)
        .map_err(|_| OsCryptError::InvalidPayload("malformed connection-catalog.json"))?;
    let blob = BASE64
        .decode(parsed.encrypted_catalog.trim())
        .map_err(|_| OsCryptError::InvalidPayload("invalid base64 encryptedCatalog"))?;
    let migrated = home_dir.join("userdata/desktop-userdata/Local State");
    let local_state = if migrated.is_file() { migrated } else { home_dir.join("desktop-userdata/Local State") };
    let mut key = unwrap_local_state_key(&local_state)?;
    let dec = decrypt_v10(&key, &blob);
    zeroize_bytes(&mut key);
    let mut plaintext = dec?;
    let text = match std::str::from_utf8(&plaintext) {
        Ok(s) => s.to_owned(),
        Err(_) => {
            zeroize_bytes(&mut plaintext);
            return Err(OsCryptError::InvalidUtf8);
        }
    };
    zeroize_bytes(&mut plaintext);
    keyring.set_connection_catalog(&text)?;
    Ok(true)
}

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn create(prefix: &str) -> Result<Self, OsCryptError> {
        let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
        fs::create_dir_all(&dir)
            .map_err(|source| OsCryptError::Io { op: "create temp dir", source })?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Copies `Partitions/<partition>/Network/Cookies` (plus `-wal`/`-shm`) to a temp dir,
/// opens read-only, decrypts `v10` rows (stripping v24 domain hash when `meta.version >= 24`),
/// and returns cookies ready for WebView2/CEF injection without mutating the source.
pub fn read_legacy_partition_cookies(
    home_dir: &Path,
    partition_name: &str,
) -> Result<Vec<LegacyCookie>, OsCryptError> {
    if partition_name.is_empty()
        || partition_name == "."
        || partition_name == ".."
        || partition_name.contains(['/', '\\', '\0'])
    {
        return Err(OsCryptError::InvalidPartition(partition_name.to_owned()));
    }
    let src_dir = home_dir
        .join("desktop-userdata")
        .join("Partitions")
        .join(partition_name)
        .join("Network");
    let src_db = src_dir.join("Cookies");
    if !src_db.is_file() {
        return Ok(Vec::new());
    }
    let local_state = home_dir.join("desktop-userdata").join("Local State");
    let mut key = unwrap_local_state_key(&local_state)?;
    let result = read_cookies_from_copied_db(&src_dir, &key);
    zeroize_bytes(&mut key);
    result
}

fn read_cookies_from_copied_db(
    src_dir: &Path,
    key: &[u8; AES_KEY_LEN],
) -> Result<Vec<LegacyCookie>, OsCryptError> {
    let tmp = TempDirGuard::create("coop-legacy-cookies")?;
    let dst_db = tmp.path().join("Cookies");
    fs::copy(src_dir.join("Cookies"), &dst_db)
        .map_err(|source| OsCryptError::Io { op: "copy Cookies DB", source })?;
    for suffix in ["Cookies-wal", "Cookies-shm"] {
        let sidecar = src_dir.join(suffix);
        if sidecar.is_file() {
            let _ = fs::copy(&sidecar, tmp.path().join(suffix));
        }
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(&dst_db, flags)?;
    let meta_version: i64 = conn
        .query_row("SELECT value FROM meta WHERE key = 'version'", [], |row| {
            let raw: String = row.get(0)?;
            Ok(raw.trim().parse::<i64>().unwrap_or(0))
        })
        .unwrap_or(0);
    let mut stmt = conn.prepare(
        "SELECT host_key, name, value, encrypted_value, path, expires_utc, \
         is_secure, is_httponly, samesite FROM cookies",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let host_key: String = row.get(0)?;
        let name: String = row.get(1)?;
        let plain_fallback: String = row.get(2)?;
        let enc: Vec<u8> = row.get(3)?;
        let value = if enc.starts_with(V10_PREFIX) {
            let Ok(mut dec) = decrypt_v10(key, &enc) else {
                tracing::debug!(host = %host_key, "skipped undecryptable legacy v10 cookie");
                continue;
            };
            let slice = if meta_version >= 24 {
                strip_chromium_v24_domain_hash(&host_key, &dec)
            } else {
                dec.as_slice()
            };
            let decoded = std::str::from_utf8(slice).ok().map(str::to_owned);
            zeroize_bytes(&mut dec);
            match decoded {
                Some(v) => v,
                None => continue,
            }
        } else if enc.is_empty() {
            plain_fallback
        } else {
            continue;
        };
        out.push(LegacyCookie {
            host_key,
            name,
            value,
            path: row.get(4)?,
            expires_utc: row.get(5)?,
            is_secure: row.get::<_, i64>(6)? != 0,
            is_httponly: row.get::<_, i64>(7)? != 0,
            samesite: row.get(8)?,
        });
    }
    Ok(out)
}

#[cfg(not(windows))]
fn dpapi_unprotect(_data: &[u8]) -> Result<Vec<u8>, OsCryptError> {
    Err(OsCryptError::UnsupportedPlatform)
}

#[cfg(not(windows))]
fn bcrypt_gcm_decrypt(
    _key: &[u8; AES_KEY_LEN],
    _nonce: &[u8],
    _ciphertext: &[u8],
    _tag: &[u8],
) -> Result<Vec<u8>, OsCryptError> {
    Err(OsCryptError::UnsupportedPlatform)
}

#[cfg(windows)]
use win32::{bcrypt_gcm_decrypt, dpapi_unprotect};

#[cfg(windows)]
mod win32 {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::ptr;

    use super::{AES_KEY_LEN, GCM_NONCE_LEN, GCM_TAG_LEN, OsCryptError, V10_PREFIX, zeroize_bytes};

    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;
    const BCRYPT_AUTH_MODE_INFO_VERSION: u32 = 1;
    const AES_ALG: &[u16] = &[65, 69, 83, 0];
    const CHAINING_MODE: &[u16] = &[67, 104, 97, 105, 110, 105, 110, 103, 77, 111, 100, 101, 0];
    const CHAIN_MODE_GCM: &[u16] = &[67, 104, 97, 105, 110, 105, 110, 103, 77, 111, 100, 101, 71, 67, 77, 0];

    #[repr(C)]
    struct DataBlob { cb_data: u32, pb_data: *mut u8 }

    #[repr(C)]
    struct BcryptAuthCipherModeInfo {
        cb_size: u32, dw_info_version: u32,
        pb_nonce: *mut u8, cb_nonce: u32,
        pb_auth_data: *mut u8, cb_auth_data: u32,
        pb_tag: *mut u8, cb_tag: u32,
        pb_mac_context: *mut u8, cb_mac_context: u32,
        cb_aad: u32, cb_data: u64, dw_flags: u32,
    }

    #[link(name = "crypt32")]
    unsafe extern "system" {
        fn CryptUnprotectData(inp: *const DataBlob, descr: *mut *mut u16, ent: *const DataBlob, res: *mut c_void, prompt: *mut c_void, flags: u32, out: *mut DataBlob) -> i32;
        fn CryptProtectData(inp: *const DataBlob, descr: *const u16, ent: *const DataBlob, res: *mut c_void, prompt: *mut c_void, flags: u32, out: *mut DataBlob) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LocalFree(h_mem: *mut c_void) -> *mut c_void;
        fn GetLastError() -> u32;
    }

    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptOpenAlgorithmProvider(ph: *mut *mut c_void, alg: *const u16, imp: *const u16, flags: u32) -> i32;
        fn BCryptCloseAlgorithmProvider(h: *mut c_void, flags: u32) -> i32;
        fn BCryptSetProperty(h: *mut c_void, prop: *const u16, inp: *const u8, cb: u32, flags: u32) -> i32;
        fn BCryptGenerateSymmetricKey(alg: *mut c_void, ph: *mut *mut c_void, obj: *mut u8, cb_obj: u32, sec: *const u8, cb_sec: u32, flags: u32) -> i32;
        fn BCryptDestroyKey(h: *mut c_void) -> i32;
        fn BCryptDecrypt(key: *mut c_void, inp: *const u8, cb_in: u32, pad: *mut c_void, iv: *mut u8, cb_iv: u32, out: *mut u8, cb_out: u32, res: *mut u32, flags: u32) -> i32;
        fn BCryptEncrypt(key: *mut c_void, inp: *const u8, cb_in: u32, pad: *mut c_void, iv: *mut u8, cb_iv: u32, out: *mut u8, cb_out: u32, res: *mut u32, flags: u32) -> i32;
    }

    struct LocalBlobGuard(DataBlob);
    impl Drop for LocalBlobGuard {
        fn drop(&mut self) {
            if !self.0.pb_data.is_null() {
                // SAFETY: `pb_data` was allocated by CryptUnprotectData/CryptProtectData of size `cb_data`.
                let slice = unsafe {
                    std::slice::from_raw_parts_mut(self.0.pb_data, self.0.cb_data as usize)
                };
                zeroize_bytes(slice);
                // SAFETY: `pb_data` is a LocalAlloc buffer owned exclusively by this guard.
                unsafe { LocalFree(self.0.pb_data.cast()) };
                self.0.pb_data = ptr::null_mut();
            }
        }
    }

    struct BcryptAlgGuard(*mut c_void);
    impl Drop for BcryptAlgGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Valid algorithm handle opened by BCryptOpenAlgorithmProvider.
                unsafe { BCryptCloseAlgorithmProvider(self.0, 0) };
            }
        }
    }

    struct BcryptKeyGuard(*mut c_void);
    impl Drop for BcryptKeyGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Valid key handle created by BCryptGenerateSymmetricKey.
                unsafe { BCryptDestroyKey(self.0) };
            }
        }
    }

    fn u32_len(len: usize) -> Result<u32, OsCryptError> {
        u32::try_from(len).map_err(|_| OsCryptError::InvalidPayload("buffer exceeds u32::MAX"))
    }

    fn dpapi_call(data: &[u8], protect: bool) -> Result<Vec<u8>, OsCryptError> {
        let in_blob = DataBlob { cb_data: u32_len(data.len())?, pb_data: data.as_ptr().cast_mut() };
        let mut out_guard = LocalBlobGuard(DataBlob { cb_data: 0, pb_data: ptr::null_mut() });
        // SAFETY: Valid input blob and writable output blob; UI forbidden; output freed by LocalBlobGuard.
        let ok = unsafe {
            if protect {
                CryptProtectData(&in_blob, ptr::null(), ptr::null(), ptr::null_mut(), ptr::null_mut(), CRYPTPROTECT_UI_FORBIDDEN, &mut out_guard.0)
            } else {
                CryptUnprotectData(&in_blob, ptr::null_mut(), ptr::null(), ptr::null_mut(), ptr::null_mut(), CRYPTPROTECT_UI_FORBIDDEN, &mut out_guard.0)
            }
        };
        if ok == 0 || out_guard.0.pb_data.is_null() {
            // SAFETY: Reads thread-local Win32 error code immediately after failed call.
            let code = unsafe { GetLastError() };
            let api = if protect { "CryptProtectData" } else { "CryptUnprotectData" };
            return Err(OsCryptError::Win32 { api, code });
        }
        // SAFETY: `pb_data` is valid for `cb_data` bytes as guaranteed by DPAPI.
        Ok(unsafe { std::slice::from_raw_parts(out_guard.0.pb_data, out_guard.0.cb_data as usize) }.to_vec())
    }

    pub fn dpapi_unprotect(data: &[u8]) -> Result<Vec<u8>, OsCryptError> { dpapi_call(data, false) }
    pub fn dpapi_protect(plaintext: &[u8]) -> Result<Vec<u8>, OsCryptError> { dpapi_call(plaintext, true) }
    fn open_aes_gcm_key(key: &[u8; AES_KEY_LEN]) -> Result<(BcryptAlgGuard, BcryptKeyGuard), OsCryptError> {
        let mut alg_handle: *mut c_void = ptr::null_mut();
        // SAFETY: Null-terminated UTF-16 AES algorithm name and valid output pointer.
        let st = unsafe { BCryptOpenAlgorithmProvider(&mut alg_handle, AES_ALG.as_ptr(), ptr::null(), 0) };
        if st != 0 {
            return Err(OsCryptError::Win32 { api: "BCryptOpenAlgorithmProvider", code: st.cast_unsigned() });
        }
        let alg = BcryptAlgGuard(alg_handle);
        let mode_bytes = std::mem::size_of_val(CHAIN_MODE_GCM);
        // SAFETY: Valid algorithm handle and UTF-16 property name/value buffers.
        let st = unsafe {
            BCryptSetProperty(
                alg.0, CHAINING_MODE.as_ptr(), CHAIN_MODE_GCM.as_ptr().cast(), u32_len(mode_bytes)?, 0,
            )
        };
        if st != 0 {
            return Err(OsCryptError::Win32 { api: "BCryptSetProperty", code: st.cast_unsigned() });
        }
        let mut key_handle: *mut c_void = ptr::null_mut();
        // SAFETY: Valid algorithm handle and 32-byte key buffer; BCrypt allocates key object internally.
        let st = unsafe {
            BCryptGenerateSymmetricKey(
                alg.0, &mut key_handle, ptr::null_mut(), 0, key.as_ptr(), u32_len(key.len())?, 0,
            )
        };
        if st != 0 {
            return Err(OsCryptError::Win32 { api: "BCryptGenerateSymmetricKey", code: st.cast_unsigned() });
        }
        Ok((alg, BcryptKeyGuard(key_handle)))
    }

    fn make_auth_info(
        nonce: &[u8],
        tag_ptr: *mut u8,
        tag_len: usize,
    ) -> Result<BcryptAuthCipherModeInfo, OsCryptError> {
        Ok(BcryptAuthCipherModeInfo {
            cb_size: u32_len(size_of::<BcryptAuthCipherModeInfo>())?,
            dw_info_version: BCRYPT_AUTH_MODE_INFO_VERSION,
            pb_nonce: nonce.as_ptr().cast_mut(),
            cb_nonce: u32_len(nonce.len())?,
            pb_auth_data: ptr::null_mut(),
            cb_auth_data: 0,
            pb_tag: tag_ptr,
            cb_tag: u32_len(tag_len)?,
            pb_mac_context: ptr::null_mut(),
            cb_mac_context: 0,
            cb_aad: 0,
            cb_data: 0,
            dw_flags: 0,
        })
    }

    pub fn bcrypt_gcm_decrypt(
        key: &[u8; AES_KEY_LEN],
        nonce: &[u8],
        ciphertext: &[u8],
        tag: &[u8],
    ) -> Result<Vec<u8>, OsCryptError> {
        let (_alg, key_guard) = open_aes_gcm_key(key)?;
        let mut auth = make_auth_info(nonce, tag.as_ptr().cast_mut(), tag.len())?;
        let mut out = vec![0u8; ciphertext.len()];
        let mut dummy = [0u8; 1];
        let in_ptr = if ciphertext.is_empty() { dummy.as_ptr() } else { ciphertext.as_ptr() };
        let out_ptr = if out.is_empty() { dummy.as_mut_ptr() } else { out.as_mut_ptr() };
        let mut written: u32 = 0;
        // SAFETY: Key handle, auth info, input and output buffers are valid for their given lengths.
        let st = unsafe {
            BCryptDecrypt(
                key_guard.0,
                in_ptr,
                u32_len(ciphertext.len())?,
                (&mut auth as *mut BcryptAuthCipherModeInfo).cast(),
                ptr::null_mut(),
                0,
                out_ptr,
                u32_len(out.len())?,
                &mut written,
                0,
            )
        };
        if st != 0 {
            zeroize_bytes(&mut out);
            return Err(OsCryptError::Win32 { api: "BCryptDecrypt", code: st.cast_unsigned() });
        }
        out.truncate(written as usize);
        Ok(out)
    }

    pub fn bcrypt_gcm_encrypt(
        key: &[u8; AES_KEY_LEN],
        nonce: &[u8; GCM_NONCE_LEN],
        plaintext: &[u8],
    ) -> Result<Vec<u8>, OsCryptError> {
        let (_alg, key_guard) = open_aes_gcm_key(key)?;
        let mut tag = [0u8; GCM_TAG_LEN];
        let mut auth = make_auth_info(nonce, tag.as_mut_ptr(), tag.len())?;
        let mut ciphertext = vec![0u8; plaintext.len()];
        let mut dummy = [0u8; 1];
        let in_ptr = if plaintext.is_empty() { dummy.as_ptr() } else { plaintext.as_ptr() };
        let out_ptr = if ciphertext.is_empty() { dummy.as_mut_ptr() } else { ciphertext.as_mut_ptr() };
        let mut written: u32 = 0;
        // SAFETY: Key handle, auth info (with mutable tag buffer), input and output buffers are valid.
        let st = unsafe {
            BCryptEncrypt(
                key_guard.0,
                in_ptr,
                u32_len(plaintext.len())?,
                (&mut auth as *mut BcryptAuthCipherModeInfo).cast(),
                ptr::null_mut(),
                0,
                out_ptr,
                u32_len(ciphertext.len())?,
                &mut written,
                0,
            )
        };
        if st != 0 {
            return Err(OsCryptError::Win32 { api: "BCryptEncrypt", code: st.cast_unsigned() });
        }
        ciphertext.truncate(written as usize);
        let mut out = Vec::with_capacity(V10_PREFIX.len() + GCM_NONCE_LEN + ciphertext.len() + GCM_TAG_LEN);
        out.extend_from_slice(V10_PREFIX);
        out.extend_from_slice(nonce);
        out.extend_from_slice(&ciphertext);
        out.extend_from_slice(&tag);
        Ok(out)
    }
}
