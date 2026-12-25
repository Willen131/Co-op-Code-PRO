//! Manage local speech models, download cancellation and model selection.
use super::*;

impl LocalSpeech {
    pub(super) fn verify_installed(
        &self,
        model: &Model,
    ) -> Result<std::time::SystemTime, GatewayError> {
        let path = self.root.join(&model.filename);
        let modified = fs::metadata(&path)
            .and_then(|m| m.modified())
            .map_err(storage)?;
        if self.verified.lock().get(&model.id) != Some(&(modified, true)) {
            let valid = valid_file(&path, model)?
                && fs::metadata(&path)
                    .and_then(|m| m.modified())
                    .map_err(storage)?
                    == modified;
            self.verified
                .lock()
                .insert(model.id.clone(), (modified, valid));
            if !valid {
                return Err(unavailable("Speech model SHA-256 verification failed."));
            }
            self.engine.unload();
        }
        Ok(modified)
    }

    pub(super) fn models(&self, benchmarks: bool, show_paths: bool) -> Result<Value, GatewayError> {
        let selected = self.selected(&self.settings.snapshot())?;
        let download = self.download.lock().as_ref().map(|(id, _)| id.clone());
        let mut models = Vec::new();
        for model in &self.catalog.models {
            let meta = &model.metadata;
            let installed = self.installed(model);
            let mut item = json!({
                "id":model.id,"size":model.size,"name":meta["name"],"description":meta["description"],
                "languages":meta["languages"],"accuracy":0,"speed":0,"recommended":meta["recommended"],
                "supportsStreaming":false,"supportsTranslation":false,"supportsLanguageDetection":meta["supportsLanguageDetection"],
                "active":installed && selected.id==model.id,"state":if installed {"installed"}else{"downloadable"},
            });
            if benchmarks {
                item["benchmark"] = meta["benchmark"].clone();
            }
            if show_paths && installed {
                let path = self.root.join(&model.filename);
                if let Ok(source) = fs::read_link(&path) {
                    item["linkedFrom"] = json!(source.to_string_lossy());
                } else {
                    let source = self.root.join(format!("{}.source", model.filename));
                    if fs::symlink_metadata(&source).is_ok_and(|m| m.is_file() && m.len() <= 16384)
                        && let Ok(origin) = fs::read_to_string(source)
                    {
                        item["linkedFrom"] = json!(origin);
                    }
                }
            }
            if download.as_ref() == Some(&model.id) {
                let downloaded = fs::metadata(self.root.join(format!("{}.part", model.filename)))
                    .map_or(0, |m| m.len());
                item["state"] = json!(if downloaded == model.size || installed {
                    "verifying"
                } else {
                    "downloading"
                });
                item["downloaded"] = json!(downloaded);
            }
            models.push(item);
        }
        Ok(json!({"models":models}))
    }

    pub(super) fn select(&self, model: &Model) -> Result<(), GatewayError> {
        if !self.installed(model) {
            return Err(bad(
                "Install or link this speech model before selecting it.",
            ));
        }
        self.verify_installed(model)?;
        self.settings
            .apply_patch(&json!({"speechModelId":model.id}))?;
        self.engine.unload();
        Ok(())
    }

    pub(super) fn remove(&self, model: &Model) -> Result<(), GatewayError> {
        let active = self.selected(&self.settings.snapshot())?.id == model.id;
        if active {
            self.engine.unload();
        }
        self.verified.lock().remove(&model.id);
        for suffix in ["", ".source", ".verified", ".part"] {
            let file = self.root.join(format!("{}{suffix}", model.filename));
            if let Err(error) = fs::remove_file(file)
                && error.kind() != io::ErrorKind::NotFound
            {
                return Err(storage(error));
            }
        }
        if active && let Some(replacement) = self.catalog.models.iter().find(|m| self.installed(m))
        {
            self.select(replacement)?;
        }
        Ok(())
    }

    pub(super) fn link(&self, path: &str) -> Result<(), GatewayError> {
        if path.trim().is_empty() || path.encode_utf16().count() > 4096 {
            return Err(bad("Invalid speech model path."));
        }
        let source = fs::canonicalize(path.trim()).map_err(storage)?;
        fs::create_dir_all(&self.root).map_err(storage)?;
        let active = self.installed(self.selected(&self.settings.snapshot())?);
        let mut pending = vec![(source, 5)];
        let mut first = None;
        let mut left: usize = 5000;
        while let Some((file, depth)) = pending.pop() {
            if left == 0 {
                break;
            }
            left -= 1;
            let Ok(info) = fs::symlink_metadata(&file) else {
                continue;
            };
            if info.is_dir() && depth > 0 {
                if let Ok(entries) = fs::read_dir(&file) {
                    pending.extend(
                        entries
                            .take(left.saturating_sub(pending.len()))
                            .flatten()
                            .map(|e| (e.path(), depth - 1)),
                    );
                }
            } else if info.is_file() {
                for model in self.catalog.models.iter().filter(|m| m.size == info.len()) {
                    let target = self.root.join(&model.filename);
                    if self.installed(model) || !valid_file(&file, model)? {
                        continue;
                    }
                    #[cfg(windows)]
                    let linked = std::os::windows::fs::symlink_file(&file, &target);
                    #[cfg(unix)]
                    let linked = std::os::unix::fs::symlink(&file, &target);
                    if linked.is_err() {
                        use std::io::Write;
                        fs::hard_link(&file, &target).map_err(storage)?;
                        let sidecar = self.root.join(format!("{}.source", model.filename));
                        if let Err(e) = fs::File::create_new(sidecar)
                            .and_then(|mut out| out.write_all(file.to_string_lossy().as_bytes()))
                        {
                            let _ = fs::remove_file(target);
                            return Err(storage(e));
                        }
                    }
                    first.get_or_insert(model);
                    break;
                }
            }
        }
        let model = first.ok_or_else(|| {
            bad("No new matching Whisper models found. Check file size and SHA-256.")
        })?;
        if !active {
            self.select(model)?;
        }
        Ok(())
    }

    pub(super) async fn control(
        self: Arc<Self>,
        action: &str,
        payload: Value,
        show_paths: bool,
    ) -> Result<Value, GatewayError> {
        if action == "post-process" {
            return Err(GatewayError::Internal {
                reason: NO_POST_PROCESSING.into(),
            });
        }
        if action == "models/download" || action == "models/cancel" {
            let id = payload["modelId"]
                .as_str()
                .ok_or_else(|| bad("Missing modelId."))?;
            let model = self.model(id)?;
            let mut cancelled = None;
            if action == "models/cancel" {
                let cancel = self
                    .download
                    .lock()
                    .as_ref()
                    .filter(|(key, _)| key == id)
                    .map(|(_, cancel)| cancel.clone());
                if let Some(cancel) = cancel {
                    cancel.notify_one();
                    let _done = self.gate.acquire().await.map_err(storage)?;
                }
            } else {
                let _permit = self.reserve()?;
                let cancel = Arc::new(Notify::new());
                *self.download.lock() = Some((id.to_owned(), cancel.clone()));
                let _reset = DownloadGuard(&self.download);
                let was_cancelled = tokio::select! {
                    _=cancel.notified()=>true,
                    result=self.store.ensure(model)=>{
                        result.map_err(|e|unavailable(format!("Speech model download failed: {e}")))?;
                        false
                    }
                };
                if !was_cancelled {
                    self.verified.lock().remove(id);
                }
                cancelled = Some(was_cancelled);
            }
            return blocking(move || {
                let mut response = self.models(false, show_paths)?;
                if let Some(flag) = cancelled {
                    response["cancelled"] = json!(flag);
                }
                Ok(response)
            })
            .await;
        }
        let action = action.to_owned();
        blocking(move || {
            let _permit = self.reserve()?;
            match action.as_str() {
                "models/select" | "models/remove" => {
                    let model = self.model(
                        payload["modelId"]
                            .as_str()
                            .ok_or_else(|| bad("Missing modelId."))?,
                    )?;
                    if action == "models/select" {
                        self.select(model)?;
                    } else {
                        self.remove(model)?;
                    }
                }
                "models/link" => self.link(
                    payload["path"]
                        .as_str()
                        .ok_or_else(|| bad("Missing model path."))?,
                )?,
                "acceleration" => {
                    match payload["acceleration"].as_str() {
                        Some("cpu" | "auto") => {}
                        Some(gpu) if gpu.starts_with("gpu:") => {
                            return Err(unavailable("No local speech GPU devices available."));
                        }
                        _ => return Err(bad("Invalid speech acceleration.")),
                    }
                    self.settings
                        .apply_patch(&json!({"speechAcceleration":payload["acceleration"]}))?;
                    self.engine.unload();
                    return self.status();
                }
                "model-unload-timeout" => {
                    let delay = timeout_preset(payload["timeout"].as_str().unwrap_or(""))?;
                    self.settings
                        .apply_patch(&json!({"speechModelUnloadTimeout":payload["timeout"]}))?;
                    self.engine.set_timeout_preset(delay);
                    return self.status();
                }
                _ => return Err(bad("invalid_command")),
            }
            self.models(false, show_paths)
        })
        .await
    }
}
