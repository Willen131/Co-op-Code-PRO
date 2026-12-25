//! @layer L3
//! @purpose RFC 9449 ES256 (P-256) DPoP proof verifier, RFC 7638 JWK thumbprint, and atomic `dpop-proof-*` replay store
//! @invariants Rejects private `d` in JWK, enforces +-300s `iat` skew, checks `htm`/`htu`/`ath`, and consumes `(jkt, jti)` atomically in `ServerSecretStore`
//! @public-surface DPOP_CLOCK_SKEW_SECS, DpopError, DpopJwk, VerifiedDpopProof, compute_ath, jwk_thumbprint, normalize_htu, verify_dpop_proof, sign_dpop_proof

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use coop_server_runtime::{RuntimeError, ServerSecretStore};
use p256::EncodedPoint;
use p256::ecdsa::signature::{Signer as _, Verifier as _};
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

pub const DPOP_CLOCK_SKEW_SECS: i64 = 300;
pub const DPOP_REPLAY_TTL_SECS: i64 = DPOP_CLOCK_SKEW_SECS * 2;
const DPOP_REPLAY_PREFIX: &str = "dpop-proof-";
const DPOP_REPLAY_MAX_ENTRIES: usize = 8_192;

#[derive(Default)]
struct ReplayBucket {
    entries: HashMap<String, i64>,
    order: VecDeque<(i64, String)>,
}

impl ReplayBucket {
    fn seed(&mut self, mut active: Vec<(String, i64)>) {
        active.sort_by_key(|(_, ts)| *ts);
        for (marker, ts) in active {
            if !self.entries.contains_key(&marker) {
                self.entries.insert(marker.clone(), ts);
                self.order.push_back((ts, marker));
            }
        }
    }

    fn insert(&mut self, marker: String, ts: i64) {
        self.entries.insert(marker.clone(), ts);
        self.order.push_back((ts, marker));
    }

    fn prune(&mut self, now_secs: i64, to_delete: &mut Vec<String>) {
        while let Some((ts, _)) = self.order.front() {
            if !is_replay_expired(*ts, now_secs) {
                break;
            }
            if let Some((expired_ts, marker)) = self.order.pop_front()
                && self.entries.get(&marker) == Some(&expired_ts)
            {
                self.entries.remove(&marker);
                to_delete.push(marker);
            }
        }
        while self.entries.len() >= DPOP_REPLAY_MAX_ENTRIES {
            let Some((ts, marker)) = self.order.pop_front() else {
                break;
            };
            if self.entries.get(&marker) == Some(&ts) {
                self.entries.remove(&marker);
                to_delete.push(marker);
            }
        }
    }
}

static DPOP_REPLAY_CACHE: OnceLock<Mutex<HashMap<PathBuf, ReplayBucket>>> = OnceLock::new();

fn replay_cache() -> &'static Mutex<HashMap<PathBuf, ReplayBucket>> {
    DPOP_REPLAY_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn is_replay_expired(recorded_at: i64, now_secs: i64) -> bool {
    now_secs.saturating_sub(recorded_at) > DPOP_REPLAY_TTL_SECS
}

fn read_marker_timestamp(secret_store: &ServerSecretStore, marker: &str) -> Option<i64> {
    let bytes = secret_store.get(marker).ok().flatten()?;
    std::str::from_utf8(bytes.expose_secret())
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok())
}

fn scan_persisted_markers(
    secret_store: &ServerSecretStore,
    now_secs: i64,
) -> (Vec<(String, i64)>, Vec<String>) {
    let mut active = Vec::new();
    let mut expired = Vec::new();
    let Ok(entries) = fs::read_dir(secret_store.dir()) else {
        return (active, expired);
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some(marker) = name_str.strip_suffix(".bin") else {
            continue;
        };
        if !marker.starts_with(DPOP_REPLAY_PREFIX) {
            continue;
        }
        match read_marker_timestamp(secret_store, marker) {
            Some(ts) if !is_replay_expired(ts, now_secs) => active.push((marker.to_owned(), ts)),
            _ => expired.push(marker.to_owned()),
        }
    }
    (active, expired)
}

fn prune_replay_cache(secret_store: &ServerSecretStore, now_secs: i64) {
    let dir = secret_store.dir().to_path_buf();
    let needs_seed = !replay_cache().lock().contains_key(&dir);
    let mut to_delete = Vec::new();
    if needs_seed {
        let (active, expired) = scan_persisted_markers(secret_store, now_secs);
        to_delete.extend(expired);
        let mut cache = replay_cache().lock();
        cache.entry(dir.clone()).or_default().seed(active);
    }
    if let Some(bucket) = replay_cache().lock().get_mut(&dir) {
        bucket.prune(now_secs, &mut to_delete);
    }
    for marker in to_delete {
        let _ = secret_store.delete(&marker);
    }
}

fn record_replay_marker(
    secret_store: &ServerSecretStore,
    marker: &str,
    now_secs: i64,
) -> Result<(), DpopError> {
    prune_replay_cache(secret_store, now_secs);
    let ts_bytes = now_secs.to_string();
    match secret_store.create(marker, ts_bytes.as_bytes()) {
        Ok(()) => {}
        Err(RuntimeError::SecretAlreadyExists { .. }) => {
            if let Some(existing_ts) = read_marker_timestamp(secret_store, marker)
                && is_replay_expired(existing_ts, now_secs)
            {
                let _ = secret_store.delete(marker);
                match secret_store.create(marker, ts_bytes.as_bytes()) {
                    Ok(()) => {}
                    Err(RuntimeError::SecretAlreadyExists { .. }) => return Err(DpopError::Replay),
                    Err(err) => return Err(DpopError::Store(err.to_string())),
                }
            } else {
                return Err(DpopError::Replay);
            }
        }
        Err(err) => return Err(DpopError::Store(err.to_string())),
    }
    let dir = secret_store.dir().to_path_buf();
    replay_cache()
        .lock()
        .entry(dir)
        .or_default()
        .insert(marker.to_owned(), now_secs);
    Ok(())
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum DpopError {
    #[error("malformed DPoP JWT: {0}")]
    Malformed(String),
    #[error("invalid DPoP JWK: {0}")]
    InvalidJwk(String),
    #[error("DPoP signature verification failed")]
    InvalidSignature,
    #[error("DPoP claim mismatch: {0}")]
    ClaimMismatch(String),
    #[error("DPoP proof replay detected")]
    Replay,
    #[error("DPoP replay store error: {0}")]
    Store(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DpopJwk {
    pub kty: String,
    pub crv: String,
    pub x: String,
    pub y: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub d: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DpopHeader {
    typ: String,
    alg: String,
    jwk: DpopJwk,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DpopPayload {
    jti: String,
    htm: String,
    htu: String,
    iat: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ath: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedDpopProof {
    pub jkt: String,
    pub jti: String,
    pub iat: i64,
    pub ath: Option<String>,
}

pub fn sha256_b64url(input: &[u8]) -> String {
    let digest = Sha256::digest(input);
    URL_SAFE_NO_PAD.encode(digest)
}

pub fn compute_ath(access_token: &str) -> String {
    sha256_b64url(access_token.as_bytes())
}

fn decode_coord_32(label: &str, raw: &str) -> Result<[u8; 32], DpopError> {
    let bytes = URL_SAFE_NO_PAD
        .decode(raw)
        .map_err(|_| DpopError::InvalidJwk(format!("invalid base64url in `{label}`")))?;
    let arr: [u8; 32] = bytes
        .try_into()
        .map_err(|_| DpopError::InvalidJwk(format!("`{label}` must be 32 bytes")))?;
    Ok(arr)
}

/// Computes the RFC 7638 P-256 public JWK thumbprint (`jkt`) and rejects private keys.
pub fn jwk_thumbprint(jwk: &DpopJwk) -> Result<String, DpopError> {
    if jwk.d.is_some() {
        return Err(DpopError::InvalidJwk(String::from(
            "private key parameter `d` is forbidden",
        )));
    }
    if jwk.kty != "EC" || jwk.crv != "P-256" {
        return Err(DpopError::InvalidJwk(format!(
            "unsupported key type {}/{}",
            jwk.kty, jwk.crv
        )));
    }
    let _ = decode_coord_32("x", &jwk.x)?;
    let _ = decode_coord_32("y", &jwk.y)?;
    let canonical = format!(
        r#"{{"crv":"P-256","kty":"EC","x":"{}","y":"{}"}}"#,
        jwk.x, jwk.y
    );
    Ok(sha256_b64url(canonical.as_bytes()))
}

/// Normalizes an HTTP URI for RFC 9449 `htu` comparison (strips query/fragment, lowercases scheme+host).
pub fn normalize_htu(raw: &str) -> Result<String, DpopError> {
    let stripped = raw.split(['?', '#']).next().unwrap_or("");
    let Some((scheme, rest)) = stripped.split_once("://") else {
        return Err(DpopError::ClaimMismatch(format!("invalid htu `{raw}`")));
    };
    let scheme_lower = scheme.to_ascii_lowercase();
    if !matches!(scheme_lower.as_str(), "http" | "https") {
        return Err(DpopError::ClaimMismatch(format!(
            "unsupported htu scheme `{scheme}`"
        )));
    }
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return Err(DpopError::ClaimMismatch(String::from("empty htu host")));
    }
    Ok(format!(
        "{scheme_lower}://{}{path}",
        authority.to_ascii_lowercase()
    ))
}

fn verifying_key_from_jwk(jwk: &DpopJwk) -> Result<VerifyingKey, DpopError> {
    if jwk.d.is_some() {
        return Err(DpopError::InvalidJwk(String::from(
            "private key parameter `d` is forbidden",
        )));
    }
    if jwk.kty != "EC" || jwk.crv != "P-256" {
        return Err(DpopError::InvalidJwk(format!(
            "unsupported key type {}/{}",
            jwk.kty, jwk.crv
        )));
    }
    let x = decode_coord_32("x", &jwk.x)?;
    let y = decode_coord_32("y", &jwk.y)?;
    let point = EncodedPoint::from_affine_coordinates(&x.into(), &y.into(), false);
    VerifyingKey::from_encoded_point(&point)
        .map_err(|_| DpopError::InvalidJwk(String::from("point is not on P-256 curve")))
}

/// Verifies an ES256 DPoP JWT and atomically records `(jkt, jti)` in `ServerSecretStore`.
pub fn verify_dpop_proof(
    proof_jwt: &str,
    expected_htm: &str,
    expected_htu: &str,
    expected_access_token: Option<&str>,
    now_secs: i64,
    secret_store: &ServerSecretStore,
) -> Result<VerifiedDpopProof, DpopError> {
    let mut parts = proof_jwt.split('.');
    let Some(header_b64) = parts.next() else {
        return Err(DpopError::Malformed(String::from("missing header")));
    };
    let Some(payload_b64) = parts.next() else {
        return Err(DpopError::Malformed(String::from("missing payload")));
    };
    let Some(sig_b64) = parts.next() else {
        return Err(DpopError::Malformed(String::from("missing signature")));
    };
    if parts.next().is_some() {
        return Err(DpopError::Malformed(String::from("extra JWT segments")));
    }
    let header_bytes = URL_SAFE_NO_PAD
        .decode(header_b64)
        .map_err(|_| DpopError::Malformed(String::from("invalid header base64url")))?;
    let header: DpopHeader = serde_json::from_slice(&header_bytes)
        .map_err(|e| DpopError::Malformed(format!("invalid header json: {e}")))?;
    if !header.typ.eq_ignore_ascii_case("dpop+jwt") {
        return Err(DpopError::ClaimMismatch(format!("unexpected typ `{}`", header.typ)));
    }
    if header.alg != "ES256" {
        return Err(DpopError::ClaimMismatch(format!("unsupported alg `{}`", header.alg)));
    }
    let verifying_key = verifying_key_from_jwk(&header.jwk)?;
    let sig_bytes = URL_SAFE_NO_PAD
        .decode(sig_b64)
        .map_err(|_| DpopError::Malformed(String::from("invalid signature base64url")))?;
    let signature = Signature::from_slice(&sig_bytes).map_err(|_| DpopError::InvalidSignature)?;
    let signing_input = format!("{header_b64}.{payload_b64}");
    verifying_key
        .verify(signing_input.as_bytes(), &signature)
        .map_err(|_| DpopError::InvalidSignature)?;

    let payload_bytes = URL_SAFE_NO_PAD
        .decode(payload_b64)
        .map_err(|_| DpopError::Malformed(String::from("invalid payload base64url")))?;
    let payload: DpopPayload = serde_json::from_slice(&payload_bytes)
        .map_err(|e| DpopError::Malformed(format!("invalid payload json: {e}")))?;
    if payload.jti.trim().is_empty() {
        return Err(DpopError::ClaimMismatch(String::from("empty jti")));
    }
    if !payload.htm.eq_ignore_ascii_case(expected_htm) {
        return Err(DpopError::ClaimMismatch(format!("htm mismatch: {}", payload.htm)));
    }
    if normalize_htu(&payload.htu)? != normalize_htu(expected_htu)? {
        return Err(DpopError::ClaimMismatch(format!("htu mismatch: {}", payload.htu)));
    }
    if now_secs.abs_diff(payload.iat) > DPOP_CLOCK_SKEW_SECS.unsigned_abs() {
        return Err(DpopError::ClaimMismatch(String::from("iat outside +-300s window")));
    }
    if let Some(token) = expected_access_token {
        let expected_ath = compute_ath(token);
        if payload.ath.as_deref() != Some(expected_ath.as_str()) {
            return Err(DpopError::ClaimMismatch(String::from("ath mismatch")));
        }
    }
    let jkt = jwk_thumbprint(&header.jwk)?;
    let replay_key = sha256_b64url(format!("{jkt}:{}", payload.jti).as_bytes());
    let marker = format!("{DPOP_REPLAY_PREFIX}{replay_key}");
    record_replay_marker(secret_store, &marker, now_secs)?;
    Ok(VerifiedDpopProof {
        jkt,
        jti: payload.jti,
        iat: payload.iat,
        ath: payload.ath,
    })
}

/// Builds a compact ES256 DPoP JWT from a P-256 signing key.
pub fn sign_dpop_proof(
    signing_key: &SigningKey,
    jti: &str,
    htm: &str,
    htu: &str,
    iat: i64,
    access_token: Option<&str>,
) -> Result<(String, String), DpopError> {
    let vk = VerifyingKey::from(signing_key);
    let point = vk.to_encoded_point(false);
    let Some(x) = point.x() else {
        return Err(DpopError::InvalidJwk(String::from("missing x coordinate")));
    };
    let Some(y) = point.y() else {
        return Err(DpopError::InvalidJwk(String::from("missing y coordinate")));
    };
    let jwk = DpopJwk {
        kty: String::from("EC"),
        crv: String::from("P-256"),
        x: URL_SAFE_NO_PAD.encode(x),
        y: URL_SAFE_NO_PAD.encode(y),
        d: None,
    };
    let jkt = jwk_thumbprint(&jwk)?;
    let header_json = serde_json::to_vec(&DpopHeader {
        typ: String::from("dpop+jwt"),
        alg: String::from("ES256"),
        jwk,
    })
    .map_err(|e| DpopError::Malformed(e.to_string()))?;
    let payload_json = serde_json::to_vec(&DpopPayload {
        jti: jti.to_owned(),
        htm: htm.to_owned(),
        htu: htu.to_owned(),
        iat,
        ath: access_token.map(compute_ath),
    })
    .map_err(|e| DpopError::Malformed(e.to_string()))?;
    let signing_input = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(header_json),
        URL_SAFE_NO_PAD.encode(payload_json)
    );
    let sig: Signature = signing_key.sign(signing_input.as_bytes());
    let jwt = format!("{signing_input}.{}", URL_SAFE_NO_PAD.encode(sig.to_bytes()));
    Ok((jwt, jkt))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use coop_server_runtime::ServerSecretStore;
    use p256::ecdsa::SigningKey;
    use rand::rngs::OsRng;

    use super::{
        DPOP_REPLAY_MAX_ENTRIES, DPOP_REPLAY_PREFIX, DPOP_REPLAY_TTL_SECS, DpopError,
        ReplayBucket, sha256_b64url, sign_dpop_proof, verify_dpop_proof,
    };

    #[test]
    fn replay_bucket_evicts_expired_and_caps_in_order() {
        let mut bucket = ReplayBucket::default();
        let mut deleted = Vec::new();
        for i in 0..DPOP_REPLAY_MAX_ENTRIES {
            bucket.insert(format!("k-{i}"), 1_000 + i as i64);
        }
        bucket.prune(1_000 + DPOP_REPLAY_MAX_ENTRIES as i64, &mut deleted);
        assert!(bucket.entries.len() < DPOP_REPLAY_MAX_ENTRIES);
        assert_eq!(deleted.first().map(String::as_str), Some("k-0"));
    }

    #[test]
    fn iat_rejects_i64_min_without_overflow_and_prunes_expired_replay_markers()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!(
            "coop-dpop-prune-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let store = ServerSecretStore::new(&dir)?;
        let key = SigningKey::random(&mut OsRng);
        let htu = "http://127.0.0.1:3773/oauth/token";

        let (min_jwt, _) = sign_dpop_proof(&key, "jti-min", "POST", htu, i64::MIN, None)?;
        assert!(matches!(
            verify_dpop_proof(&min_jwt, "POST", htu, None, 1_700_000_000, &store),
            Err(DpopError::ClaimMismatch(_))
        ));

        let now = 1_700_000_000i64;
        let (jwt1, jkt) = sign_dpop_proof(&key, "jti-prune-1", "POST", htu, now, None)?;
        verify_dpop_proof(&jwt1, "POST", htu, None, now, &store)?;
        let marker1 = format!(
            "{DPOP_REPLAY_PREFIX}{}",
            sha256_b64url(format!("{jkt}:jti-prune-1").as_bytes())
        );
        assert!(store.get(&marker1)?.is_some());

        let later = now + DPOP_REPLAY_TTL_SECS + 10;
        let (jwt2, _) = sign_dpop_proof(&key, "jti-prune-2", "POST", htu, later, None)?;
        verify_dpop_proof(&jwt2, "POST", htu, None, later, &store)?;
        assert!(
            store.get(&marker1)?.is_none(),
            "expired dpop replay marker should be pruned from secret store"
        );

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
