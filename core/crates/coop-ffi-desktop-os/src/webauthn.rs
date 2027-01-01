use crate::DesktopOsError;
use std::num::NonZeroUsize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopOrigin {
    Localhost,
    App,
}

impl DesktopOrigin {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Localhost => "http://coop-code.localhost",
            Self::App => "coop-code://app",
        }
    }
}

impl TryFrom<&str> for DesktopOrigin {
    type Error = DesktopOsError;

    fn try_from(origin: &str) -> Result<Self, Self::Error> {
        origin.parse()
    }
}

impl std::str::FromStr for DesktopOrigin {
    type Err = DesktopOsError;

    fn from_str(origin: &str) -> Result<Self, Self::Err> {
        match origin {
            "http://coop-code.localhost" => Ok(Self::Localhost),
            "coop-code://app" => Ok(Self::App),
            _ => Err(DesktopOsError::InvalidOrigin),
        }
    }
}

/// Host-supplied identity for one focused top-level document. Bind the RP to the
/// trusted application configuration, independently of the renderer's options.
pub struct WebAuthnRequest {
    pub parent_hwnd: NonZeroUsize,
    pub origin: DesktopOrigin,
    pub rp_id: String,
    pub challenge: Vec<u8>,
    pub timeout_ms: u32,
    pub require_user_verification: bool,
}

pub struct MakeCredentialRequest {
    pub request: WebAuthnRequest,
    pub rp_name: String,
    pub user_id: Vec<u8>,
    pub user_name: String,
    pub user_display_name: String,
    pub cose_algorithms: Vec<i32>,
    pub exclude_credentials: Vec<Vec<u8>>,
}

pub struct GetAssertionRequest {
    pub request: WebAuthnRequest,
    pub allow_credentials: Vec<Vec<u8>>,
}

pub struct WebAuthnAttestation {
    pub credential_id: Vec<u8>,
    pub client_data_json: Vec<u8>,
    pub attestation_object: Vec<u8>,
}

pub struct WebAuthnAssertion {
    pub credential_id: Vec<u8>,
    pub client_data_json: Vec<u8>,
    pub authenticator_data: Vec<u8>,
    pub signature: Vec<u8>,
    pub user_handle: Option<Vec<u8>>,
}

/// Win32 webauthn.dll port. Build client data from the trusted origin and challenge.
/// Reject stale document identity on completion and release native result memory.
pub trait NativeWebAuthnBridgePort {
    fn make_credential(
        &self,
        request: &MakeCredentialRequest,
    ) -> Result<WebAuthnAttestation, DesktopOsError>;

    fn get_assertion(
        &self,
        request: &GetAssertionRequest,
    ) -> Result<WebAuthnAssertion, DesktopOsError>;
}
