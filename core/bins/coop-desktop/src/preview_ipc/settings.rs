use super::*;

type MenuHandler = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Default, Clone)]
pub(super) struct Settings {
    pub(super) shortcuts: Value,
    pub(super) theme: Value,
    menu: Option<MenuHandler>,
}

const THEME_FIELDS: [&str; 16] = [
    "radius",
    "background",
    "foreground",
    "popover",
    "popoverForeground",
    "primary",
    "primaryForeground",
    "muted",
    "mutedForeground",
    "accent",
    "accentForeground",
    "border",
    "input",
    "ring",
    "fontSans",
    "fontMono",
];

fn valid_shortcut(row: &Value) -> bool {
    let shortcut = &row["shortcut"];
    matches!(
        row["command"].as_str(),
        Some(
            "view.reopenClosed"
                | "workspace.focusNext"
                | "workspace.focusPrevious"
                | "sidebar.toggle"
                | "rightPanel.toggle"
                | "rightPanel.toggleMaximized"
                | "rightPanel.close"
                | "preview.focusUrl"
                | "preview.zoomIn"
                | "preview.zoomOut"
                | "preview.resetZoom"
                | "preview.find"
        )
    ) && shortcut["key"].as_str().is_some_and(|key| {
        !key.is_empty() && key.encode_utf16().count() <= 64 && !key.chars().any(char::is_control)
    }) && ["ctrlKey", "metaKey", "altKey", "shiftKey", "modKey"]
        .iter()
        .all(|key| shortcut[*key].is_boolean())
}

fn validate(channel: &str, p: &Value) -> Reply {
    match channel {
        PREVIEW_SET_FORWARDED_SHORTCUTS_CHANNEL
            if p.as_array()
                .is_some_and(|rows| rows.len() <= 256 && rows.iter().all(valid_shortcut)) =>
        {
            Ok(p.clone())
        }
        PREVIEW_SET_ANNOTATION_THEME_CHANNEL => {
            let theme = &p["theme"];
            if !matches!(theme["colorScheme"].as_str(), Some("light" | "dark")) {
                return Err(invalid(channel));
            }
            let mut out = json!({"colorScheme":theme["colorScheme"]});
            for key in THEME_FIELDS {
                let value = theme[key]
                    .as_str()
                    .filter(|s| s.len() <= 2048 && !s.contains('\0'))
                    .ok_or_else(|| invalid(channel))?;
                out[key] = json!(value);
            }
            Ok(out)
        }
        _ => Err(invalid(channel)),
    }
}

impl PreviewIpcHost {
    pub(crate) fn set_menu_handler(&self, handler: impl Fn(&str) + Send + Sync + 'static) {
        self.settings.lock().menu = Some(Arc::new(handler));
    }

    pub(super) fn configure(&self, channel: &str, p: &Value) -> Reply {
        let options = validate(channel, p)?;
        let _lifecycle = self.lifecycle.lock();
        self.settings.lock().update(channel, options.clone());
        let tabs = self.tabs.lock().values().cloned().collect::<Vec<_>>();
        let mut result = Ok(Value::Null);
        for tab in tabs {
            if let Err(e) = tab.request(channel, options.clone()) {
                result = Err(e);
            }
        }
        result
    }
}

impl Settings {
    pub(super) fn update(&mut self, channel: &str, options: Value) {
        if channel == PREVIEW_SET_FORWARDED_SHORTCUTS_CHANNEL {
            self.shortcuts = options;
        } else {
            self.theme = options;
        }
    }

    pub(super) fn forwarding(&self) -> bool {
        self.menu.is_some()
            && self
                .shortcuts
                .as_array()
                .is_some_and(|rows| !rows.is_empty())
    }

    pub(super) fn forward(&self, params: &Value) {
        if params["name"] == "coopPreviewShortcut"
            && let Some(command) = params["payload"].as_str()
            && let Some(handler) = &self.menu
            && self
                .shortcuts
                .as_array()
                .is_some_and(|rows| rows.iter().any(|r| r["command"] == command))
        {
            handler(command);
        }
    }

    pub(super) fn script(&self, zoom: f64, muted: bool) -> String {
        let args = json!({"zoom":zoom,"muted":muted,"theme":self.theme,
            "mac":cfg!(target_os="macos"),"bindings":if self.forwarding(){&self.shortcuts}else{&Value::Null}});
        format!("({DISPLAY})({args})")
    }
}

const DISPLAY: &str = r#"({zoom,muted,theme,mac,bindings})=>{
  globalThis.previewCleanup?.();
  const abort=new AbortController();
  const options={capture:true,signal:abort.signal};
  if(bindings) addEventListener("keydown",event=>{
    if(!event.isTrusted || event.isComposing) return;
    const key=event.key.toLowerCase();
    const match=bindings.find(({shortcut:s})=>
      s.key.toLowerCase()===key && s.altKey===event.altKey && s.shiftKey===event.shiftKey &&
      (s.ctrlKey || (s.modKey && !mac))===event.ctrlKey &&
      (s.metaKey || (s.modKey && mac))===event.metaKey);
    if(!match) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    if(!event.repeat) coopPreviewShortcut(match.command);
  },options);
  const silenced=new Set();
  const mute=()=>{
    for(const el of document.querySelectorAll("audio,video")) {
      if(!el.muted) { silenced.add(el); el.muted=true; }
    }
  };
  const observer=new MutationObserver(mute);
  if(muted){
    mute();
    observer.observe(document,{childList:true,subtree:true});
  }
  const applyZoom=()=>{if(window===top && document.documentElement) document.documentElement.style.zoom=String(zoom)};
  applyZoom();
  addEventListener("DOMContentLoaded",applyZoom,options);
  globalThis.coopAnnotationTheme=theme;
  let sheet;
  if(theme){
    sheet=new CSSStyleSheet();
    sheet.insertRule("[data-coop-preview-annotation]{}");
    const style=sheet.cssRules[0].style;
    for(const [name,value] of Object.entries(theme)){
      if(name==="colorScheme") style.colorScheme=value;
      else style.setProperty("--"+name.replace(/[A-Z]/g,c=>"-"+c.toLowerCase()),value);
    }
    document.adoptedStyleSheets.push(sheet);
  }
  globalThis.previewCleanup=()=>{
    abort.abort();
    observer.disconnect();
    for(const el of silenced) el.muted=false;
    if(sheet) document.adoptedStyleSheets=document.adoptedStyleSheets.filter(s=>s!==sheet);
  };
}"#;
