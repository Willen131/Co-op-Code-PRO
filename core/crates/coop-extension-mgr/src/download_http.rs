use super::*;

impl ExtensionDownloader {
    pub(super) async fn try_download_from_mirror(
        &self,
        verified: &VerifiedExtensionManifest,
        url: &str,
        mirror_index: usize,
        part_path: &Path,
        cancel: &DownloadCancelToken,
        on_progress: &(impl Fn(DownloadProgress) + Send + Sync),
    ) -> Result<(), ExtensionError> {
        let manifest = verified.manifest();
        let mut existing_len = fs::metadata(part_path).map(|m| m.len()).unwrap_or(0);
        if existing_len > manifest.archive_size_bytes {
            let _ = fs::remove_file(part_path);
            existing_len = 0;
        }
        let mut response = self.network.get(url, existing_len, &manifest.id).await?;
        let status = response.status();
        let total = manifest.archive_size_bytes;
        let offset = if status == StatusCode::PARTIAL_CONTENT {
            existing_len
        } else {
            0
        };
        if matches!(status, StatusCode::OK | StatusCode::PARTIAL_CONTENT)
            && let Some(size) = response.content_length()
            && size > total.saturating_sub(offset)
        {
            return Err(ExtensionError::SizeMismatch {
                id: manifest.id.clone(),
                expected: total,
                actual: offset.saturating_add(size),
            });
        }
        let mut file = match status {
            StatusCode::RANGE_NOT_SATISFIABLE => {
                if existing_len == manifest.archive_size_bytes {
                    verify_archive_sha256_for_id(
                        &manifest.id,
                        part_path,
                        &manifest.archive_sha256,
                        manifest.archive_size_bytes,
                    )?;
                    return Ok(());
                }
                let _ = fs::remove_file(part_path);
                return Err(ExtensionError::Download {
                    id: manifest.id.clone(),
                    reason: format!(
                        "mirror `{url}` returned 416 with partial length {existing_len}"
                    ),
                });
            }
            StatusCode::PARTIAL_CONTENT => {
                let expected = format!("bytes {existing_len}-{}/{total}", total - 1);
                if existing_len == 0
                    || existing_len >= total
                    || response
                        .headers()
                        .get(CONTENT_RANGE)
                        .and_then(|v| v.to_str().ok())
                        != Some(expected.as_str())
                {
                    return Err(ExtensionError::Download {
                        id: manifest.id.clone(),
                        reason: "invalid Content-Range".into(),
                    });
                }
                OpenOptions::new()
                    .create(false)
                    .append(true)
                    .open(part_path)
                    .map_err(|err| io_err(part_path, err))?
            }
            StatusCode::OK => {
                existing_len = 0;
                OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .open(part_path)
                    .map_err(|err| io_err(part_path, err))?
            }
            _ => {
                return Err(ExtensionError::Download {
                    id: manifest.id.clone(),
                    reason: format!("mirror `{url}` returned HTTP {status}"),
                });
            }
        };
        let mut downloaded = existing_len;
        self.last_downloaded_bytes
            .store(downloaded, Ordering::SeqCst);
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|err| ExtensionError::Download {
                id: manifest.id.clone(),
                reason: format!("stream read failed from `{url}`: {err}"),
            })?
        {
            if cancel.is_cancelled() {
                return Err(ExtensionError::Cancelled {
                    id: manifest.id.clone(),
                });
            }
            let actual = downloaded.saturating_add(chunk.len() as u64);
            if actual > manifest.archive_size_bytes {
                return Err(ExtensionError::SizeMismatch {
                    id: manifest.id.clone(),
                    expected: manifest.archive_size_bytes,
                    actual,
                });
            }
            file.write_all(&chunk)
                .map_err(|err| io_err("download.part", err))?;
            downloaded = actual;
            self.last_downloaded_bytes
                .store(downloaded, Ordering::SeqCst);
            on_progress(DownloadProgress {
                url: url.to_owned(),
                mirror_index,
                downloaded_bytes: downloaded,
                total_bytes: Some(manifest.archive_size_bytes),
            });
        }
        file.flush().map_err(|err| io_err("download.part", err))?;
        file.sync_all()
            .map_err(|err| io_err("download.part", err))?;
        drop(file);
        verify_archive_sha256_for_id(
            &manifest.id,
            part_path,
            &manifest.archive_sha256,
            manifest.archive_size_bytes,
        )?;
        Ok(())
    }
}
