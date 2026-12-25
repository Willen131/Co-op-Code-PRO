use crate::native::{Buffer, check};
use crate::{
    DesktopOrigin, DesktopOsError, GetAssertionRequest, MakeCredentialRequest,
    NativeWebAuthnBridgePort, WebAuthnAssertion, WebAuthnAttestation, WebAuthnRequest,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use std::{num::NonZeroUsize, ptr};

#[repr(C)]
struct Bytes {
    data: *const u8,
    size: usize,
}

impl Bytes {
    fn borrow(bytes: &[u8]) -> Self {
        Self {
            data: bytes.as_ptr(),
            size: bytes.len(),
        }
    }
}

#[repr(C)]
struct Input {
    hwnd: usize,
    rp: *const u16,
    rp_name: *const u16,
    name: *const u16,
    display: *const u16,
    client: Bytes,
    user: Bytes,
    credentials: *const Bytes,
    algorithms: *const i32,
    credential_count: u32,
    algorithm_count: u32,
    timeout_ms: u32,
    require_uv: u32,
}

#[repr(C)]
#[derive(Default)]
struct Output {
    id: Buffer,
    payload: Buffer,
    signature: Buffer,
    user: Buffer,
}

unsafe extern "C" {
    fn coop_webauthn_version(version: *mut u32) -> i32;
    fn coop_webauthn_request(input: *const Input, output: *mut Output) -> i32;
}

impl DesktopOrigin {
    pub const fn rp_id(self) -> &'static str {
        match self {
            Self::Localhost => "coop-code.localhost",
            Self::App => "app",
        }
    }

    pub fn validate_rp_id(self, rp_id: &str) -> Result<(), DesktopOsError> {
        if self.rp_id() != rp_id {
            return Err(DesktopOsError::InvalidOrigin);
        }
        Ok(())
    }
}

fn wide(value: &str) -> Result<Vec<u16>, DesktopOsError> {
    if value.is_empty() || value.contains('\0') {
        return Err(DesktopOsError::InvalidArgument("WebAuthn text"));
    }
    Ok(value.encode_utf16().chain([0]).collect())
}

pub(super) fn client_data(
    request: &WebAuthnRequest,
    create: bool,
) -> Result<Vec<u8>, DesktopOsError> {
    request.origin.validate_rp_id(&request.rp_id)?;
    if request.challenge.is_empty() {
        return Err(DesktopOsError::InvalidArgument("WebAuthn challenge"));
    }
    let kind = if create { "create" } else { "get" };
    let challenge = URL_SAFE_NO_PAD.encode(&request.challenge);
    let origin = request.origin.as_str();
    Ok(format!(
        r#"{{"type":"webauthn.{kind}","challenge":"{challenge}","origin":"{origin}","crossOrigin":false}}"#
    ).into_bytes())
}

/// Bind this callback to the host's focused document generation, HWND and origin.
pub struct WebAuthnBridge<'a> {
    current: &'a dyn Fn(NonZeroUsize, DesktopOrigin) -> bool,
}

impl<'a> WebAuthnBridge<'a> {
    pub fn new(current: &'a dyn Fn(NonZeroUsize, DesktopOrigin) -> bool) -> Self {
        Self { current }
    }

    pub fn api_version() -> Result<u32, DesktopOsError> {
        let mut version = 0;
        check(unsafe { coop_webauthn_version(&mut version) }, "WebAuthn")?;
        Ok(version)
    }

    fn perform(
        &self,
        request: &WebAuthnRequest,
        ids: &[Vec<u8>],
        create: Option<&MakeCredentialRequest>,
    ) -> Result<(Vec<u8>, Output), DesktopOsError> {
        let client = client_data(request, create.is_some())?;
        let rp = wide(request.origin.rp_id())?;
        let credentials: Vec<_> = ids.iter().map(|id| Bytes::borrow(id)).collect();
        let invalid = |_| DesktopOsError::InvalidArgument("WebAuthn list");
        let mut input = Input {
            hwnd: request.parent_hwnd.get(),
            rp: rp.as_ptr(),
            rp_name: ptr::null(),
            name: ptr::null(),
            display: ptr::null(),
            client: Bytes::borrow(&client),
            user: Bytes::borrow(&[]),
            credentials: credentials.as_ptr(),
            credential_count: u32::try_from(ids.len()).map_err(invalid)?,
            algorithms: ptr::null(),
            algorithm_count: 0,
            timeout_ms: request.timeout_ms,
            require_uv: request.require_user_verification.into(),
        };
        let (rp_name, name, display);
        if let Some(make) = create {
            rp_name = wide(&make.rp_name)?;
            name = wide(&make.user_name)?;
            display = wide(&make.user_display_name)?;
            input.rp_name = rp_name.as_ptr();
            input.name = name.as_ptr();
            input.display = display.as_ptr();
            input.user = Bytes::borrow(&make.user_id);
            input.algorithms = make.cose_algorithms.as_ptr();
            input.algorithm_count = u32::try_from(make.cose_algorithms.len()).map_err(invalid)?;
        }
        let current = || (self.current)(request.parent_hwnd, request.origin);
        if !current() {
            return Err(DesktopOsError::WindowChanged);
        }
        let mut output = Output::default();
        // All nested input storage lives until this synchronous call returns.
        check(
            unsafe { coop_webauthn_request(&input, &mut output) },
            "WebAuthn",
        )?;
        if !current() {
            return Err(DesktopOsError::WindowChanged);
        }
        Ok((client, output))
    }
}

impl NativeWebAuthnBridgePort for WebAuthnBridge<'_> {
    fn make_credential(
        &self,
        make: &MakeCredentialRequest,
    ) -> Result<WebAuthnAttestation, DesktopOsError> {
        let (client_data_json, out) =
            self.perform(&make.request, &make.exclude_credentials, Some(make))?;
        Ok(WebAuthnAttestation {
            client_data_json,
            credential_id: out.id.bytes().to_vec(),
            attestation_object: out.payload.bytes().to_vec(),
        })
    }

    fn get_assertion(
        &self,
        get: &GetAssertionRequest,
    ) -> Result<WebAuthnAssertion, DesktopOsError> {
        let (client_data_json, out) = self.perform(&get.request, &get.allow_credentials, None)?;
        let user = out.user.bytes();
        Ok(WebAuthnAssertion {
            client_data_json,
            credential_id: out.id.bytes().to_vec(),
            authenticator_data: out.payload.bytes().to_vec(),
            signature: out.signature.bytes().to_vec(),
            user_handle: (!user.is_empty()).then(|| user.to_vec()),
        })
    }
}
