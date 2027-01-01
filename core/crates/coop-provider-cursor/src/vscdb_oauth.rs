//! Cursor desktop credential discovery and conditional token rotation.

use std::env;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::{
    Engine,
    engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD},
};
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use serde::Deserialize;
use tokio::task::spawn_blocking;

use crate::credentials::{checked_url, http_client, now, response_json};
use crate::{CursorProviderError as Error, credentials_error};

pub const DEFAULT_EXPIRY_SKEW_SECONDS: u64 = 60;
const ACCESS: &str = "cursorAuth/accessToken";
const REFRESH: &str = "cursorAuth/refreshToken";
const EMAIL: &str = "cursorAuth/cachedEmail";

pub fn resolve_state_vscdb_path(override_path: Option<&Path>) -> Result<PathBuf, Error> {
    if let Some(path) = override_path {
        return Ok(path.to_owned());
    }
    let absolute = |name: &str| {
        env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    let config = match env::consts::OS {
        "windows" => absolute("APPDATA"),
        "macos" => absolute("HOME").map(|home| home.join("Library/Application Support")),
        _ => absolute("XDG_CONFIG_HOME")
            .or_else(|| absolute("HOME").map(|home| home.join(".config"))),
    };
    config
        .map(|root| root.join("Cursor/User/globalStorage/state.vscdb"))
        .ok_or_else(|| credentials_error("state.vscdb", "missing configuration directory"))
}

#[derive(Deserialize, Debug, PartialEq, Eq)]
pub struct JwtClaims {
    pub sub: String,
    pub exp: u64,
}

impl JwtClaims {
    pub fn is_expiring(&self, now_seconds: u64, skew_seconds: u64) -> bool {
        self.exp <= now_seconds.saturating_add(skew_seconds)
    }
}

/// Decoded metadata is for expiry and account continuity only, never authorization.
pub fn decode_jwt(token: &str) -> Result<JwtClaims, Error> {
    let claims: JwtClaims = decode_payload(token)?;
    if claims.sub.trim().is_empty() {
        return Err(credentials_error("JWT", "empty subject"));
    }
    Ok(claims)
}

pub(crate) fn jwt_subject(token: &str) -> Result<String, Error> {
    #[derive(Deserialize)]
    struct Subject {
        sub: String,
    }
    let subject: Subject = decode_payload(token)?;
    if subject.sub.trim().is_empty() {
        return Err(credentials_error("JWT", "empty subject"));
    }
    Ok(subject.sub)
}

fn decode_payload<T: serde::de::DeserializeOwned>(token: &str) -> Result<T, Error> {
    let invalid = || credentials_error("JWT", "invalid token claims");
    let mut parts = token.split('.');
    let Some(header) = parts.next() else {
        return Err(invalid());
    };
    let payload = parts.next().ok_or_else(invalid)?;
    if header.is_empty() || parts.next().is_none_or(str::is_empty) || parts.next().is_some() {
        return Err(invalid());
    }
    let bytes = URL_SAFE_NO_PAD
        .decode(payload)
        .or_else(|_| URL_SAFE.decode(payload))
        .map_err(|_| invalid())?;
    serde_json::from_slice(&bytes).map_err(|_| invalid())
}

#[derive(Clone, PartialEq, Eq)]
pub struct CursorTokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub cached_email: Option<String>,
}

fn open(path: &Path, flags: OpenFlags) -> Result<Connection, Error> {
    let db = Connection::open_with_flags(path, flags)?;
    db.busy_timeout(Duration::from_millis(5000))?;
    Ok(db)
}

pub fn read_tokens(path: &Path) -> Result<CursorTokens, Error> {
    snapshot(&open(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?)
}

fn snapshot(db: &Connection) -> Result<CursorTokens, Error> {
    let mut query =
        db.prepare("SELECT key, CAST(value AS TEXT) FROM ItemTable WHERE key IN (?1, ?2, ?3)")?;
    let mut rows = query.query([ACCESS, REFRESH, EMAIL])?;
    let (mut access, mut refresh, mut email) = (None, None, None);
    while let Some(row) = rows.next()? {
        let value = row
            .get::<_, Option<String>>(1)?
            .filter(|s| !s.trim().is_empty());
        match row.get::<_, String>(0)?.as_str() {
            ACCESS => access = value,
            REFRESH => refresh = value,
            EMAIL => email = value,
            _ => continue,
        }
    }
    Ok(CursorTokens {
        access_token: access
            .ok_or_else(|| credentials_error("state.vscdb", "missing access token"))?,
        refresh_token: refresh,
        cached_email: email,
    })
}

#[derive(Deserialize)]
struct RefreshResponse {
    #[serde(alias = "accessToken")]
    access_token: String,
    #[serde(alias = "refreshToken")]
    refresh_token: Option<String>,
}

fn write_back(
    path: &Path,
    mut old: CursorTokens,
    new: RefreshResponse,
) -> Result<CursorTokens, Error> {
    let mut db = open(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // The IDE can sign out or rotate the token while the HTTP request is in flight.
    if snapshot(&tx)? != old {
        return Err(Error::ConcurrentChange);
    }
    let replace = "INSERT OR REPLACE INTO ItemTable(key, value) VALUES (?1, ?2)";
    tx.execute(replace, params![ACCESS, new.access_token])?;
    if let Some(rotated) = new.refresh_token {
        tx.execute(replace, params![REFRESH, rotated])?;
        old.refresh_token = Some(rotated);
    }
    tx.commit()?;
    old.access_token = new.access_token;
    Ok(old)
}

pub struct CursorOAuth {
    path: PathBuf,
    endpoint: reqwest::Url,
    skew_seconds: u64,
    client: reqwest::Client,
    refresh_lock: tokio::sync::Mutex<()>,
}

impl CursorOAuth {
    /// Supply a trusted OAuth endpoint independently of the desktop database.
    pub fn new(path: impl Into<PathBuf>, refresh_endpoint: &str) -> Result<Self, Error> {
        Ok(Self {
            path: path.into(),
            endpoint: checked_url(refresh_endpoint)?,
            skew_seconds: DEFAULT_EXPIRY_SKEW_SECONDS,
            client: http_client()?,
            refresh_lock: tokio::sync::Mutex::new(()),
        })
    }

    pub fn with_skew_seconds(mut self, skew_seconds: u64) -> Self {
        self.skew_seconds = skew_seconds;
        self
    }

    pub async fn load_or_refresh(&self) -> Result<CursorTokens, Error> {
        let _guard = self.refresh_lock.lock().await;
        let path = self.path.clone();
        let tokens = spawn_blocking(move || read_tokens(&path)).await??;
        let claims = decode_jwt(&tokens.access_token)?;
        if !claims.is_expiring(now()?.as_secs(), self.skew_seconds) {
            return Ok(tokens);
        }

        let refresh = tokens.refresh_token.as_deref().ok_or_else(|| {
            credentials_error("state.vscdb", "expired access token without refresh token")
        })?;
        let request = self
            .client
            .post(self.endpoint.clone())
            .form(&[("grant_type", "refresh_token"), ("refresh_token", refresh)]);
        let response: RefreshResponse = response_json(request).await?;
        let next = decode_jwt(&response.access_token)?;
        if next.sub != claims.sub
            || next.is_expiring(now()?.as_secs(), self.skew_seconds)
            || response
                .refresh_token
                .as_deref()
                .is_some_and(|s| s.trim().is_empty())
        {
            return Err(credentials_error("OAuth", "invalid refreshed credentials"));
        }
        let path = self.path.clone();
        spawn_blocking(move || write_back(&path, tokens, response)).await?
    }
}
