use super::*;

const CONTENT: &str = r#"(() => ({
 visibleText:(document.body?.innerText||"").slice(0,20000),
 interactiveElements:Array.from(document.querySelectorAll("a,button,input,textarea,select,[role],[tabindex]")).slice(0,100).map(el=>{
  const {x,y,width,height}=el.getBoundingClientRect(), path=[];
  for(let p=el;p&&p.parentElement;p=p.parentElement)
    path.unshift(":nth-child("+(Array.prototype.indexOf.call(p.parentElement.children,p)+1)+")");
  return {tag:el.localName,role:el.getAttribute("role"),name:(el.getAttribute("aria-label")||el.innerText||el.placeholder||"").slice(0,150),
    selector:"html>"+path.join(">"),x,y,width,height};
 })
}))()"#;

impl Controller {
    pub(super) fn evaluate(&mut self, expression: &str, limit: Duration) -> Outcome {
        let data = self.call(
            "Runtime.evaluate",
            json!({"expression":expression,"returnByValue":true,"awaitPromise":true,
            "userGesture":true,"timeout":limit.as_millis() as u64}),
        )?;
        result(data)
    }
    pub(super) fn ready(&mut self, dom: bool) -> bool {
        self.evaluate("document.readyState", Duration::from_secs(2))
            .is_ok_and(|v| v == "complete" || (dom && v == "interactive"))
    }
    pub(super) fn until(
        &mut self,
        limit: Duration,
        mut predicate: impl FnMut(&mut Self) -> Result<bool, &'static str>,
    ) -> Result<(), &'static str> {
        let end = Instant::now() + limit;
        loop {
            self.pump();
            if self.stop.is_cancelled() {
                return Err("Browser closed");
            }
            if !self.dialog.is_null() {
                return Err("Page blocked by a dialog");
            }
            if predicate(self)? {
                return Ok(());
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err("Page wait timed out");
            }
            std::thread::sleep(left.min(Duration::from_millis(40)));
        }
    }
    fn png(&mut self) -> Outcome {
        let mut image = self.call(
            "Page.captureScreenshot",
            json!({"format":"png","fromSurface":true,"captureBeyondViewport":false}),
        )?;
        if !image["data"].is_string() {
            return Err("No screenshot");
        }
        let mut shot = self.viewport.clone();
        shot["data"] = image["data"].take();
        shot["mimeType"] = json!("image/png");
        Ok(shot)
    }
    pub(super) fn html(&mut self, a: &Value) -> Outcome {
        self.appearance(a["appearance"].as_str().unwrap_or("dark"))?;
        let width = a["width"].as_u64().ok_or("Missing width")?;
        self.resize(width, 100, &Value::Null)?;
        let tree = self.call("Page.getFrameTree", json!({}))?;
        self.call(
            "Page.setDocumentContent",
            json!({"frameId":tree["frameTree"]["frame"]["id"],"html":a["html"]}),
        )?;
        self.until(Duration::from_secs(10), |page| Ok(page.ready(false)))?;
        let height = self
            .evaluate(
                "document.documentElement.scrollHeight",
                Duration::from_secs(2),
            )?
            .as_u64()
            .ok_or("Missing page height")?;
        let captured = height.clamp(1, 4096);
        self.resize(width, captured, &Value::Null)?;
        let shot = self.png()?;
        self.drain();
        Ok(
            json!({"width":width,"contentHeight":height,"capturedHeight":captured,"consoleMessages":self.logs,"screenshot":shot}),
        )
    }
    pub(super) fn snapshot(&mut self, a: &Value) -> Outcome {
        let mut data = self.status()?;
        let content = self.evaluate(CONTENT, Duration::from_secs(5))?;
        let nodes = self
            .call("Accessibility.getFullAXTree", json!({}))
            .unwrap_or_default();
        let mut tree = String::new();
        for node in nodes["nodes"].as_array().into_iter().flatten() {
            if node["ignored"] == true {
                continue;
            }
            let role = node["role"]["value"].as_str().unwrap_or("");
            let name = node["name"]["value"].as_str().unwrap_or("");
            if role == "InlineTextBox" || (role == "generic" && name.is_empty()) {
                continue;
            }
            tree.push_str("- ");
            tree.push_str(role);
            if !name.is_empty() {
                tree.push(' ');
                tree.push_str(&json!(name.chars().take(500).collect::<String>()).to_string());
            }
            if let Some(id) = node["backendDOMNodeId"].as_u64() {
                tree.push_str(&format!(" [ref=e{id}]"));
            }
            tree.push('\n');
            if tree.len() >= 20000 {
                break;
            }
        }
        data["accessibilityTree"] = if tree.is_empty() {
            content["visibleText"].clone()
        } else {
            json!(tree.chars().take(20000).collect::<String>())
        };
        data["visibleText"] = content["visibleText"].clone();
        data["interactiveElements"] = content["interactiveElements"].clone();
        data["screenshot"] = if a["includeImage"] == true || a["save"] == true {
            self.png()?
        } else {
            self.viewport.clone()
        };
        self.drain();
        data["consoleEntries"] = json!(self.logs);
        data["networkEntries"] = json!(self.network);
        data["actionTimeline"] = json!([]);
        Ok(data)
    }
}
pub(super) fn result(mut data: Value) -> Outcome {
    if data.get("exceptionDetails").is_some() {
        return Err("Page evaluation failed");
    }
    Ok(data["result"]["value"].take())
}
