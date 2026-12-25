use super::*;

const ELEMENT: &str = r#"function(selector,action,values){
 let el=this;
 if(selector!==null){
   if(selector.startsWith("text=")){
     const text=selector.slice(5).replace(/^["']|["']$/g,"");
     el=Array.from(document.querySelectorAll("body,body *")).reverse().find(n=>n.innerText?.includes(text));
   }else el=document.querySelector(selector.replace(/^css=/,""));
 }
 if(!el?.getBoundingClientRect || getComputedStyle(el).visibility!=="visible")return null;
 if(action!=="wait")el.scrollIntoView({block:"center",inline:"center",behavior:"instant"});
 const r=el.getBoundingClientRect();
 if(!r.width||!r.height)return null;
 if(action==="type")el.focus();
 if(action==="select"){
   if(!el.options||!values||!values.every(v=>Array.from(el.options).some(o=>o.value===v||o.label===v)))return null;
   for(const o of el.options)o.selected=values.includes(o.value)||values.includes(o.label);
   for(const type of ["input","change"])el.dispatchEvent(new Event(type,{bubbles:true}));
   return {selected:Array.from(el.selectedOptions,o=>o.value)};
 }
 return {x:r.x+r.width/2,y:r.y+r.height/2};
}"#;

fn selector(a: &Value) -> Option<&str> {
    a["locator"].as_str().or_else(|| a["selector"].as_str())
}
fn coords(a: &Value) -> Result<(f64, f64), &'static str> {
    Ok((
        a["x"].as_f64().ok_or("Missing x")?,
        a["y"].as_f64().ok_or("Missing y")?,
    ))
}
fn key_code(key: &str) -> u32 {
    match key {
        "Enter" => 13,
        "Tab" => 9,
        "Backspace" => 8,
        "Delete" => 46,
        "Escape" => 27,
        "Home" => 36,
        "End" => 35,
        "ArrowLeft" => 37,
        "ArrowUp" => 38,
        "ArrowRight" => 39,
        "ArrowDown" => 40,
        "PageUp" => 33,
        "PageDown" => 34,
        "Space" => 32,
        _ if key.len() == 1 => u32::from(key.as_bytes()[0].to_ascii_uppercase()),
        _ => 0,
    }
}
impl Controller {
    fn node(&mut self, s: &str, action: &str, a: &Value) -> Outcome {
        let mut found = Value::Null;
        self.until(timeout(a),|page|{
            let backend=if let Some(id)=s.strip_prefix("aria-ref="){
                Some(id.trim_start_matches('e').parse::<u64>().map_err(|_|"Invalid reference")?)
            }else if let Some(query)=s.strip_prefix("role="){
                let (role,name)=query.split_once("[name=").map_or((query,None),|(r,n)|(r,Some(n.trim_end_matches(']').trim_matches(['"','\'']))));
                let tree=page.call("Accessibility.getFullAXTree",json!({}))?;
                let Some(node)=tree["nodes"].as_array().into_iter().flatten().find(|n|
                    n["role"]["value"]==role && name.is_none_or(|v|n["name"]["value"]==v))else{return Ok(false)};
                Some(node["backendDOMNodeId"].as_u64().ok_or("Missing node")?)
            }else{None};
            found=if let Some(id)=backend{
                let obj=page.call("DOM.resolveNode",json!({"backendNodeId":id}))?;
                let object=&obj["object"]["objectId"];
                let reply=page.call("Runtime.callFunctionOn",json!({"objectId":object,"functionDeclaration":ELEMENT,
                    "arguments":[{"value":null},{"value":action},{"value":a["values"]}],"returnByValue":true}));
                let _=page.call("Runtime.releaseObject",json!({"objectId":object}));
                snapshot::result(reply?)?
            }else{
                let expr=format!("({ELEMENT}).call(null,{},{},{})",json!(s),json!(action),a["values"]);
                page.evaluate(&expr,timeout(a))?
            };
            Ok(!found.is_null())
        })?;
        Ok(found)
    }
    pub(super) fn wait(&mut self, a: &Value) -> Outcome {
        if let Some(s) = selector(a) {
            self.node(s, "wait", a)?;
        }
        if a["text"].is_string() || a["urlIncludes"].is_string() {
            let expr = format!(
                "(document.body?.innerText||'').includes({}) && location.href.includes({})",
                json!(a["text"].as_str().unwrap_or_default()),
                json!(a["urlIncludes"].as_str().unwrap_or_default())
            );
            self.until(timeout(a), |page| {
                Ok(page.evaluate(&expr, timeout(a)).is_ok_and(|v| v == true))
            })?;
        }
        self.status()
    }
    pub(super) fn probe(&mut self, a: &Value) -> Outcome {
        let (x, y) = coords(a)?;
        let editable=self.evaluate(&format!("(()=>{{const e=document.elementFromPoint({x},{y});return !!e && (e.isContentEditable||e.matches('input:enabled:not([readonly]),textarea:enabled:not([readonly])'))}})()"),Duration::from_secs(2))?;
        self.send(json!({"type":"probe","x":x,"y":y,"editable":editable}));
        Ok(json!({}))
    }
    fn press(&mut self, key: &str, modifiers: u32) -> Outcome {
        let text = if key == "Enter" {
            "\r"
        } else if key == "Space" {
            " "
        } else if key.chars().count() == 1 && modifiers & 7 == 0 {
            key
        } else {
            ""
        };
        let mut event = json!({"type":"keyDown","key":key,"modifiers":modifiers,"windowsVirtualKeyCode":key_code(key),"text":text});
        if key.eq_ignore_ascii_case("a") && modifiers & 6 != 0 {
            event["commands"] = json!(["selectAll"]);
        }
        self.call("Input.dispatchKeyEvent", event)?;
        self.call("Input.dispatchKeyEvent",json!({"type":"keyUp","key":key,"modifiers":modifiers,"windowsVirtualKeyCode":key_code(key)}))
    }
    fn mouse(&mut self, kind: &str, at: (f64, f64), button: &str, count: u64) -> Outcome {
        let buttons = match (kind, button) {
            ("mouseReleased", _) => 0,
            (_, "left") => 1,
            (_, "right") => 2,
            (_, "middle") => 4,
            _ => 0,
        };
        let result=self.call("Input.dispatchMouseEvent",json!({"type":kind,"x":at.0,"y":at.1,"button":button,"buttons":buttons,"clickCount":count}))?;
        self.pointer = at;
        Ok(result)
    }
    pub(super) fn action(&mut self, a: &Value) -> Outcome {
        let action = a["action"].as_str().ok_or("Missing action")?;
        let node = selector(a).map(|s| self.node(s, action, a)).transpose()?;
        match action {
            "select" => node.ok_or("Missing selector"),
            "type" => {
                if a["clear"] == true {
                    self.press("a", 2)?;
                }
                let text = a["text"].as_str().ok_or("Missing text")?;
                if text.is_empty() && a["clear"] == true {
                    return self.press("Backspace", 0);
                }
                self.call("Input.insertText", json!({"text":text}))
            }
            "press" => {
                let mut modifiers = 0;
                for m in a["modifiers"].as_array().into_iter().flatten() {
                    modifiers |= match m.as_str() {
                        Some("Alt") => 1,
                        Some("Control" | "ControlOrMeta") => 2,
                        Some("Meta") => 4,
                        Some("Shift") => 8,
                        _ => return Err("Invalid modifier"),
                    };
                }
                self.press(a["key"].as_str().ok_or("Missing key")?, modifiers)
            }
            "click" | "hover" | "scroll" => {
                let at = if action == "scroll" && node.is_none() && a["x"].is_null() {
                    self.pointer
                } else {
                    coords(node.as_ref().unwrap_or(a))?
                };
                self.mouse("mouseMoved", at, "none", 0)?;
                if action == "scroll" {
                    return self.call("Input.dispatchMouseEvent",json!({"type":"mouseWheel","x":at.0,"y":at.1,
                        "deltaX":a["deltaX"].as_f64().unwrap_or_default(),"deltaY":a["deltaY"].as_f64().unwrap_or_default()}));
                }
                if action == "click" {
                    let button = a["button"].as_str().unwrap_or("left");
                    for count in 1..=a["clickCount"].as_u64().unwrap_or(1).clamp(1, 3) {
                        self.mouse("mousePressed", at, button, count)?;
                        self.mouse("mouseReleased", at, button, count)?;
                    }
                }
                Ok(json!({}))
            }
            "drag" => {
                let from = coords(&self.node(
                    a["source"].as_str().ok_or("Missing source")?,
                    "drag",
                    a,
                )?)?;
                let to = coords(&self.node(
                    a["target"].as_str().ok_or("Missing target")?,
                    "drag",
                    a,
                )?)?;
                self.mouse("mouseMoved", from, "none", 0)?;
                self.mouse("mousePressed", from, "left", 1)?;
                for step in 1..=8 {
                    let f = f64::from(step) / 8.;
                    self.mouse(
                        "mouseMoved",
                        (from.0 + (to.0 - from.0) * f, from.1 + (to.1 - from.1) * f),
                        "left",
                        0,
                    )?;
                }
                self.mouse("mouseReleased", to, "left", 1)
            }
            _ => Err("Unsupported browser action"),
        }
    }
}
