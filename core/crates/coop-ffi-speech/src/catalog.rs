use reqwest::{Client, StatusCode, header};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    io,
    path::{Path, PathBuf},
};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncWriteExt},
};

pub const DEFAULT_MODEL: &str = "handy-computer/parakeet-unified-en-0.6b-gguf";
pub const CATALOG_JSON: &str = include_str!("catalog.json");

#[derive(Debug, Deserialize)]
pub struct Catalog {
    pub models: Vec<Model>,
    pub silero: Model,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    pub id: String,
    pub revision: String,
    pub filename: String,
    pub size: u64,
    pub sha256: String,
    #[serde(flatten)]
    pub metadata: serde_json::Map<String, serde_json::Value>,
}

impl Catalog {
    pub fn embedded() -> Result<Self, serde_json::Error> {
        serde_json::from_str(CATALOG_JSON)
    }

    pub fn select(&self, id: &str) -> Option<&Model> {
        self.models
            .iter()
            .find(|m| m.id == id)
            .or_else(|| self.models.iter().find(|m| m.id == DEFAULT_MODEL))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error("invalid model file name or descriptor")]
    Descriptor,
    #[error("unexpected HTTP range or status {0}")]
    Response(StatusCode),
    #[error("model size or SHA-256 mismatch")]
    Integrity,
}

pub struct SpeechModelStore {
    root: PathBuf,
    client: Client,
    origin: String,
}

async fn length(path: &Path) -> io::Result<Option<u64>> {
    match fs::symlink_metadata(path).await {
        Ok(info) if info.is_file() => Ok(Some(info.len())),
        Ok(_) => Err(io::Error::other("not a regular model file")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

async fn matches_digest(path: &Path, model: &Model) -> io::Result<bool> {
    let mut file = fs::File::open(path).await?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 256 * 1024];
    loop {
        let n = file.read(&mut buffer).await?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(format!("{:x}", hash.finalize()) == model.sha256)
}

impl SpeechModelStore {
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, StoreError> {
        Ok(Self {
            root: root.into(),
            client: Client::builder().build()?,
            origin: "https://huggingface.co".into(),
        })
    }

    pub async fn ensure(&self, model: &Model) -> Result<PathBuf, StoreError> {
        let name = &model.filename;
        if !name.ends_with(".gguf")
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            || model.size == 0
            || model.sha256.len() != 64
        {
            return Err(StoreError::Descriptor);
        }
        fs::create_dir_all(&self.root).await?;
        let path = self.root.join(name);
        let part = self.root.join(format!("{name}.part"));
        let marker = self.root.join(format!("{name}.verified"));
        let lock = self.root.join(format!("{name}.lock"));
        let _guard = tokio::task::spawn_blocking(move || {
            let file = std::fs::File::options()
                .create(true)
                .truncate(false)
                .write(true)
                .open(lock)?;
            file.lock()?;
            io::Result::Ok(file)
        })
        .await
        .map_err(io::Error::other)??;

        let installed =
            length(&path).await? == Some(model.size) && matches_digest(&path, model).await?;
        if !installed {
            if length(&marker).await?.is_some() {
                fs::remove_file(&marker).await?;
            }
            let mut n = 0;
            if let Some(bytes) = length(&part).await? {
                if bytes > model.size
                    || (bytes == model.size && !matches_digest(&part, model).await?)
                {
                    fs::remove_file(&part).await?;
                } else {
                    n = bytes;
                }
            }
            if n < model.size {
                self.download(model, &part, n).await?;
                if length(&part).await? != Some(model.size) {
                    return Err(StoreError::Integrity);
                }
                if !matches_digest(&part, model).await? {
                    fs::remove_file(&part).await?;
                    return Err(StoreError::Integrity);
                }
            }
            fs::rename(&part, &path).await?;
        }
        let metadata = serde_json::json!({"sha256": model.sha256, "size": model.size, "revision": model.revision}).to_string();
        if length(&marker).await? != Some(metadata.len() as u64)
            || fs::read(&marker).await? != metadata.as_bytes()
        {
            if length(&marker).await?.is_some() {
                fs::remove_file(&marker).await?;
            }
            let mut file = fs::File::create_new(marker).await?;
            file.write_all(metadata.as_bytes()).await?;
            file.flush().await?;
        }
        Ok(path)
    }

    async fn download(
        &self,
        model: &Model,
        part: &Path,
        mut offset: u64,
    ) -> Result<(), StoreError> {
        let url = format!(
            "{}/{}/resolve/{}/{}",
            self.origin, model.id, model.revision, model.filename
        );
        let mut request = self
            .client
            .get(url)
            .header(header::ACCEPT_ENCODING, "identity");
        if offset != 0 {
            request = request.header(header::RANGE, format!("bytes={offset}-"));
        }
        let mut response = request.send().await?.error_for_status()?;
        match response.status() {
            StatusCode::OK => offset = 0,
            StatusCode::PARTIAL_CONTENT => {
                let range = format!("bytes {offset}-{}/{}", model.size - 1, model.size);
                if response
                    .headers()
                    .get(header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    != Some(&range)
                {
                    return Err(StoreError::Response(response.status()));
                }
            }
            status => return Err(StoreError::Response(status)),
        }
        if response
            .content_length()
            .is_some_and(|n| n != model.size - offset)
        {
            return Err(StoreError::Integrity);
        }
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(offset == 0)
            .append(offset != 0)
            .open(part)
            .await?;
        while let Some(bytes) = response.chunk().await? {
            if bytes.len() as u64 > model.size - offset {
                return Err(StoreError::Integrity);
            }
            file.write_all(&bytes).await?;
            offset += bytes.len() as u64;
        }
        file.flush().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn pinned_catalog_keeps_internal_vad_separate() -> Result<(), Box<dyn std::error::Error>> {
        let catalog = Catalog::embedded()?;
        assert_eq!(catalog.models.len(), 59);
        assert_eq!(
            catalog.select("unknown").map(|m| m.id.as_str()),
            Some(DEFAULT_MODEL)
        );
        assert_eq!(catalog.silero.filename, "silero-vad-v6.2-F32.gguf");
        for m in catalog.models.iter().chain([&catalog.silero]) {
            assert_eq!(m.sha256.len(), 64);
            assert_eq!(m.revision.len(), 40);
            assert!(m.size > 0);
        }
        Ok(())
    }

    #[tokio::test]
    async fn resumes_only_matching_ranges_and_rechecks_installed_bytes()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = Path::new(env!("OUT_DIR")).join(format!("store-{}", std::process::id()));
        fs::create_dir_all(&root).await?;
        let mut store = SpeechModelStore::new(&root)?;
        store.client = Client::builder().no_proxy().build()?;
        let server = TcpListener::bind("127.0.0.1:0").await?;
        store.origin = format!("http://{}", server.local_addr()?);
        let mut model = Catalog::embedded()?.silero;
        model.filename = "test.gguf".into();
        model.size = 6;
        model.sha256 = format!("{:x}", Sha256::digest(b"abcdef"));
        let part = root.join("test.gguf.part");
        let marker = root.join("test.gguf.verified");
        fs::write(&part, b"abc").await?;
        let task = tokio::spawn(async move {
            for (i, reply) in [
                "206 Partial Content\r\nContent-Range: bytes 2-4/6\r\nContent-Length: 3\r\n\r\ncde",
                "206 Partial Content\r\nContent-Range: bytes 3-5/6\r\nContent-Length: 3\r\n\r\ndef",
                "200 OK\r\nContent-Length: 6\r\n\r\nabcdef",
                "200 OK\r\nContent-Length: 6\r\n\r\nabcdeg",
            ]
            .iter()
            .enumerate()
            {
                let (mut socket, _) = server.accept().await?;
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(socket.read_u8().await?);
                }
                assert_eq!(
                    String::from_utf8_lossy(&request)
                        .to_ascii_lowercase()
                        .contains("range: bytes=3-"),
                    i != 3
                );
                socket
                    .write_all(format!("HTTP/1.1 {reply}").as_bytes())
                    .await?;
            }
            io::Result::Ok(())
        });
        assert!(matches!(
            store.ensure(&model).await,
            Err(StoreError::Response(_))
        ));
        assert_eq!(fs::read(&part).await?, b"abc");
        let path = store.ensure(&model).await?;
        assert_eq!(fs::read(&path).await?, b"abcdef");
        assert!(fs::read_to_string(&marker).await?.contains(&model.sha256));
        assert_eq!(store.ensure(&model).await?, path);
        fs::write(&path, b"corupt").await?;
        fs::write(&part, b"abc").await?;
        store.ensure(&model).await?;
        assert_eq!(fs::read(&path).await?, b"abcdef");
        fs::remove_file(path).await?;
        assert!(matches!(
            store.ensure(&model).await,
            Err(StoreError::Integrity)
        ));
        assert!(!part.exists() && !marker.exists());
        task.await??;
        fs::remove_file(root.join("test.gguf.lock")).await?;
        fs::remove_dir(root).await?;
        Ok(())
    }
}
