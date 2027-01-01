use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::path::{Path, PathBuf};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncWriteExt},
};

pub(super) fn id(thread: &str, ext: &str) -> Result<String, McpError> {
    if !(1..=80).contains(&thread.len())
        || thread == "pending"
        || thread
            .split('-')
            .any(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
    {
        return Err(invalid("Invalid thread for attachment"));
    }
    let hex = crate::auth::random_hex(16);
    Ok(format!(
        "{thread}-{}-{}-4{}-8{}-{}-{ext}",
        &hex[..8],
        &hex[8..12],
        &hex[13..16],
        &hex[17..20],
        &hex[20..]
    ))
}

async fn write(home: &Path, folder: &str, name: &str, bytes: &[u8]) -> Result<PathBuf, McpError> {
    let root = home.join("userdata").join(folder);
    let error = |_: std::io::Error| invalid("Could not save browser artifact");
    fs::create_dir_all(&root).await.map_err(error)?;
    if !fs::symlink_metadata(&root).await.map_err(error)?.is_dir() {
        return Err(denied());
    }
    let path = root.join(name);
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)
        .await
        .map_err(error)?;
    file.write_all(bytes).await.map_err(error)?;
    file.flush().await.map_err(error)?;
    Ok(path)
}

pub(super) async fn save(home: &Path, data: &mut Value) -> Result<(), McpError> {
    let encoded = data["screenshot"]["data"]
        .as_str()
        .ok_or_else(|| invalid("No screenshot"))?;
    let png = STANDARD
        .decode(encoded)
        .map_err(|_| invalid("Invalid screenshot"))?;
    let name = format!(
        "browser-screenshot-preview-{}-{}.png",
        crate::auth::unix_now_secs(),
        crate::auth::random_hex(4)
    );
    data["screenshotPath"] = json!(write(home, "browser-artifacts", &name, &png).await?);
    Ok(())
}

struct TemporaryTab(Arc<Tab>);

impl Drop for TemporaryTab {
    fn drop(&mut self) {
        self.0.close();
    }
}

const RENDER_LIMIT: usize = 16 * 1024 * 1024;
const BOOTSTRAP: &str = r#"<style>
:root{color-scheme:light dark;--coop-background:Canvas;--coop-foreground:CanvasText;
--coop-muted:GrayText;--coop-accent:LinkText;--coop-border:ButtonBorder}
</style><script>
addEventListener("DOMContentLoaded",()=>{
  if(parent===window || !document.body)return;
  let previous=-1;
  const resize=()=>{
    const height=Math.ceil(document.body.getBoundingClientRect().height);
    if(Number.isFinite(height) && height>=0 && height!==previous){
      previous=height;
      parent.postMessage({type:"coop-html-render-resize",height},"*");
    }
  };
  new ResizeObserver(resize).observe(document.body);
  resize();
},{once:true});
</script>"#;

fn inject(html: &mut String) {
    let trimmed = html.trim_start();
    let at = if trimmed.get(..9).is_some_and(|s| s.eq_ignore_ascii_case("<!doctype")) {
        trimmed.find('>').map_or(0, |i| html.len() - trimmed.len() + i + 1)
    } else {
        0
    };
    html.insert_str(at, BOOTSTRAP);
}

pub(super) async fn html(
    home: &Path,
    thread: &str,
    owner: &str,
    name: &str,
    args: &Value,
    allow_path: bool,
) -> ResultValue {
    let limit = if name == "html_render" { RENDER_LIMIT } else { 512000 };
    let mut html = match (args["html"].as_str(), args["path"].as_str()) {
        (Some(html), None) => html.to_string(),
        (None, Some(raw)) => {
            if !allow_path {
                return Err(denied());
            }
            let path = Path::new(raw);
            let error = |_: std::io::Error| invalid("HTML file unavailable");
            if !path.is_absolute()
                || path
                    .extension()
                    .is_none_or(|ext| !ext.eq_ignore_ascii_case("html"))
                || !fs::metadata(path).await.map_err(error)?.is_file()
            {
                return Err(invalid("Pass an absolute HTML file path"));
            }
            let mut html = String::new();
            fs::File::open(path)
                .await
                .map_err(error)?
                .take(limit as u64 + 1)
                .read_to_string(&mut html)
                .await
                .map_err(error)?;
            html
        }
        _ => return Err(invalid("Pass exactly one of html or path")),
    };
    if html.is_empty() || html.len() > limit {
        return Err(invalid("HTML is empty or exceeds the byte limit."));
    }
    if name == "html_preview" {
        let tab = Tab::open(thread, owner, home.join("extensions")).await.map_err(invalid)?;
        let tab = TemporaryTab(tab);
        let result = tab.0.request("html", json!({
            "html":html,"width":args["width"].as_u64().unwrap_or(728),
            "appearance":args["appearance"]
        })).await.map_err(invalid);
        tab.0.close_and_wait().await;
        return result;
    }
    inject(&mut html);
    let id = id(thread, "html")?;
    write(home, "attachments", &format!("{id}.html"), html.as_bytes()).await?;
    Ok(
        json!({"htmlRender":{"attachmentId":id,"title":args["title"],"height":args["height"]},
        "message":"Shown to the reader above your reply."}),
    )
}

pub(super) async fn finish(home: &Path, tab: &Tab) -> ResultValue {
    let id = id(&tab.thread, "webm")?;
    let result = tab.request("finish", json!({})).await.map_err(invalid)?;
    let err = || invalid("Invalid browser recording");
    let data = STANDARD
        .decode(result["data"].as_str().ok_or_else(err)?)
        .map_err(|_| err())?;
    if !data.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) || data.len() > 50 * 1024 * 1024 {
        return Err(err());
    }
    let path = write(home, "attachments", &format!("{id}.webm"), &data).await?;
    Ok(
        json!({"id":id,"tabId":tab.id,"path":path,"sizeBytes":data.len(),"mimeType":"video/webm","createdAt":result["createdAt"]}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn published_html_is_readable_by_signed_asset_store()
    -> Result<(), Box<dyn std::error::Error>> {
        let home = std::env::temp_dir().join(crate::auth::random_hex(16));
        let store = crate::attachments::AttachmentStore::open(&home)?;
        let args = json!({"html":"<b>page</b>","height":300,"title":"Title"});
        let result = html(&home, "test-thread", "session", "html_render", &args, false).await?;
        let id = result["htmlRender"]["attachmentId"]
            .as_str()
            .ok_or("missing id")?;
        let saved = fs::read_to_string(store.locate(id).ok_or("missing file")?).await?;
        assert!(saved.ends_with("<b>page</b>"));
        assert!(saved.contains("coop-html-render-resize"));
        assert!(saved.contains("--coop-background"));
        assert!(
            html(&home, "../thread", "session", "html_render", &args, true)
                .await
                .is_err()
        );
        assert!(
            html(
                &home,
                "test",
                "session",
                "html_render",
                &json!({"path":"x.html"}),
                false
            )
            .await
            .is_err()
        );
        fs::remove_dir_all(home).await?;
        Ok(())
    }
}
