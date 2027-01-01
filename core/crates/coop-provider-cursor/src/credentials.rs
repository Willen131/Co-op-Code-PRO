//! Co-op API keys, Cursor token exchange and Connect DashboardService.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::{Client, RequestBuilder, Url, redirect::Policy};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{CursorOAuth, CursorProviderError as Error, credentials_error};

pub const DEFAULT_CURSOR_API_ENDPOINT: &str = "https://api2.cursor.sh";
const PAGE_SIZE: usize = 1000;
const MAX_SAFE_ID: u64 = (1 << 53) - 1;

pub(crate) fn now() -> Result<Duration, Error> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| credentials_error("clock", "invalid system time"))
}

pub(crate) fn checked_url(input: &str) -> Result<Url, Error> {
    let invalid = || credentials_error("endpoint", "expected HTTPS or loopback HTTP");
    let url = Url::parse(input).map_err(|_| invalid())?;
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if !(url.scheme() == "https" || (url.scheme() == "http" && local))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid());
    }
    Ok(url)
}

pub(crate) fn http_client() -> Result<Client, Error> {
    Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(Policy::none())
        .build()
        .map_err(|_| Error::Http)
}

pub(crate) async fn response_json<T: DeserializeOwned>(
    request: RequestBuilder,
) -> Result<T, Error> {
    let response = request.send().await.map_err(|_| Error::Http)?;
    if !response.status().is_success() {
        return Err(Error::Usage {
            status: response.status().as_u16(),
        });
    }
    response
        .json()
        .await
        .map_err(|_| Error::InvalidResponse("invalid JSON payload"))
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCredentials {
    pub version: u8,
    pub backend_url: String,
    pub api_key: String,
    pub created_at_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_expires_at_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

impl CursorCredentials {
    pub fn from_json(bytes: &[u8]) -> Result<Self, Error> {
        let value: Self = serde_json::from_slice(bytes)
            .map_err(|_| credentials_error("Co-op", "invalid credential format"))?;
        if value.version != 1 || value.api_key.trim().is_empty() {
            return Err(credentials_error("Co-op", "unsupported credentials"));
        }
        Ok(value)
    }

    pub fn to_json_bytes(&self) -> Result<Vec<u8>, Error> {
        if self.version != 1 || self.api_key.trim().is_empty() {
            return Err(credentials_error("Co-op", "unsupported credentials"));
        }
        serde_json::to_vec_pretty(self)
            .map_err(|_| credentials_error("Co-op", "failed to serialize credentials"))
    }

    pub fn is_valid_at(&self, now_ms: u128) -> bool {
        self.version == 1
            && !self.api_key.trim().is_empty()
            && self
                .api_key_expires_at_ms
                .is_none_or(|ms| u128::from(ms) > now_ms)
    }
}

/// File-backed Co-op JSON credential store (`credentialStore.ts:11-90`) with legacy migration.
pub struct CursorJsonCredentialStore {
    primary_path: std::path::PathBuf,
    legacy_path: Option<std::path::PathBuf>,
}

impl CursorJsonCredentialStore {
    pub fn new(
        primary_path: impl Into<std::path::PathBuf>,
        legacy_path: Option<std::path::PathBuf>,
    ) -> Self {
        Self {
            primary_path: primary_path.into(),
            legacy_path,
        }
    }

    pub fn load(&self) -> Result<Option<CursorCredentials>, Error> {
        if self.primary_path.exists() {
            let bytes = std::fs::read(&self.primary_path)
                .map_err(|_| credentials_error("Co-op", "failed to read credential store"))?;
            return CursorCredentials::from_json(&bytes).map(Some);
        }
        if let Some(legacy) = &self.legacy_path
            && legacy.exists()
        {
            let bytes = std::fs::read(legacy)
                .map_err(|_| credentials_error("Co-op", "failed to read legacy credential file"))?;
            let migrated = CursorCredentials::from_json(&bytes)?;
            self.save(&migrated)?;
            let _ = std::fs::remove_file(legacy);
            return Ok(Some(migrated));
        }
        Ok(None)
    }

    pub fn save(&self, creds: &CursorCredentials) -> Result<(), Error> {
        let payload = creds.to_json_bytes()?;
        if let Some(parent) = self.primary_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|_| credentials_error("Co-op", "failed to create credential dir"))?;
        }
        let tmp_path = self.primary_path.with_extension("json.coop-tmp");
        std::fs::write(&tmp_path, payload)
            .map_err(|_| credentials_error("Co-op", "failed to stage credential file"))?;
        std::fs::rename(&tmp_path, &self.primary_path)
            .map_err(|_| credentials_error("Co-op", "failed to commit credential file"))?;
        Ok(())
    }

    pub fn clear(&self) -> Result<(), Error> {
        if self.primary_path.exists() {
            std::fs::remove_file(&self.primary_path)
                .map_err(|_| credentials_error("Co-op", "failed to clear credential file"))?;
        }
        if let Some(legacy) = &self.legacy_path
            && legacy.exists()
        {
            let _ = std::fs::remove_file(legacy);
        }
        Ok(())
    }
}

pub fn resolve_api_key(stored: Option<&CursorCredentials>) -> Option<String> {
    if let Ok(value) = std::env::var("CURSOR_API_KEY")
        && !value.trim().is_empty()
    {
        return Some(value.trim().to_owned());
    }
    let at = now().ok()?.as_millis();
    stored
        .filter(|entry| entry.is_valid_at(at))
        .map(|entry| entry.api_key.clone())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Exchange {
    access_token: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Membership {
    pub user_id: u64,
    pub team_ids: Vec<u64>,
}

#[derive(Debug)]
pub struct UsageScope {
    pub team_id: Option<u64>,
    pub events: Vec<Value>,
}

#[derive(Debug)]
pub struct AccountUsage {
    pub account_key: String,
    pub scopes: Vec<UsageScope>,
}

pub struct CursorClient {
    http: Client,
    base: Url,
}

fn account_id(value: &Value) -> Result<u64, Error> {
    value
        .as_u64()
        .filter(|id| (1..=MAX_SAFE_ID).contains(id))
        .ok_or(Error::InvalidResponse("invalid account ID"))
}

impl CursorClient {
    pub fn new() -> Result<Self, Error> {
        Self::with_endpoint(DEFAULT_CURSOR_API_ENDPOINT)
    }

    pub fn with_endpoint(endpoint: &str) -> Result<Self, Error> {
        Ok(Self {
            http: http_client()?,
            base: checked_url(endpoint)?,
        })
    }

    pub async fn exchange_api_key(&self, key: &str) -> Result<String, Error> {
        if key.trim().is_empty() {
            return Err(credentials_error("API key", "empty key"));
        }
        let mut endpoint = self.base.clone();
        endpoint.set_path("/auth/exchange_user_api_key");
        let request = self.http.post(endpoint).bearer_auth(key).json(&json!({}));
        let token: Exchange = response_json(request).await?;
        if token.access_token.trim().is_empty() {
            return Err(Error::InvalidResponse("empty access token"));
        }
        Ok(token.access_token)
    }

    pub async fn access_token(
        &self,
        stored: Option<&CursorCredentials>,
        desktop: Option<&CursorOAuth>,
    ) -> Result<String, Error> {
        if let Some(key) = resolve_api_key(stored) {
            return self.exchange_api_key(&key).await;
        }
        let oauth = desktop.ok_or_else(|| credentials_error("Cursor", "no usable credentials"))?;
        Ok(oauth.load_or_refresh().await?.access_token)
    }

    async fn rpc(&self, method: &str, token: &str, body: Value) -> Result<Value, Error> {
        let mut endpoint = self.base.clone();
        endpoint.set_path(&format!("/aiserver.v1.DashboardService/{method}"));
        let request = self
            .http
            .post(endpoint)
            .bearer_auth(token)
            .header("connect-protocol-version", "1")
            .json(&body);
        let response: Value = response_json(request).await?;
        if !response.is_object()
            || ["error", "message", "code"]
                .iter()
                .any(|key| response.get(key).is_some())
        {
            return Err(Error::InvalidResponse("dashboard error"));
        }
        Ok(response)
    }

    pub async fn membership(&self, token: &str) -> Result<Membership, Error> {
        let (teams, me) = tokio::try_join!(
            self.rpc("GetTeams", token, json!({})),
            self.rpc("GetMe", token, json!({})),
        )?;
        let mut team_ids = Vec::new();
        if let Some(teams) = teams.get("teams") {
            for team in teams
                .as_array()
                .ok_or(Error::InvalidResponse("invalid teams"))?
            {
                let id = account_id(&team["id"])?;
                if !team_ids.contains(&id) {
                    team_ids.push(id);
                }
            }
        }
        Ok(Membership {
            user_id: account_id(&me["userId"])?,
            team_ids,
        })
    }

    pub async fn usage(
        &self,
        token: &str,
        start_ms: u64,
        end_ms: u64,
    ) -> Result<AccountUsage, Error> {
        if start_ms > end_ms {
            return Err(Error::InvalidResponse("invalid date window"));
        }
        let subject = crate::vscdb_oauth::jwt_subject(token)?;
        let account_key = format!("{:x}", Sha256::digest(subject));
        let membership = self.membership(token).await?;
        let mut scopes = Vec::new();
        for team in std::iter::once(None).chain(membership.team_ids.into_iter().map(Some)) {
            let events = self
                .scope(token, start_ms, end_ms, team, membership.user_id)
                .await?;
            scopes.push(UsageScope {
                team_id: team,
                events,
            });
        }
        Ok(AccountUsage {
            account_key,
            scopes,
        })
    }

    async fn scope(
        &self,
        token: &str,
        start: u64,
        end: u64,
        team: Option<u64>,
        user: u64,
    ) -> Result<Vec<Value>, Error> {
        let mut pages: Vec<Vec<Value>> = Vec::new();
        let mut total: Option<usize> = None;
        let mut count = 0usize;
        for page in 1.. {
            let limit = total.map_or(1000, |n| n.div_ceil(PAGE_SIZE) * 2 + 1);
            if page > limit {
                return Err(Error::InvalidResponse("page limit exceeded"));
            }
            let mut body = json!({
                "page": page, "pageSize": PAGE_SIZE,
                "startDate": start.to_string(), "endDate": end.to_string()
            });
            if let Some(id) = team {
                body["teamId"] = id.into();
                body["userId"] = user.into();
            }
            let mut response = self.rpc("GetFilteredUsageEvents", token, body).await?;
            let invalid = Error::InvalidResponse("inconsistent usage page");
            if let Some(value) = response.get("totalUsageEventsCount") {
                let Some(n) = value
                    .as_u64()
                    .filter(|n| *n <= MAX_SAFE_ID)
                    .and_then(|n| usize::try_from(n).ok())
                else {
                    return Err(invalid);
                };
                if total.is_some_and(|old| old != n) {
                    return Err(invalid);
                }
                total = Some(n);
            }
            let Some(fields) = response.as_object_mut() else {
                return Err(invalid);
            };
            let events = match fields.remove("usageEventsDisplay") {
                Some(Value::Array(events)) if events.len() <= PAGE_SIZE => events,
                None if fields.is_empty()
                    || (fields.len() == 1 && fields.contains_key("totalUsageEventsCount")) =>
                {
                    Vec::new()
                }
                _ => return Err(invalid),
            };
            count += events.len();
            let last = events.len() < PAGE_SIZE;
            pages.push(events);
            if last {
                break;
            }
        }
        reconcile_pages(pages, count, total.unwrap_or(count))
    }
}

// Only the final count distinguishes a repeated page boundary from identical billed events.
fn reconcile_pages(
    pages: Vec<Vec<Value>>,
    count: usize,
    total: usize,
) -> Result<Vec<Value>, Error> {
    let mut excess = count
        .checked_sub(total)
        .ok_or(Error::InvalidResponse("missing events"))?;
    let mut output = Vec::with_capacity(total);
    let mut skip = 0;
    let mut pages = pages.into_iter().peekable();
    while let Some(page) = pages.next() {
        let overlap = if let Some(next) = pages.peek()
            && excess > 0
        {
            (1..=page.len().min(next.len()))
                .rev()
                .find(|n| page[page.len() - n..] == next[..*n])
                .unwrap_or(0)
        } else {
            0
        };
        output.extend(page.into_iter().skip(skip));
        skip = excess.min(overlap);
        excess -= skip;
    }
    if excess != 0 {
        return Err(Error::InvalidResponse("inconsistent page boundaries"));
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_boundaries_preserve_distinct_identical_charges() -> Result<(), Error> {
        let billed = json!({"timestamp":"101","model":"demo"});
        let pages = vec![
            vec![billed.clone(), billed.clone()],
            vec![billed.clone(), json!(2)],
        ];
        let all = reconcile_pages(pages.clone(), 4, 4)?;
        assert_eq!(all.len(), 4);
        let reconciled = reconcile_pages(pages.clone(), 4, 3)?;
        assert_eq!(reconciled, vec![billed.clone(), billed, json!(2)]);
        assert!(reconcile_pages(pages.clone(), 4, 2).is_err());
        assert!(reconcile_pages(pages, 4, 5).is_err());
        Ok(())
    }

    #[test]
    fn json_credential_store_migrates_legacy_and_clears() -> Result<(), Error> {
        let dir = std::env::temp_dir().join(format!("coop-cursor-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).map_err(|_| Error::Http)?;
        let primary = dir.join("credentials.json");
        let legacy = dir.join("legacy-cursor.json");
        let sample = CursorCredentials {
            version: 1,
            backend_url: DEFAULT_CURSOR_API_ENDPOINT.to_owned(),
            api_key: "cur_test_key_123".to_owned(),
            created_at_ms: 1_700_000_000_000,
            api_key_expires_at_ms: Some(4_900_000_000_000),
            email: Some("dev@example.com".to_owned()),
        };
        std::fs::write(&legacy, sample.to_json_bytes()?).map_err(|_| Error::Http)?;
        let store = CursorJsonCredentialStore::new(&primary, Some(legacy.clone()));
        let loaded = store.load()?.ok_or(Error::Http)?;
        assert_eq!(loaded.api_key, "cur_test_key_123");
        assert!(!legacy.exists());
        assert!(primary.exists());
        store.clear()?;
        assert!(store.load()?.is_none());
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
