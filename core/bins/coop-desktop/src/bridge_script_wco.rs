use super::{INTERNAL_WEBAUTHN_CREATE_CMD, INTERNAL_WEBAUTHN_GET_CMD, TITLEBAR_HEIGHT_DIP};

pub(super) fn push_wco_drag_webauthn_js(js: &mut String) {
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
