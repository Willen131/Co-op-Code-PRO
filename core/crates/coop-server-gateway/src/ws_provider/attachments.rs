use crate::attachments::AttachmentStore;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Only server-owned IDs authorize a path, for both initial and live input.
pub(super) fn resolve(home: &Path, files: &[Value]) -> Result<Vec<PathBuf>, &'static str> {
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let store = AttachmentStore::open(home).map_err(|_| "Attachment storage unavailable")?;
    files
        .iter()
        .map(|file| {
            let path = file["id"]
                .as_str()
                .and_then(|id| store.locate(id))
                .ok_or("Missing attachment")?;
            let size = file["sizeBytes"].as_u64().ok_or("Invalid attachment")?;
            if !matches!(file["type"].as_str(), Some("image" | "file"))
                || (file["type"] == "image"
                    && !matches!(
                        path.extension().and_then(|v| v.to_str()),
                        Some(
                            "png"
                                | "webp"
                                | "jpg"
                                | "jpeg"
                                | "gif"
                                | "avif"
                                | "bmp"
                                | "heic"
                                | "heif"
                                | "tiff"
                        )
                    ))
                || !path
                    .metadata()
                    .is_ok_and(|m| m.is_file() && m.len() == size)
            {
                return Err("Invalid attachment");
            }
            Ok(path)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Home(PathBuf);

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn attachment_resolution_uses_only_stored_ids_and_checks_the_entire_batch()
    -> Result<(), Box<dyn std::error::Error>> {
        let home =
            Home(std::env::temp_dir().join(format!("steering-{}", crate::auth::random_hex(12))));
        let dir = home.0.join("userdata/attachments");
        std::fs::create_dir_all(&dir)?;
        let dir = dir.canonicalize()?;
        let photo = "thread-a-12345678-1234-1234-1234-123456789012";
        let doc = "thread-a-12345678-1234-1234-1234-123456789013-txt";
        let png = dir.join(format!("{photo}.png"));
        let notes = dir.join(format!("{doc}.txt"));
        std::fs::write(&png, b"abc")?;
        std::fs::write(&notes, b"text")?;
        let image = json!({"id":photo, "type":"image", "sizeBytes":3, "path":notes});
        let file = json!({"id":doc, "type":"file", "sizeBytes":4});
        assert_eq!(
            resolve(&home.0, &[image.clone(), file.clone()])?,
            vec![png, notes.clone()]
        );
        for invalid in [
            json!({"id":photo,"type":"image","sizeBytes":4}),
            json!({"id":doc,"type":"image","sizeBytes":4}),
            json!({"id":doc,"type":"file"}),
            json!({"type":"file","path":notes,"sizeBytes":4}),
        ] {
            assert!(resolve(&home.0, &[image.clone(), invalid]).is_err());
        }
        std::fs::remove_file(notes)?;
        assert!(resolve(&home.0, &[image, file]).is_err());
        Ok(())
    }
}
