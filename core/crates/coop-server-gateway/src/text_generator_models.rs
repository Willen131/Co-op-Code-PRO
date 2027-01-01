//! API text generation, model discovery, and explicit user-requested connection probes.
use crate::{
    AuthenticatedSession, GatewayError,
    settings_secrets::{SECRET_REDACTED, text_generator_slot},
    ws_rpc_settings::SettingsStore,
};
use parking_lot::Mutex;
use reqwest::{Client, Url, redirect::Policy};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    time::Duration,
};

type Result<T> = std::result::Result<T, GatewayError>;

fn invalid(reason: &str) -> GatewayError {
    GatewayError::BadRequest {
        reason: reason.to_owned(),
    }
}

fn unavailable() -> GatewayError {
    GatewayError::ServiceUnavailable {
        reason: "The configured text generation service could not complete this request.".into(),
    }
}

fn required<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid("Invalid text generator settings."))
}

pub(crate) fn saved_key(home: &Path, id: &str, config: &Value) -> Result<String> {
    match config["apiKey"].as_str() {
        None if config["apiKey"].is_null() => Ok(String::new()),
        Some("") => Ok(String::new()),
        Some(SECRET_REDACTED) => {
            let path = home
                .join("userdata/secrets")
                .join(format!("{}.bin", text_generator_slot(id, "apiKey", None)));
            let key = std::fs::read_to_string(path).map_err(|_| unavailable())?;
            if key.trim().is_empty() {
                return Err(unavailable());
            }
            Ok(key)
        }
        _ => Err(unavailable()),
    }
}

pub(crate) struct Connection {
    base: Url,
    pub(crate) anthropic: bool,
    key: String,
    client: Client,
}
impl Connection {
    pub(crate) fn new(config: &Value, key: String) -> Result<Self> {
        let base = Url::parse(required(config, "baseUrl")?)
            .map_err(|_| invalid("Invalid generator URL."))?;
        if !matches!(base.scheme(), "https" | "http")
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
            || base.host_str().is_none()
        {
            return Err(invalid("Invalid generator URL."));
        }
        let anthropic = match config["kind"].as_str() {
            Some("anthropic") => true,
            Some("openaiCompatible") => false,
            _ => return Err(invalid("Unknown text generator protocol.")),
        };
        let client = Client::builder()
            .redirect(Policy::none())
            .build()
            .map_err(|_| unavailable())?;
        Ok(Self {
            base,
            anthropic,
            key,
            client,
        })
    }
    fn minimax(&self) -> bool {
        self.anthropic
            && self.base.scheme() == "https"
            && self.base.port().is_none()
            && matches!(
                self.base.host_str(),
                Some("api.minimaxi.com" | "api.minimax.io")
            )
            && self.base.path().trim_end_matches('/') == "/anthropic/v1"
    }

    fn endpoint(&self, path: &str) -> Url {
        let mut url = self.base.clone();
        url.set_path(&format!("{}/{path}", url.path().trim_end_matches('/')));
        url
    }

    async fn send(&self, mut request: reqwest::RequestBuilder) -> Result<Value> {
        if self.anthropic {
            request = request.header("anthropic-version", "2023-06-01");
        }
        if self.anthropic && !self.minimax() {
            request = request.header("x-api-key", &self.key);
        } else if !self.key.is_empty() {
            request = request.bearer_auth(&self.key);
        }
        let mut response = request.send().await.map_err(|_| unavailable())?;
        if !response.status().is_success() {
            return Err(unavailable());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
            if bytes.len() + chunk.len() > 2 * 1024 * 1024 {
                return Err(unavailable());
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| unavailable())
    }

    pub(crate) async fn generate(
        &self,
        model: &str,
        prompt: &str,
        effort: Option<&str>,
    ) -> Result<(String, Value)> {
        let mut body = json!({"model":model,"messages":[{"role":"user","content":prompt}]});
        let path = if self.anthropic {
            body["max_tokens"] = json!(8192);
            "messages"
        } else {
            if let Some(effort) = effort {
                body["reasoning_effort"] = json!(effort);
            }
            "chat/completions"
        };
        let request = self.client.post(self.endpoint(path)).json(&body);
        let value = tokio::time::timeout(Duration::from_secs(120), self.send(request))
            .await
            .map_err(|_| unavailable())??;
        let usage = &value["usage"];
        let (raw, input_tokens, output_tokens, cached_tokens) = if self.anthropic {
            if matches!(
                value["stop_reason"].as_str(),
                Some("max_tokens" | "tool_use" | "refusal")
            ) {
                return Err(unavailable());
            }
            let text = value["content"]
                .as_array()
                .ok_or_else(unavailable)?
                .iter()
                .filter(|v| v["type"] == "text")
                .filter_map(|v| v["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n");
            (
                text,
                usage["input_tokens"].as_u64(),
                usage["output_tokens"].as_u64(),
                usage["cache_read_input_tokens"].as_u64(),
            )
        } else {
            let first = &value["choices"][0];
            if first["finish_reason"].as_str().is_some_and(|r| r != "stop") {
                return Err(unavailable());
            }
            (
                first["message"]["content"]
                    .as_str()
                    .ok_or_else(unavailable)?
                    .to_owned(),
                usage["prompt_tokens"].as_u64(),
                usage["completion_tokens"].as_u64(),
                usage["prompt_tokens_details"]["cached_tokens"].as_u64(),
            )
        };
        if raw.trim().is_empty() {
            return Err(unavailable());
        }
        Ok((
            raw,
            json!({"input_tokens":input_tokens,"output_tokens":output_tokens,"cached_tokens":cached_tokens,"tool_rounds":0}),
        ))
    }

    async fn discover(&self) -> Result<Vec<Value>> {
        let mut models = BTreeMap::new();
        let mut after = None::<String>;
        for _ in 0..10 {
            let mut url = self.endpoint("models");
            if self.anthropic && !self.minimax() {
                url.query_pairs_mut().append_pair("limit", "1000");
            }
            if let Some(cursor) = after.as_ref() {
                url.query_pairs_mut().append_pair("after_id", cursor);
            }
            let body = self.send(self.client.get(url)).await?;
            for entry in body["data"].as_array().ok_or_else(unavailable)? {
                let id = entry["id"].as_str().ok_or_else(unavailable)?.trim();
                if id.is_empty() {
                    continue;
                }
                let name = entry[if self.anthropic {
                    "display_name"
                } else {
                    "name"
                }]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(id);
                if !self.key.is_empty() && (id.contains(&self.key) || name.contains(&self.key)) {
                    return Err(unavailable());
                }
                models.insert(id.to_owned(), json!({"id":id,"name":name}));
            }
            if !self.anthropic || body["has_more"] != true {
                break;
            }
            let Some(cursor) = body["last_id"]
                .as_str()
                .filter(|id| !id.is_empty() && Some(*id) != after.as_deref())
            else {
                break;
            };
            after = Some(cursor.into());
        }
        Ok(models.into_values().collect())
    }
}

#[derive(Default)]
pub(crate) struct Models(Mutex<HashMap<String, ([u8; 32], Value)>>);
impl Models {
    pub(crate) async fn list(
        &self,
        input: &Value,
        store: &SettingsStore,
        home: &Path,
        session: &AuthenticatedSession,
    ) -> Result<Value> {
        if !session.has_scope("settings:write") || session.is_mcp_client {
            return Err(GatewayError::Forbidden {
                reason: "Listing text generator models requires settings:write.".into(),
            });
        }
        let settings = store.snapshot();
        if settings["managedPolicy"]["limits"]["providers"]
            .get("allowedDrivers")
            .is_some()
        {
            return Err(unavailable());
        }
        let id = required(input, "id")?;
        let saved = &settings["textGenerators"][id];
        let config = input.get("config").unwrap_or(saved);
        if !config.is_object() {
            return Err(invalid("Text generator not found."));
        }
        if ["refresh", "test"]
            .iter()
            .any(|k| input.get(k).is_some_and(|v| !v.is_boolean()))
        {
            return Err(invalid("Expected a boolean flag."));
        }
        let explicit = input
            .get("model")
            .map(|_| required(input, "model"))
            .transpose()?;
        let key = if input.get("config").is_none() {
            saved_key(home, id, saved)?
        } else {
            match config["apiKey"].as_str() {
                Some(SECRET_REDACTED) if config["baseUrl"] == saved["baseUrl"] => {
                    saved_key(home, id, saved)?
                }
                Some(SECRET_REDACTED) => String::new(),
                Some(key) => key.to_owned(),
                None if config["apiKey"].is_null() => String::new(),
                _ => return Err(invalid("Unsupported credential reference.")),
            }
        };
        let fingerprint: [u8; 32] = Sha256::new()
            .chain_update(config.to_string())
            .chain_update(key.as_bytes())
            .finalize()
            .into();
        let cached = input.get("config").is_none() && input["test"] != true;
        if cached
            && input["refresh"] != true
            && let Some((prior, models)) = self.0.lock().get(id)
            && *prior == fingerprint
        {
            return Ok(models.clone());
        }
        let connection = Connection::new(config, key)?;
        let models = tokio::time::timeout(Duration::from_secs(25), connection.discover())
            .await
            .map_err(|_| unavailable())??;
        if input["test"] == true {
            let model = explicit
                .or_else(|| {
                    models
                        .iter()
                        .find(|v| {
                            let id = v["id"].as_str().unwrap_or_default().to_ascii_lowercase();
                            ["haiku", "mini", "flash", "nano"]
                                .iter()
                                .any(|s| id.contains(s))
                        })
                        .or_else(|| models.first())
                        .and_then(|v| v["id"].as_str())
                })
                .ok_or_else(|| invalid("No model to test."))?;
            connection.generate(model, "Reply with OK.", None).await?;
            return Ok(json!({"models":models,"testedModel":model}));
        }
        let reply = json!({"models":models});
        if cached {
            let mut cache = self.0.lock();
            cache.retain(|key, _| settings["textGenerators"].get(key).is_some());
            cache.insert(id.into(), (fingerprint, reply.clone()));
        }
        Ok(reply)
    }
}
