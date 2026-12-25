//! @layer L4
//! @purpose Injects native-styled Win11 titlebar caption controls (- / [] / x) & WCO right-inset override
//! @invariants Zero unwrap/expect/todo; win32-only; auto-tracks light/dark theme; <= 250 LOC
//! @public-surface push_win_caption_controls_js

use crate::bridge_script::{
    INTERNAL_WINDOW_CLOSE_CMD, INTERNAL_WINDOW_DRAG_CMD, INTERNAL_WINDOW_GET_STATE_CMD,
    INTERNAL_WINDOW_MINIMIZE_CMD, INTERNAL_WINDOW_SET_ZOOM_CMD, INTERNAL_WINDOW_TOGGLE_MAX_CMD,
};

pub fn push_win_caption_controls_js(js: &mut String) {
    js.push_str(r##"const NO_DRAG_SEL='button,a,input,select,textarea,[role="button"],.no-drag,[contenteditable="true"],[role="tab"],[role="menuitem"],[role="combobox"],[role="switch"],[role="textbox"],label,summary,[data-slot="toggle"],[data-slot="tooltip-trigger"]';
function isDragEl(el){
  if(el&&el.nodeType===3)el=el.parentElement;
  if(!el||typeof el.closest!=='function'||el.closest(NO_DRAG_SEL))return false;
  for(let cur=el;cur&&cur.nodeType===1;cur=cur.parentElement){
    const r=getComputedStyle(cur).getPropertyValue('-webkit-app-region').trim();
    if(r==='no-drag'||cur.classList?.contains('[-webkit-app-region:no-drag]'))return false;
    if(r==='drag'||cur.matches('.drag-region'))return true;
  }
  return false;
}
if(!window.__coopDrag){
let start;
window.addEventListener('mouseup',()=>{start=null;},true);
window.addEventListener('blur',()=>{start=null;});
window.addEventListener('mousedown',ev=>{start=null;if(ev.button!==0||!isDragEl(ev.target))return;if(ev.detail===2){void callRaw(""##);
    js.push_str(INTERNAL_WINDOW_TOGGLE_MAX_CMD);
    js.push_str(r##"",{});}else start=ev;},true);
window.addEventListener('mousemove',ev=>{if(!start||!(ev.buttons&1))return;
if(Math.hypot(ev.screenX-start.screenX,ev.screenY-start.screenY)<4)return;
start=null;void callRaw(""##);
    js.push_str(INTERNAL_WINDOW_DRAG_CMD);
    js.push_str(r##"",{});},true);
}
if(wv&&B.platform==='win32'&&window===window.top){
  const LOG12=Math.log(1.2);
  const clampLevel=l=>Math.min(6,Math.max(-3.5,Math.round(l*2)/2));
  const levelFromZoom=z=>clampLevel(Math.log(Math.min(3,Math.max(0.5,Number(z)||1)))/LOG12);
  const zoomFromLevel=l=>l===0?1:Math.min(3,Math.max(0.5,Number(Math.pow(1.2,l).toFixed(6))));
  let zoomLevel=levelFromZoom(state.zoom),zoomSeq=0;
  async function applyZoom(nextLevel){
    const seq=++zoomSeq;
    const zoom=zoomFromLevel(nextLevel);
    try{
      const result=await callRaw(""##);
    js.push_str(INTERNAL_WINDOW_SET_ZOOM_CMD);
    js.push_str(r##"",{zoom});
      if(seq!==zoomSeq)return;
      if(result&&typeof result.zoom==='number'&&Number.isFinite(result.zoom)&&result.zoom>0){
        B.zoomFactor=state.zoom=result.zoom;
        zoomLevel=levelFromZoom(result.zoom);
        window.dispatchEvent(new Event('resize'));
      }
    }catch(e){if(seq===zoomSeq)zoomLevel=levelFromZoom(state.zoom);console.warn('Window zoom unavailable',e);}
  }
  window.addEventListener('coop-caption',ev=>{
    const z=ev?.detail?.zoom;
    if(typeof z==='number'&&Number.isFinite(z)&&z>0)zoomLevel=levelFromZoom(z);
  });
  void callRaw(""##);
    js.push_str(INTERNAL_WINDOW_GET_STATE_CMD);
    js.push_str(r##"",{}).then(st=>{
    if(!st||typeof st!=='object')return;
    if(typeof st.maximized==='boolean')window.__coopMaximized=st.maximized;
    if(typeof st.fullscreen==='boolean'){state.fullscreen=st.fullscreen;B.windowFullscreenState=st.fullscreen;}
    if(typeof st.zoom==='number'&&Number.isFinite(st.zoom)&&st.zoom>0){
      const changed=Math.abs(state.zoom-st.zoom)>1e-6;
      B.zoomFactor=state.zoom=st.zoom;
      zoomLevel=levelFromZoom(st.zoom);
      if(changed)window.dispatchEvent(new Event('resize'));
    }
    window.dispatchEvent(new Event('coop-caption'));
  }).catch(()=>{});
  window.addEventListener('keydown',ev=>{
    if(!ev.ctrlKey||ev.altKey||ev.metaKey||ev.defaultPrevented||!['+','=','-','0'].includes(ev.key))return;
    ev.preventDefault();
    zoomLevel=ev.key==='0'?0:clampLevel(zoomLevel+(ev.key==='-'?-0.5:0.5));
    void applyZoom(zoomLevel);
  });
  window.addEventListener('wheel',ev=>{
    if(!ev.ctrlKey||ev.altKey||ev.metaKey||ev.defaultPrevented||ev.deltaY===0)return;
    ev.preventDefault();
    zoomLevel=clampLevel(zoomLevel+(ev.deltaY<0?0.5:-0.5));
    void applyZoom(zoomLevel);
  },{passive:false});
}
"##);
    js.push_str(
        r##"if(B.platform==='win32'&&typeof document!=='undefined'){
const mountCaptionControls=()=>{
  if(document.getElementById('coop-win-caption-controls'))return;
  const st=document.createElement('style');
  st.id='coop-wco-caption-style';
  st.textContent=`
    html.wco,html.electron-windows{
      --native-titlebar-height:38px !important;
      --workspace-topbar-height:38px !important;
      --workspace-controls-top:0px !important;
      --workspace-controls-right:calc(138px + 0.5rem) !important;
      --workspace-native-controls-inset:calc(138px + 0.75rem) !important;
    }
    #coop-win-caption-controls{
      position:fixed;top:0;right:0;width:138px;height:38px;z-index:2147483647;
      display:flex;align-items:stretch;pointer-events:auto;-webkit-app-region:no-drag;
      user-select:none;
    }
    #coop-win-caption-controls.coop-cap-hidden{display:none;}
    #coop-win-caption-controls button{
      flex:0 0 46px;height:38px;border:0;margin:0;padding:0;background:transparent;
      color:var(--coop-cap-fg,#e5e5e5);display:flex;align-items:center;justify-content:center;
      cursor:default;outline:none;transition:background-color 90ms ease,color 90ms ease;
    }
    #coop-win-caption-controls button:hover{background:var(--coop-cap-hover,rgba(255,255,255,0.08));}
    #coop-win-caption-controls button:active{background:var(--coop-cap-active,rgba(255,255,255,0.14));}
    #coop-win-caption-controls button[data-act="close"]:hover{background:#e81123;color:#ffffff;}
    #coop-win-caption-controls button[data-act="close"]:active{background:#c50f1f;color:#ffffff;}
  `;
  (document.head||document.documentElement).appendChild(st);
  const bar=document.createElement('div');
  bar.id='coop-win-caption-controls';
  bar.className='no-drag';
  const mkBtn=(act,label,svg)=>{
    const b=document.createElement('button');
    b.type='button';b.dataset.act=act;b.title=label;b.setAttribute('aria-label',label);
    b.innerHTML=svg;return b;
  };
  const svgMin='<svg width="10" height="10" viewBox="0 0 10 10"><path d="M0 5h10" stroke="currentColor" stroke-width="1"/></svg>';
  const svgMax='<svg width="10" height="10" viewBox="0 0 10 10"><rect x="0.5" y="0.5" width="9" height="9" fill="none" stroke="currentColor" stroke-width="1"/></svg>';
  const svgRes='<svg width="10" height="10" viewBox="0 0 10 10"><path d="M2.5 2.5V0.5h7v7h-2M0.5 2.5h7v7h-7z" fill="none" stroke="currentColor" stroke-width="1"/></svg>';
  const svgClose='<svg width="10" height="10" viewBox="0 0 10 10"><path d="M1 1l8 8M9 1L1 9" stroke="currentColor" stroke-width="1.1"/></svg>';
  const bMin=mkBtn('min','Minimize',svgMin);
  const bMax=mkBtn('max','Maximize',svgMax);
  const syncCaption=()=>{
    bMax.innerHTML=window.__coopMaximized?svgRes:svgMax;
    bMax.title=window.__coopMaximized?'Restore':'Maximize';
    bMax.setAttribute('aria-label',bMax.title);
    bar.classList.toggle('coop-cap-hidden',Boolean(state.fullscreen));
  };
  window.addEventListener('coop-caption',syncCaption);
  syncCaption();
  const bClose=mkBtn('close','Close',svgClose);
  bMin.addEventListener('click',()=>{void callRaw(""##,
    );
    js.push_str(INTERNAL_WINDOW_MINIMIZE_CMD);
    js.push_str(r##"",{});});
  bMax.addEventListener('click',()=>{
    void Promise.resolve(callRaw(""##);
    js.push_str(INTERNAL_WINDOW_TOGGLE_MAX_CMD);
    js.push_str(r##"",{})).then(r=>{
      if(r&&typeof r.maximized==='boolean'){window.__coopMaximized=r.maximized;syncCaption();}
    }).catch(()=>{});
  });
  bClose.addEventListener('click',()=>{void callRaw(""##);
    js.push_str(INTERNAL_WINDOW_CLOSE_CMD);
    js.push_str(r##"",{});});
  bar.append(bMin,bMax,bClose);
  let surfaceScheme;
  const syncTheme=()=>{
    const root=document.documentElement;
    const isDark=root.classList.contains('dark')||root.dataset.theme==='dark'||(getComputedStyle(root).colorScheme||'').includes('dark');
    const next=isDark?'dark':'light';
    if(surfaceScheme!==next){
      surfaceScheme=next;
      void inv('desktop:set-theme',next).catch(()=>{});
    }
    bar.style.setProperty('--coop-cap-fg',isDark?'#e5e5e5':'#1f1f1f');
    bar.style.setProperty('--coop-cap-hover',isDark?'rgba(255,255,255,0.08)':'rgba(0,0,0,0.06)');
    bar.style.setProperty('--coop-cap-active',isDark?'rgba(255,255,255,0.14)':'rgba(0,0,0,0.11)');
    bar.classList.toggle('coop-cap-hidden',Boolean(state.fullscreen));
  };
  syncTheme();
  (document.body||document.documentElement).appendChild(bar);
  try{new MutationObserver(syncTheme).observe(document.documentElement,{attributes:true,attributeFilter:['class','data-theme','style']});}catch{}
};
if(document.readyState==='loading'){document.addEventListener('DOMContentLoaded',mountCaptionControls,{once:true});}
else{mountCaptionControls();}
}
"##);
}
