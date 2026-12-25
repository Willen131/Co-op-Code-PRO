//! @layer L4
//! @purpose Generates native browser slot tracking, CEF crash-recovery replay, and route-hash sync JS.
//! @invariants Replays active nativeSlots with zoomFactor on CEF restart or SystemWebView fallback; <= 120 LOC.
//! @public-surface push_engine_slots_js

pub fn push_engine_slots_js(js: &mut String) {
    js.push_str(
        r##"const nativeSlots=new Map();
sub('desktop:surface-focus',()=>window.dispatchEvent(new Event('coop-surface-focus')));
let activeBrowserEngine="system",nativeCuts=[],inHotSwap=false,replayChain=Promise.resolve();
function engineLayout(engine){
  activeBrowserEngine=engine;
  const update=()=>document.documentElement?.toggleAttribute("data-cef-active",engine==="cef-sidecar");
  if(document.documentElement)update();else document.addEventListener("DOMContentLoaded",update,{once:true});
}
function replayNativeSlots(){
  replayChain=replayChain.catch(()=>{}).then(async()=>{
    const open=Array.from(nativeSlots.values());
    for(const tab of open){
      if(nativeSlots.get(tab.options.tabId)!==tab)continue;
      try{
        const opts=typeof tab.zoomFactor==='number'&&tab.zoomFactor>0?{...tab.options,zoomFactor:tab.zoomFactor}:tab.options;
        await inv("desktop:preview-create-tab",opts);
        if(typeof tab.zoomFactor==='number'&&tab.zoomFactor>0&&Math.abs(tab.zoomFactor-1)>1e-6)
          await inv("desktop:preview-set-zoom-factor",{tabId:tab.options.tabId,zoomFactor:tab.zoomFactor});
        if(tab.url)await inv("desktop:preview-navigate",{tabId:tab.options.tabId,url:tab.url});
        if(tab.bounds)await inv("desktop:preview-set-shown",tab.bounds);
      }catch(err){console.warn("Replay native slot failed",tab.options.tabId,err);}
    }
    if(nativeCuts.length){
      try{await inv("desktop:preview-set-shown",{nativeSlot:true,occlusionRects:nativeCuts});}catch{}
    }
  });
  return replayChain;
}
async function switchBrowser(engine,force){
  inHotSwap=true;
  try{
    const result=await inv("desktop:preview-get-config",{action:"hotSwapEngine",engine,force:Boolean(force)});
    const next=result&&result.activeEngine==="cef-sidecar"?"cef-sidecar":"system";
    if(next===activeBrowserEngine)return result;
    engineLayout(next);
    await replayNativeSlots();
    return result;
  }finally{inHotSwap=false;}
}
sub("desktop:browser-engine-state-change",st=>{
  const next=st&&st.activeEngine==="cef-sidecar"?"cef-sidecar":"system";
  engineLayout(next);
  if(!inHotSwap&&(nativeSlots.size>0||nativeCuts.length>0))void replayNativeSlots();
});
sub("desktop:preview-state-change",s=>{
  const tab=nativeSlots.get(s.tabId);
  if(!tab)return;
  if(s.navStatus?.kind==="Success"&&/^https?:/.test(s.navStatus.url))tab.url=s.navStatus.url;
  if(typeof s.zoomFactor==='number'&&Number.isFinite(s.zoomFactor)&&s.zoomFactor>0){
    tab.zoomFactor=s.zoomFactor;tab.options={...tab.options,zoomFactor:s.zoomFactor};
  }
});
if(wv&&window===window.top){
  const reportHash=()=>{try{wv.postMessage({kind:'raw',cmd:'__coop_internal_window_route_hash',payload:{hash:window.location.hash||'#/'}});}catch{}};
  window.addEventListener('hashchange',reportHash);
  if(document.readyState==='loading')document.addEventListener('DOMContentLoaded',reportHash,{once:true});
  else reportHash();
}
"##,
    );
}
