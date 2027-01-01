//! Validation always uses one open process handle, from inspection through exit.
//! Runtime JSON is untrusted. Only a per-user DPAPI protected generation key
//! authenticates its contents and the selected home and desktop host scope.
use super::super::{
    ServerStartedInfo, SupervisorError, decode_hex,
    supervisor_policy::{compute_hmac_hex, verify_hmac_constant_time},
};
use super::{Image, image::file_id};
use crate::boot_paths::normalize_home_hash;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::os::windows::{
    ffi::OsStringExt,
    io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use std::{fs, io, path::Path, ptr};
use windows_sys::Win32::{
    Foundation::{FILETIME, LocalFree, WAIT_OBJECT_0, WAIT_TIMEOUT},
    Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData},
    System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        QueryFullProcessImageNameW, WaitForSingleObject,
    },
};

pub(super) struct Process {
    pub pid: u32,
    pub created: u64,
    handle: OwnedHandle,
}

impl Process {
    pub fn inspect(pid: u32, image: &Image) -> io::Result<Self> {
        // SAFETY: OpenProcess returns either null or a new owned handle.
        let raw = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                pid,
            )
        };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: raw is non-null and ownership is transferred exactly once.
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        let [mut created, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
        let mut name = vec![0u16; 32768];
        let mut len = name.len() as u32;
        // SAFETY: raw is held by handle, output buffers are sized for the respective APIs.
        if unsafe { GetProcessTimes(raw, &mut created, &mut exit, &mut kernel, &mut user) } == 0
            || unsafe { QueryFullProcessImageNameW(raw, 0, name.as_mut_ptr(), &mut len) } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let actual = std::ffi::OsString::from_wide(&name[..len as usize]);
        if file_id(&fs::File::open(&actual)?)? != image.id
            || fs::canonicalize(actual)? != fs::canonicalize(&image.path)?
        {
            return Err(io::Error::other("server executable identity mismatch"));
        }
        let created = u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime);
        Ok(Self {
            pid,
            created,
            handle,
        })
    }

    pub fn exited(&self, millis: u32) -> io::Result<bool> {
        // SAFETY: this owned handle was opened with SYNCHRONIZE.
        match unsafe { WaitForSingleObject(self.handle.as_raw_handle(), millis) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Identity {
    pub pid: u32,
    pub port: u16,
    pub host: String,
    pub environment_id: String,
    pub server_version: String,
    mode: String,
    pub binary_sha256: String,
    file_id: [u32; 3],
    process_creation_time: u64,
    started_at_ms: u64,
    sealed_key: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Record {
    #[serde(flatten)]
    pub identity: Identity,
    host_scope_hmac: String,
}

impl Identity {
    pub fn new(
        info: &ServerStartedInfo,
        process: &Process,
        image: &Image,
        secret: &str,
    ) -> io::Result<Self> {
        let sealed = crate::legacy_os_crypt::dpapi_protect(secret.as_bytes())
            .map_err(|_| io::Error::other("cannot seal desktop generation key"))?;
        Ok(Self {
            pid: process.pid,
            port: info.bound_port,
            host: info.host.clone(),
            environment_id: info.environment_id.clone(),
            server_version: env!("CARGO_PKG_VERSION").to_owned(),
            mode: "desktop".into(),
            binary_sha256: image.digest.clone(),
            file_id: image.id,
            process_creation_time: process.created,
            started_at_ms: process.created.saturating_sub(116444736000000000) / 10000,
            sealed_key: STANDARD.encode(sealed),
        })
    }

    fn message(&self, home: &Path, scope: &str) -> Result<Vec<u8>, SupervisorError> {
        Ok(serde_json::to_vec(&(
            "coop-desktop-owner-v1",
            normalize_home_hash(home),
            scope,
            self,
        ))?)
    }

    pub fn sign(self, home: &Path, scope: &str, key: &str) -> Result<Record, SupervisorError> {
        let host_scope_hmac = compute_hmac_hex(key.as_bytes(), &self.message(home, scope)?)?;
        Ok(Record {
            identity: self,
            host_scope_hmac,
        })
    }

    pub fn matches(&self, process: &Process, image: &Image) -> bool {
        self.pid == process.pid
            && self.process_creation_time == process.created
            && self.file_id == image.id
            && self.binary_sha256 == image.digest
    }
}

impl Record {
    pub fn verify(&self, home: &Path, scope: &str) -> Option<String> {
        let mut data = STANDARD.decode(&self.identity.sealed_key).ok()?;
        let input = CRYPT_INTEGER_BLOB {
            cbData: data.len().try_into().ok()?,
            pbData: data.as_mut_ptr(),
        };
        let mut out = CRYPT_INTEGER_BLOB::default();
        // SAFETY: input borrows data and output is a writable DPAPI blob.
        if unsafe {
            CryptUnprotectData(
                &input,
                ptr::null_mut(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } == 0
        {
            return None;
        }
        // SAFETY: successful DPAPI allocation has cbData bytes. Release exactly once.
        let bytes = (out.cbData == 64 && !out.pbData.is_null())
            .then(|| unsafe { std::slice::from_raw_parts(out.pbData, 64).to_vec() });
        unsafe {
            LocalFree(out.pbData.cast());
        }
        let key = String::from_utf8(bytes?).ok()?;
        let mac = decode_hex(&self.host_scope_hmac).ok()?;
        let message = self.identity.message(home, scope).ok()?;
        verify_hmac_constant_time(key.as_bytes(), &message, &mac)
            .ok()?
            .then_some(key)
    }
}
