//! @layer L4
//! @purpose Generates self-contained window.__COOP_BOOT__ and window.desktopBridge init JS
//! @invariants Pre-hydrates sync getters, WCO 38px overlay, .drag-region, and webauthn bridge
//! @public-surface DESKTOP_BRIDGE_GLOBAL, COOP_BOOT_GLOBAL, BootSnapshot, generate_bridge_script

use coop_contracts::generated::ipc_channels::*;
use coop_ffi_desktop_os::TITLEBAR_HEIGHT_DIP;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const DESKTOP_BRIDGE_GLOBAL: &str = "desktopBridge";
pub const COOP_BOOT_GLOBAL: &str = "__COOP_BOOT__";
pub const INTERNAL_WEBAUTHN_CREATE_CMD: &str = "__coop_internal_webauthn_create";
pub const INTERNAL_WEBAUTHN_GET_CMD: &str = "__coop_internal_webauthn_get";
pub const INTERNAL_WINDOW_DRAG_CMD: &str = "__coop_internal_window_drag";
pub const INTERNAL_WINDOW_TOGGLE_MAX_CMD: &str = "__coop_internal_window_toggle_maximize";
pub const INTERNAL_WINDOW_MINIMIZE_CMD: &str = "__coop_internal_window_minimize";
pub const INTERNAL_WINDOW_CLOSE_CMD: &str = "__coop_internal_window_close";
pub const INTERNAL_WINDOW_SET_ZOOM_CMD: &str = "__coop_internal_window_set_zoom";
pub const INTERNAL_WINDOW_GET_STATE_CMD: &str = "__coop_internal_window_get_state";
pub const INTERNAL_WINDOW_ROUTE_HASH_CMD: &str = "__coop_internal_window_route_hash";
pub const INTERNAL_WINDOW_SET_FULLSCREEN_CMD: &str = "__coop_internal_window_set_fullscreen";
pub const PREFLIGHT_STATUS_CHANGE_CHANNEL: &str = "desktop:preflight-status-change";
pub const BROWSER_ENGINE_STATE_CHANGE_CHANNEL: &str = "desktop:browser-engine-state-change";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BootSnapshot {
    pub platform: String,
    pub origin: String,
    pub titlebar_height: u32,
    pub caption_buttons_width: u32,
    pub zoom_factor: f64,
    pub app_branding: Option<Value>,
    pub system_locale: Option<String>,
    pub preferred_system_languages: Vec<String>,
    pub primary_paste_enabled: bool,
    pub window_fullscreen_state: bool,
    pub local_environment_bootstraps: Vec<Value>,
    pub local_environment_enabled: bool,
    pub client_settings: Option<Value>,
    pub quit_shortcut: Option<String>,
    pub last_hash_route: Option<String>,
    pub preflight_issues: Vec<Value>,
    pub webauthn_available: bool,
}

impl Default for BootSnapshot {
    fn default() -> Self {
        Self {
            platform: default_platform().to_owned(),
            origin: "coop-code://app".to_owned(),
            titlebar_height: TITLEBAR_HEIGHT_DIP,
            caption_buttons_width: 138,
            zoom_factor: 1.0,
            app_branding: None,
            system_locale: None,
            preferred_system_languages: Vec::new(),
            primary_paste_enabled: true,
            window_fullscreen_state: false,
            local_environment_bootstraps: Vec::new(),
            local_environment_enabled: true,
            client_settings: None,
            quit_shortcut: None,
            last_hash_route: None,
            preflight_issues: Vec::new(),
            webauthn_available: cfg!(windows) || cfg!(target_os = "linux"),
        }
    }
}

fn default_platform() -> &'static str {
    if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    }
}

pub fn encode_boot_json(snapshot: &BootSnapshot) -> Result<String, serde_json::Error> {
    let raw = serde_json::to_string(snapshot)?;
    Ok(raw
        .replace("</", "<\\/")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029"))
}

pub fn generate_bridge_script(snapshot: &BootSnapshot) -> Result<String, serde_json::Error> {
    let boot_json = encode_boot_json(snapshot)?;
    let cancelled = serde_json::to_string(SSH_PASSWORD_PROMPT_CANCELLED_RESULT)?;
    let mut js = String::with_capacity(14_000);
    js.push_str("(function(){\n'use strict';\nconst B=");
    js.push_str(&boot_json);
    js.push_str(";\nwindow.");
    js.push_str(COOP_BOOT_GLOBAL);
    js.push_str("=B;\nconst CANCEL=");
    js.push_str(&cancelled);
    js.push_str(";\n");
    push_ipc_and_state_js(&mut js);
    push_bridge_methods_js(&mut js);
    push_preview_methods_js(&mut js);
    push_wco_drag_webauthn_js(&mut js);
    js.push_str("})();\n");
    Ok(js)
}

fn push_ipc_and_state_js(js: &mut String) {
    js.push_str(
        r##"const state={bootstraps:Array.isArray(B.localEnvironmentBootstraps)?B.localEnvironmentBootstraps.slice():[],fullscreen:Boolean(B.windowFullscreenState),clientSettings:B.clientSettings??null,quitShortcut:B.quitShortcut??null,zoom:Number(B.zoomFactor)||1,primaryPaste:B.primaryPasteEnabled!==false,localEnvEnabled:B.localEnvironmentEnabled!==false};
const listeners=new Map();
const pending=new Map();
let nextReqId=1;
function emitLocal(ch,...args){const set=listeners.get(ch);if(set){for(const fn of Array.from(set)){try{fn(...args);}catch{}}}}
const wv=window.chrome&&window.chrome.webview;
if(wv&&typeof wv.addEventListener==='function'){
  wv.addEventListener('message',ev=>{
    let msg=ev&&ev.data;
    if(typeof msg==='string'){try{msg=JSON.parse(msg);}catch{return;}}
    if(!msg||typeof msg!=='object')return;
    if(msg.kind==='caption'){
      if(typeof msg.maximized==='boolean')window.__coopMaximized=msg.maximized;
      if(typeof msg.zoom==='number'&&Number.isFinite(msg.zoom)&&msg.zoom>0){
        const changed=Math.abs(state.zoom-msg.zoom)>1e-6;
        B.zoomFactor=state.zoom=msg.zoom;
        if(changed)window.dispatchEvent(new Event('resize'));
      }
      window.dispatchEvent(new CustomEvent('coop-caption',{detail:msg}));
    }else if(msg.kind==='reply'){
      const entry=pending.get(msg.id);
      if(!entry)return;
      pending.delete(msg.id);
      if(msg.ok){entry.resolve(msg.result);}else{entry.reject(new Error(typeof msg.error==='string'?msg.error:'desktop IPC failed'));}
    }else if(msg.kind==='event'&&typeof msg.channel==='string'){
      if(Array.isArray(msg.args)){emitLocal(msg.channel,...msg.args);}
      else if(msg.payload!==undefined){emitLocal(msg.channel,msg.payload);}
      else{emitLocal(msg.channel);}
    }
  });
}
"##,
    );
    crate::bridge_script_engine::push_engine_slots_js(js);
    js.push_str(
        r##"function inv(ch,payload){
  if(ch==="desktop:preview-set-shown"&&payload?.occlusionRects)nativeCuts=payload.occlusionRects;
  if(payload?.tabId && ch.startsWith("desktop:preview-")){
    if(ch==="desktop:preview-create-tab" && payload.nativeSlot&&!nativeSlots.has(payload.tabId))
      nativeSlots.set(payload.tabId,{options:{...payload},zoomFactor:typeof payload.zoomFactor==='number'&&payload.zoomFactor>0?payload.zoomFactor:undefined});
    const tab=nativeSlots.get(payload.tabId);
    if(tab&&ch==='desktop:preview-set-color-scheme')tab.options={...tab.options,colorScheme:payload.colorScheme};
    if(tab&&ch==='desktop:preview-set-zoom-factor'&&typeof payload.zoomFactor==='number'&&payload.zoomFactor>0){
      tab.zoomFactor=payload.zoomFactor;tab.options={...tab.options,zoomFactor:payload.zoomFactor};
    }
    if(tab&&ch==="desktop:preview-set-shown"&&payload.rect)tab.bounds=payload;
    if(tab&&ch==="desktop:preview-navigate")tab.url=payload.url;
    if(nativeSlots.has(payload.tabId))payload={...payload,nativeSlot:true};
    if(ch==="desktop:preview-close-tab")nativeSlots.delete(payload.tabId);
  }
  if(wv&&typeof wv.postMessage==='function'){
    const id=nextReqId++;
    return new Promise((resolve,reject)=>{
      pending.set(id,{resolve,reject});
      try{wv.postMessage({kind:'invoke',id,channel:ch,payload:payload===undefined?null:payload});}
      catch(err){pending.delete(id);reject(err);}
    });
  }
  const ci=window.__COOP_IPC__;
  if(ci&&typeof ci.invoke==='function')return ci.invoke(ch,payload);
  return Promise.reject(new Error('desktop IPC unavailable: '+ch));
}
function send(ch,...args){
  if(wv&&typeof wv.postMessage==='function'){
    try{wv.postMessage({kind:'send',channel:ch,args});}catch{}
    return;
  }
  const ci=window.__COOP_IPC__;
  if(ci&&typeof ci.send==='function')ci.send(ch,...args);
}
function sub(ch,fn){
  let set=listeners.get(ch);
  if(!set){set=new Set();listeners.set(ch,set);}
  set.add(fn);
  return()=>{set.delete(fn);};
}
function callRaw(cmd,payload){
  if(wv&&typeof wv.postMessage==='function'){
    const id=nextReqId++;
    return new Promise((resolve,reject)=>{
      pending.set(id,{resolve,reject});
      try{wv.postMessage({kind:'raw',id,cmd,payload:payload===undefined?null:payload});}
      catch(err){pending.delete(id);reject(err);}
    });
  }
  const ci=window.__COOP_IPC__;
  if(ci&&typeof ci.invokeRaw==='function')return ci.invokeRaw(cmd,payload);
  return Promise.reject(new Error('desktop host command unavailable: '+cmd));
}
window.__COOP_EMIT__=emitLocal;
function unwrapSsh(res){if(res&&typeof res==='object'&&res.type===CANCEL){throw new Error(typeof res.message==='string'?res.message:'SSH authentication cancelled.');}return res;}
function bytesToB64(data){if(typeof data==='string')return data;const u=data instanceof Uint8Array?data:new Uint8Array(data);let s='';for(let i=0;i<u.length;i++)s+=String.fromCharCode(u[i]);return btoa(s);}
function resolveColor(color,appearance){if(/^#[0-9a-f]{6}$/i.test(color))return color.toLowerCase();if(typeof CSS==='undefined'||!CSS.supports||!CSS.supports('color',color))return null;const c=document.createElement('canvas');c.width=1;c.height=1;const ctx=c.getContext('2d');if(!ctx)return null;ctx.fillStyle=appearance==='dark'?'#000000':'#ffffff';ctx.fillRect(0,0,1,1);ctx.fillStyle=color;ctx.fillRect(0,0,1,1);const d=ctx.getImageData(0,0,1,1).data;return'#'+[d[0],d[1],d[2]].map(v=>v.toString(16).padStart(2,'0')).join('');}
sub(""##,
    );
    js.push_str(WINDOW_FULLSCREEN_STATE_CHANNEL);
    js.push_str("\",v=>{if(typeof v==='boolean'){state.fullscreen=v;B.windowFullscreenState=v;window.dispatchEvent(new Event('coop-caption'));}});\nsub(\"");
    js.push_str(LOCAL_ENVIRONMENT_BOOTSTRAPS_CHANGED_CHANNEL);
    js.push_str("\",()=>{inv(\"");
    js.push_str(READ_LOCAL_ENVIRONMENT_BOOTSTRAPS_CHANNEL);
    js.push_str("\").then(rows=>{if(Array.isArray(rows)){state.bootstraps=rows.slice();B.localEnvironmentBootstraps=state.bootstraps;}}).catch(()=>{});});\n");
    js.push_str("if(B.platform==='darwin'){const syncInset=()=>{document.documentElement.style.setProperty('--desktop-window-controls-inset',`${90/state.zoom}px`);};window.addEventListener('DOMContentLoaded',syncInset,{once:true});window.addEventListener('resize',syncInset);}\n");
    js.push_str("const syncFs=()=>{const el=document.fullscreenElement;void inv(\"");
    js.push_str(SYNC_HTML_FULLSCREEN_CHANNEL);
    js.push_str("\",el!==null&&el.tagName!=='WEBVIEW');};syncFs();document.addEventListener('fullscreenchange',syncFs);\n");
    js.push_str("if(!state.primaryPaste){window.addEventListener('mouseup',ev=>{if(ev.button===1)ev.preventDefault();},true);}\n");
}

fn push_bridge_methods_js(js: &mut String) {
    let entries: &[(&str, &str)] = &[
        ("getAppBranding", "()=>(B.appBranding&&typeof B.appBranding==='object'?B.appBranding:null)"),
        ("getPathForFile", "f=>(f&&typeof f.path==='string'?f.path:'')"),
        ("getClientPlatform", "()=>B.platform"),
        ("getPrimaryPasteEnabled", "()=>state.primaryPaste"),
        ("getSystemLocale", "()=>(typeof B.systemLocale==='string'?B.systemLocale:null)"),
        ("getPreferredSystemLanguages", "()=>(Array.isArray(B.preferredSystemLanguages)?B.preferredSystemLanguages.filter(t=>typeof t==='string'):[])"),
        ("getLocalEnvironmentBootstraps", "()=>state.bootstraps.slice()"),
        ("getLocalEnvironmentEnabled", "()=>state.localEnvEnabled"),
        ("getWindowFullscreenState", "()=>state.fullscreen===true"),
        ("getWindowZoomFactor", "()=>state.zoom"),
    ];
    js.push_str("const bridge={\n");
    for (k, v) in entries {
        js.push_str(k);
        js.push(':');
        js.push_str(v);
        js.push_str(",\n");
    }
    let invokes: &[(&str, &str, &str)] = &[
        ("restartAudioService", "()", RESTART_AUDIO_SERVICE_CHANNEL),
        ("setNotificationBadge", "b", SET_NOTIFICATION_BADGE_CHANNEL),
        ("revealWindow", "()", REVEAL_WINDOW_CHANNEL),
        ("readLocalEnvironmentBootstraps", "()", READ_LOCAL_ENVIRONMENT_BOOTSTRAPS_CHANNEL),
        ("getLocalEnvironmentBearerToken", "()", GET_LOCAL_ENVIRONMENT_BEARER_TOKEN_CHANNEL),
        ("getHostEnvironmentId", "()", GET_HOST_ENVIRONMENT_ID_CHANNEL),
        ("manageSkills", "r", MANAGE_LOCAL_SKILLS_CHANNEL),
        ("getClientSettings", "()", GET_CLIENT_SETTINGS_CHANNEL),
        ("setClientSettings", "s", SET_CLIENT_SETTINGS_CHANNEL),
        ("requestSnapShotPermissions", "a", REQUEST_SNAP_SHOT_PERMISSIONS_CHANNEL),
        ("getSnapShotState", "()", GET_SNAP_SHOT_STATE_CHANNEL),
        ("setupSnapShot", "a", SETUP_SNAP_SHOT_CHANNEL),
        ("previewSnapShotConfig", "r", PREVIEW_SNAP_SHOT_CONFIG_CHANNEL),
        ("applySnapShotConfig", "i", APPLY_SNAP_SHOT_CONFIG_CHANNEL),
        ("checkSnapShotShortcut", "s", CHECK_SNAP_SHOT_SHORTCUT_CHANNEL),
        ("setSnapShotShortcutSuppressed", "s", SET_SNAP_SHOT_SHORTCUT_SUPPRESSED_CHANNEL),
        ("listPendingSnapShots", "()", LIST_PENDING_SNAP_SHOTS_CHANNEL),
        ("readSnapShot", "i", READ_SNAP_SHOT_CHANNEL),
        ("setSnapShotAnimationDestination", "d", SET_SNAP_SHOT_ANIMATION_DESTINATION_CHANNEL),
        ("dismissSnapShotAnimation", "i", DISMISS_SNAP_SHOT_ANIMATION_CHANNEL),
        ("acknowledgeSnapShot", "i", ACKNOWLEDGE_SNAP_SHOT_CHANNEL),
        ("getConnectionCatalog", "()", GET_CONNECTION_CATALOG_CHANNEL),
        ("setConnectionCatalog", "c", SET_CONNECTION_CATALOG_CHANNEL),
        ("disconnectSshEnvironment", "t", DISCONNECT_SSH_ENVIRONMENT_CHANNEL),
        ("manageMobileAccess", "i", MANAGE_MOBILE_ACCESS_CHANNEL),
        ("getWslState", "()", GET_WSL_STATE_CHANNEL),
        ("setWslBackendEnabled", "e", SET_WSL_BACKEND_ENABLED_CHANNEL),
        ("setWslDistro", "d", SET_WSL_DISTRO_CHANNEL),
        ("setWslOnly", "e", SET_WSL_ONLY_CHANNEL),
        ("pickFolder", "o", PICK_FOLDER_CHANNEL),
        ("pickProjectFavicon", "p", PICK_PROJECT_FAVICON_CHANNEL),
        ("pickThemeFiles", "()", PICK_THEME_FILES_CHANNEL),
        ("setTheme", "t", SET_THEME_CHANNEL),
        ("receiveProviderAuthCallback", "u", RECEIVE_PROVIDER_AUTH_CALLBACK_CHANNEL),
        ("cancelProviderAuthCallback", "u", CANCEL_PROVIDER_AUTH_CALLBACK_CHANNEL),
        ("startFileDrag", "i", START_FILE_DRAG_CHANNEL),
        ("openExternal", "u", OPEN_EXTERNAL_CHANNEL),
        ("readMedia", "u", READ_MEDIA_CHANNEL),
        ("checkSystemPermission", "p", CHECK_SYSTEM_PERMISSION_CHANNEL),
        ("openSystemSettings", "p", OPEN_SYSTEM_SETTINGS_CHANNEL),
        ("probeRemoteEditors", "()", PROBE_REMOTE_EDITORS_CHANNEL),
        ("pasteAsText", "()", PASTE_AS_TEXT_CHANNEL),
        ("clearChatSiteData", "()", CLEAR_CHAT_SITE_DATA_CHANNEL),
        ("testChatBrowserProxy", "i", TEST_CHAT_BROWSER_PROXY_CHANNEL),
        ("detectChatBrowserProxy", "()", DETECT_CHAT_BROWSER_PROXY_CHANNEL),
    ];
    for (name, arg, ch) in invokes {
        js.push_str(name);
        js.push(':');
        js.push_str(arg);
        js.push_str("=>inv(\"");
        js.push_str(ch);
        if *arg == "()" {
            js.push_str("\"),\n");
        } else {
            js.push_str("\",");
            js.push_str(arg);
            js.push_str("),\n");
        }
    }
}

fn push_preview_methods_js(js: &mut String) {
    // Parameterized host invoke/send/event methods + nested namespaces
    js.push_str("ensureSshEnvironment:async(t,o)=>unwrapSsh(await inv(\"");
    js.push_str(ENSURE_SSH_ENVIRONMENT_CHANNEL);
    js.push_str("\",o===undefined?{target:t}:{target:t,options:o})),\n");
    js.push_str("fetchSshEnvironmentDescriptor:u=>inv(\"");
    js.push_str(FETCH_SSH_ENVIRONMENT_DESCRIPTOR_CHANNEL);
    js.push_str("\",{httpBaseUrl:u}),\nbootstrapSshBearerSession:(u,c)=>inv(\"");
    js.push_str(BOOTSTRAP_SSH_BEARER_SESSION_CHANNEL);
    js.push_str("\",{httpBaseUrl:u,credential:c}),\nfetchSshSessionState:(u,b)=>inv(\"");
    js.push_str(FETCH_SSH_SESSION_STATE_CHANNEL);
    js.push_str("\",{httpBaseUrl:u,bearerToken:b}),\nresolveSshPasswordPrompt:(r,p)=>inv(\"");
    js.push_str(RESOLVE_SSH_PASSWORD_PROMPT_CHANNEL);
    js.push_str("\",{requestId:r,password:p}),\ntoLocalBackendPath:(b,p)=>inv(\"");
    js.push_str(TO_LOCAL_BACKEND_PATH_CHANNEL);
    js.push_str("\",{backendId:b,path:p}),\nshowContextMenu:(i,p,s)=>inv(\"");
    js.push_str(CONTEXT_MENU_CHANNEL);
    js.push_str("\",Object.assign({items:i},p===undefined?{}:{position:p},s===undefined?{}:{source:s})),\n");
    js.push_str("setChatWorkspace:(a,g,f)=>send(\"");
    js.push_str(SET_CHAT_WORKSPACE_CHANNEL);
    js.push_str("\",a,g,f),\nzoomChatTab:(g,d)=>send(\"");
    js.push_str(CHAT_ZOOM_CHANNEL);
    js.push_str("\",g,d),\n");
    let events: &[(&str, &str)] = &[
        ("onTrackpadScrollBegin", TRACKPAD_SCROLL_BEGIN_CHANNEL),
        ("onTrackpadScrollEnd", TRACKPAD_SCROLL_END_CHANNEL),
        (
            "onLocalEnvironmentBootstrapsChanged",
            LOCAL_ENVIRONMENT_BOOTSTRAPS_CHANGED_CHANNEL,
        ),
        ("onSshPasswordPrompt", SSH_PASSWORD_PROMPT_CHANNEL),
        (
            "onSshPasswordPromptSettled",
            SSH_PASSWORD_PROMPT_SETTLED_CHANNEL,
        ),
        ("onChatPopupChanged", CHAT_POPUP_CHANGED_CHANNEL),
        ("onChatZoomChanged", CHAT_ZOOM_CHANGED_CHANNEL),
        ("onMenuAction", MENU_ACTION_CHANNEL),
        ("onSnapShotEvent", SNAP_SHOT_EVENT_CHANNEL),
        ("onQuitShortcut", QUIT_SHORTCUT_CHANNEL),
        (
            "onWindowFullscreenStateChange",
            WINDOW_FULLSCREEN_STATE_CHANNEL,
        ),
    ];
    for (name, ch) in events {
        js.push_str(name);
        js.push_str(":fn=>sub(\"");
        js.push_str(ch);
        js.push_str("\",fn),\n");
    }
    js.push_str("cliCommand:{getState:()=>inv(\"");
    js.push_str(CLI_COMMAND_GET_STATE_CHANNEL);
    js.push_str("\"),install:()=>inv(\"");
    js.push_str(CLI_COMMAND_INSTALL_CHANNEL);
    js.push_str("\"),uninstall:()=>inv(\"");
    js.push_str(CLI_COMMAND_UNINSTALL_CHANNEL);
    js.push_str("\"),addToPath:()=>inv(\"");
    js.push_str(CLI_COMMAND_ADD_TO_PATH_CHANNEL);
    js.push_str("\")},\nwebLinks:{setReady:r=>inv(\"");
    js.push_str(WEB_LINK_READY_CHANNEL);
    js.push_str("\",r),onOpen:fn=>sub(\"");
    js.push_str(WEB_LINK_OPEN_CHANNEL);
    js.push_str("\",fn)},\nappActivation:{setReady:r=>inv(\"");
    js.push_str(DESKTOP_APP_ACTIVATION_READY_CHANNEL);
    js.push_str("\",r),complete:r=>inv(\"");
    js.push_str(DESKTOP_APP_ACTIVATION_COMPLETE_CHANNEL);
    js.push_str("\",r),onRequest:fn=>sub(\"");
    js.push_str(DESKTOP_APP_ACTIVATION_REQUEST_CHANNEL);
    js.push_str("\",fn)},\npreview:{\n");
    push_preview_entries(js);
    js.push_str("},\nretryPreflight:()=>inv(\"desktop:preview-get-config\",{action:\"retryPreflight\"}),\nonPreflightStatusChange:fn=>sub(\"desktop:preflight-status-change\",fn),\nbrowserEngine:{getState:()=>inv(\"desktop:preview-get-config\",{query:\"browserEngine\"}),onStateChange:fn=>sub(\"desktop:browser-engine-state-change\",fn),downloadSidecar:()=>inv(\"desktop:preview-get-config\",{action:\"downloadSidecar\"}),cancelDownload:()=>inv(\"desktop:preview-get-config\",{action:\"cancelDownload\"}),pickOfflineBundle:()=>inv(\"desktop:preview-get-config\",{action:\"pickOfflineBundle\"}),importOfflineBundle:sel=>inv(\"desktop:preview-get-config\",Object.assign({action:\"importOfflineBundle\"},sel&&typeof sel==='object'?sel:{})),hotSwapEngine:switchBrowser,uninstallSidecar:()=>inv(\"desktop:preview-get-config\",{action:\"uninstallSidecar\"})}\n};\nif(B.platform==='win32'){bridge.setWindowControlsAppearance=(a,c)=>{const bg=typeof c==='string'?resolveColor(c,a):null;return inv(\"");
    js.push_str(SET_WINDOW_CONTROLS_APPEARANCE_CHANNEL);
    js.push_str("\",bg?{backgroundColor:bg}:a);};}\n");
    js.push_str("window.");
    js.push_str(DESKTOP_BRIDGE_GLOBAL);
    js.push_str("=bridge;\nwindow.desktopFrontendRecovery={restoreBundledFrontend:()=>inv(\"");
    js.push_str(RESTORE_BUNDLED_FRONTEND_CHANNEL);
    js.push_str("\")};\nwindow.previewPictureInPicture={onFrame:fn=>sub(\"");
    js.push_str(PREVIEW_PICTURE_IN_PICTURE_FRAME_CHANNEL);
    js.push_str("\",fn)};\n");
}

fn push_preview_entries(js: &mut String) {
    let tab_ops: &[(&str, &str)] = &[
        ("closeTab", PREVIEW_CLOSE_TAB_CHANNEL),
        ("goBack", PREVIEW_GO_BACK_CHANNEL),
        ("goForward", PREVIEW_GO_FORWARD_CHANNEL),
        ("refresh", PREVIEW_REFRESH_CHANNEL),
        ("stopLoading", PREVIEW_STOP_LOADING_CHANNEL),
        ("zoomIn", PREVIEW_ZOOM_IN_CHANNEL),
        ("zoomOut", PREVIEW_ZOOM_OUT_CHANNEL),
        ("resetZoom", PREVIEW_RESET_ZOOM_CHANNEL),
        ("hardReload", PREVIEW_HARD_RELOAD_CHANNEL),
        ("stopFindInPage", PREVIEW_STOP_FIND_IN_PAGE_CHANNEL),
        ("openDevTools", PREVIEW_OPEN_DEVTOOLS_CHANNEL),
        ("cancelPickElement", PREVIEW_CANCEL_PICK_ELEMENT_CHANNEL),
        ("captureScreenshot", PREVIEW_CAPTURE_SCREENSHOT_CHANNEL),
    ];
    for (name, ch) in tab_ops {
        js.push_str(name);
        js.push_str(":tabId=>inv(\"");
        js.push_str(ch);
        js.push_str("\",{tabId}),\n");
    }
    let extra: &[(&str, &str)] = &[
        (
            "setForwardedShortcuts",
            r#"s=>inv("desktop:preview-set-forwarded-shortcuts",s)"#,
        ),
        (
            "createTab",
            r#"(tabId,d)=>inv("desktop:preview-create-tab",{tabId,nativeSlot:d?.nativeSlot,profileId:d?.profileId,zoomFactor:d?.zoomFactor,serverTab:d?.serverTab,colorScheme:d?.colorScheme})"#,
        ),
        (
            "registerWebview",
            r#"(tabId,webContentsId)=>inv("desktop:preview-register-webview",{tabId,webContentsId})"#,
        ),
        (
            "navigate",
            r#"(tabId,url)=>inv("desktop:preview-navigate",{tabId,url})"#,
        ),
        (
            "setZoomFactor",
            r#"(tabId,zoomFactor)=>inv("desktop:preview-set-zoom-factor",{tabId,zoomFactor})"#,
        ),
        (
            "setColorScheme",
            r#"(tabId,colorScheme)=>inv("desktop:preview-set-color-scheme",{tabId,colorScheme})"#,
        ),
        (
            "setAudioMuted",
            r#"(tabId,audioMuted)=>inv("desktop:preview-set-audio-muted",{tabId,audioMuted})"#,
        ),
        (
            "findInPage",
            r#"(tabId,text,o)=>inv("desktop:preview-find-in-page",{tabId,text,forward:o.forward,newSession:o.newSession})"#,
        ),
        (
            "setShown",
            r#"(tabId,shown)=>inv("desktop:preview-set-shown",{tabId,shown})"#,
        ),
        (
            "setCaptureDrawn",
            r#"(tabId,drawn)=>inv("desktop:preview-set-capture-drawn",{tabId,drawn})"#,
        ),
        (
            "listBrowserImportSources",
            r#"()=>inv("desktop:preview-import-sources")"#,
        ),
        (
            "importBrowserCookies",
            r#"i=>inv("desktop:preview-import-cookies",i)"#,
        ),
        (
            "clearCookies",
            r#"(environmentId,profileId)=>inv("desktop:preview-clear-cookies",{environmentId,profileId})"#,
        ),
        (
            "clearCache",
            r#"(environmentId,profileId)=>inv("desktop:preview-clear-cache",{environmentId,profileId})"#,
        ),
        (
            "getPreviewConfig",
            r#"(environmentId,profileId,tunnelLoopback)=>inv("desktop:preview-get-config",{environmentId,profileId,tunnelLoopback})"#,
        ),
        (
            "forwardPort",
            r#"(environmentId,remotePort)=>inv("desktop:port-forward-start",{environmentId,remotePort})"#,
        ),
        (
            "stopPortForward",
            r#"(environmentId,remotePort)=>inv("desktop:port-forward-stop",{environmentId,remotePort})"#,
        ),
        ("listPortForwards", r#"()=>inv("desktop:port-forward-list")"#),
        (
            "sharesLoopback",
            r#"environmentId=>inv("desktop:port-forward-shares-loopback",{environmentId})"#,
        ),
        (
            "onPortForwards",
            r#"fn=>sub("desktop:port-forward-change",fn)"#,
        ),
        (
            "setAnnotationTheme",
            r#"theme=>inv("desktop:preview-set-annotation-theme",{theme})"#,
        ),
        (
            "setAnnotationSendEnabled",
            r#"(tabId,enabled)=>inv("desktop:preview-set-annotation-send-enabled",{tabId,enabled})"#,
        ),
        (
            "annotationVoice",
            r#"{onEvent:fn=>sub("desktop:preview-annotation-voice-event",fn),update:s=>inv("desktop:preview-annotation-voice-state",s)}"#,
        ),
        (
            "pickElement",
            r#"(tabId,voice)=>inv("desktop:preview-pick-element",{tabId,voice})"#,
        ),
        (
            "revealArtifact",
            r#"path=>inv("desktop:preview-reveal-artifact",{path})"#,
        ),
        (
            "copyArtifactToClipboard",
            r#"path=>inv("desktop:preview-copy-artifact",{path})"#,
        ),
        (
            "pictureInPicture",
            r#"{open:tabId=>inv("desktop:preview-pip-open",{tabId}),close:tabId=>inv("desktop:preview-pip-close",{tabId})}"#,
        ),
        (
            "recording",
            r#"{onInput:fn=>sub("desktop:preview-recording-input",fn),startScreencast:tabId=>inv("desktop:preview-recording-start",{tabId}),stopScreencast:tabId=>inv("desktop:preview-recording-stop",{tabId}),save:(tabId,mimeType,data)=>inv("desktop:preview-recording-save",{tabId,mimeType,data:bytesToB64(data)})}"#,
        ),
        (
            "onStateChange",
            r#"fn=>sub("desktop:preview-state-change",s=>fn(s.tabId,{...s,updatedAt:s.updatedAt??new Date().toISOString()}))"#,
        ),
        (
            "onPointerEvent",
            r#"fn=>sub("desktop:preview-pointer-event",fn)"#,
        ),
        ("onOpenLink", r#"fn=>sub("desktop:preview-open-link",fn)"#),
        (
            "onFindResult",
            r#"fn=>sub("desktop:preview-find-result",fn)"#,
        ),
        (
            "nativeSurface",
            r#"{saveChatLayout:layout=>inv("desktop:preview-get-config",{action:"saveChatLayout",layout}),setBounds:(tabId,rect,visible,cornerRadius,zIndex,dpr)=>inv("desktop:preview-set-shown",{tabId,shown:visible,rect,cornerRadius,zIndex,dpr}),setOcclusionRects:rects=>inv("desktop:preview-set-shown",{occlusionRects:rects,nativeSlot:true})}"#,
        ),
    ];
    for (k, v) in extra {
        js.push_str(k);
        js.push(':');
        js.push_str(v);
        js.push_str(",\n");
    }
}

fn push_wco_drag_webauthn_js(js: &mut String) {
    // 1. navigator.windowControlsOverlay polyfill (height = TITLEBAR_HEIGHT_DIP = 38)
    js.push_str("const TITLEBAR_H=Number(B.titlebarHeight)||");
    js.push_str(&TITLEBAR_HEIGHT_DIP.to_string());
    js.push_str(
        r##";const CAPTION_W=Number(B.captionButtonsWidth)||138;
const wcoListeners=new Set();
function titlebarRect(){const w=Math.max(0,(window.innerWidth||0)-CAPTION_W);return{x:0,y:0,width:w,height:TITLEBAR_H,top:0,left:0,right:w,bottom:TITLEBAR_H,toJSON(){return{x:0,y:0,width:w,height:TITLEBAR_H,top:0,left:0,right:w,bottom:TITLEBAR_H};}};}
const wco={visible:true,ongeometrychange:null,getTitlebarAreaRect:titlebarRect,addEventListener(type,fn){if(type==='geometrychange'&&typeof fn==='function')wcoListeners.add(fn);},removeEventListener(type,fn){if(type==='geometrychange')wcoListeners.delete(fn);},dispatchEvent(ev){if(ev&&ev.type==='geometrychange'){if(typeof wco.ongeometrychange==='function')wco.ongeometrychange(ev);for(const fn of Array.from(wcoListeners)){try{fn(ev);}catch{}}}return true;}};
try{Object.defineProperty(navigator,'windowControlsOverlay',{configurable:true,get:()=>wco});}catch{try{Object.defineProperty(Object.getPrototypeOf(navigator),'windowControlsOverlay',{configurable:true,get:()=>wco});}catch{}}
window.addEventListener('resize',()=>{const ev={type:'geometrychange',titlebarAreaRect:titlebarRect(),visible:true};wco.dispatchEvent(ev);});
"##,
    );
    crate::bridge_script_caption::push_win_caption_controls_js(js);
    js.push_str(
        r##"const CUSTOM_ORIGINS=new Set(['coop-code://app','coop-code-dev://app','http://coop-code.localhost','coop-code://localhost']);
if(typeof B.origin==='string'&&B.origin)CUSTOM_ORIGINS.add(B.origin);
function b64urlToBuf(s){const pad='='.repeat((4-s.length%4)%4);const raw=atob(s.replace(/-/g,'+').replace(/_/g,'/')+pad);const out=new Uint8Array(raw.length);for(let i=0;i<raw.length;i++)out[i]=raw.charCodeAt(i);return out.buffer;}
function bufToB64url(b){const u=b instanceof Uint8Array?b:new Uint8Array(b);let s='';for(let i=0;i<u.length;i++)s+=String.fromCharCode(u[i]);return btoa(s).replace(/\+/g,'-').replace(/\//g,'_').replace(/=+$/,'');}
if((B.platform==='win32'||B.platform==='linux')&&B.webauthnAvailable&&typeof navigator!=='undefined'&&navigator.credentials){
const origCreate=navigator.credentials.create.bind(navigator.credentials);
const origGet=navigator.credentials.get.bind(navigator.credentials);
const isCustom=()=>CUSTOM_ORIGINS.has(window.location?window.location.origin:'');
navigator.credentials.create=async function(opts){if(!opts||!opts.publicKey||!isCustom())return origCreate(opts);const pk=opts.publicKey;const res=await callRaw(""##,
    );
    js.push_str(INTERNAL_WEBAUTHN_CREATE_CMD);
    js.push_str(
        r##"",{rpId:pk.rp&&pk.rp.id,rpName:pk.rp&&pk.rp.name,userId:pk.user&&bufToB64url(pk.user.id),userName:pk.user&&pk.user.name,userDisplayName:pk.user&&pk.user.displayName,challenge:bufToB64url(pk.challenge),timeoutMs:pk.timeout||60000});return{id:res.id,rawId:b64urlToBuf(res.id),type:'public-key',response:{clientDataJSON:b64urlToBuf(res.clientDataJSON),attestationObject:b64urlToBuf(res.attestationObject)}};};
navigator.credentials.get=async function(opts){if(!opts||!opts.publicKey||!isCustom())return origGet(opts);const pk=opts.publicKey;const res=await callRaw(""##,
    );
    js.push_str(INTERNAL_WEBAUTHN_GET_CMD);
    js.push_str(
        r##"",{rpId:pk.rpId,challenge:bufToB64url(pk.challenge),allowCredentials:(pk.allowCredentials||[]).map(c=>bufToB64url(c.id)),timeoutMs:pk.timeout||60000});return{id:res.id,rawId:b64urlToBuf(res.id),type:'public-key',response:{clientDataJSON:b64urlToBuf(res.clientDataJSON),authenticatorData:b64urlToBuf(res.authenticatorData),signature:b64urlToBuf(res.signature),userHandle:res.userHandle?b64urlToBuf(res.userHandle):null}};};
}
"##,
    );
}
