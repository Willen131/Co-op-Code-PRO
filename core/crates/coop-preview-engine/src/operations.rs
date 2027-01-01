use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub enum Ipc {
    #[serde(rename = "desktop:preview-set-forwarded-shortcuts")]
    SetForwardedShortcuts,
    #[serde(rename = "desktop:preview-create-tab")]
    CreateTab,
    #[serde(rename = "desktop:preview-close-tab")]
    CloseTab,
    #[serde(rename = "desktop:preview-register-webview")]
    RegisterWebview,
    #[serde(rename = "desktop:preview-navigate")]
    Navigate,
    #[serde(rename = "desktop:preview-go-back")]
    GoBack,
    #[serde(rename = "desktop:preview-go-forward")]
    GoForward,
    #[serde(rename = "desktop:preview-stop-loading")]
    StopLoading,
    #[serde(rename = "desktop:preview-refresh")]
    Refresh,
    #[serde(rename = "desktop:preview-zoom-in")]
    ZoomIn,
    #[serde(rename = "desktop:preview-zoom-out")]
    ZoomOut,
    #[serde(rename = "desktop:preview-reset-zoom")]
    ResetZoom,
    #[serde(rename = "desktop:preview-set-zoom-factor")]
    SetZoomFactor,
    #[serde(rename = "desktop:preview-hard-reload")]
    HardReload,
    #[serde(rename = "desktop:preview-set-color-scheme")]
    SetColorScheme,
    #[serde(rename = "desktop:preview-set-audio-muted")]
    SetAudioMuted,
    #[serde(rename = "desktop:preview-find-in-page")]
    FindInPage,
    #[serde(rename = "desktop:preview-stop-find-in-page")]
    StopFindInPage,
    #[serde(rename = "desktop:preview-set-shown")]
    SetShown,
    #[serde(rename = "desktop:preview-set-capture-drawn")]
    SetCaptureDrawn,
    #[serde(rename = "desktop:preview-open-devtools")]
    OpenDevtools,
    #[serde(rename = "desktop:preview-clear-cookies")]
    ClearCookies,
    #[serde(rename = "desktop:preview-clear-cache")]
    ClearCache,
    #[serde(rename = "desktop:preview-get-config")]
    GetConfig,
    #[serde(rename = "desktop:preview-import-sources")]
    ImportSources,
    #[serde(rename = "desktop:preview-import-cookies")]
    ImportCookies,
    #[serde(rename = "desktop:preview-set-annotation-theme")]
    SetAnnotationTheme,
    #[serde(rename = "desktop:preview-set-annotation-send-enabled")]
    SetAnnotationSendEnabled,
    #[serde(rename = "desktop:preview-pick-element")]
    PickElement,
    #[serde(rename = "desktop:preview-cancel-pick-element")]
    CancelPickElement,
    #[serde(rename = "desktop:preview-capture-screenshot")]
    CaptureScreenshot,
    #[serde(rename = "desktop:preview-reveal-artifact")]
    RevealArtifact,
    #[serde(rename = "desktop:preview-copy-artifact")]
    CopyArtifact,
    #[serde(rename = "desktop:preview-pip-open")]
    PipOpen,
    #[serde(rename = "desktop:preview-pip-close")]
    PipClose,
    #[serde(rename = "desktop:preview-pip-frame")]
    PipFrame,
    #[serde(rename = "desktop:preview-recording-start")]
    RecordingStart,
    #[serde(rename = "desktop:preview-recording-stop")]
    RecordingStop,
    #[serde(rename = "desktop:preview-recording-save")]
    RecordingSave,
    #[serde(rename = "desktop:preview-state-change")]
    StateChange,
    #[serde(rename = "desktop:preview-pointer-event")]
    PointerEvent,
    #[serde(rename = "desktop:preview-open-link")]
    OpenLink,
    #[serde(rename = "desktop:preview-find-result")]
    FindResult,
    #[serde(rename = "desktop:preview-recording-input")]
    RecordingInput,
    #[serde(rename = "desktop:preview-annotation-voice-event")]
    AnnotationVoiceEvent,
    #[serde(rename = "desktop:preview-annotation-voice-state")]
    AnnotationVoiceState,
}

impl Ipc {
    pub fn is_push(self) -> bool {
        use Ipc::*;
        matches!(
            self,
            StateChange
                | PointerEvent
                | OpenLink
                | FindResult
                | PipFrame
                | RecordingInput
                | AnnotationVoiceEvent
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Tool {
    PreviewStatus,
    PreviewOpen,
    PreviewNavigate,
    PreviewResize,
    PreviewSetAppearance,
    PreviewAct,
    PreviewEvaluate,
    PreviewWaitFor,
    PreviewSnapshot,
    PreviewDialog,
    PreviewRecordingStart,
    PreviewRecordingStop,
    CoopPreviewList,
    CoopPreviewClose,
}

pub const PRESETS: [(&str, u32, u32); 17] = [
    ("iphone-se", 375, 667),
    ("iphone-xr", 414, 896),
    ("iphone-12-pro", 390, 844),
    ("iphone-14-pro-max", 430, 932),
    ("pixel-7", 412, 915),
    ("samsung-galaxy-s8-plus", 360, 740),
    ("samsung-galaxy-s20-ultra", 412, 915),
    ("ipad-mini", 768, 1024),
    ("ipad-air", 820, 1180),
    ("ipad-pro", 1024, 1366),
    ("surface-pro-7", 912, 1368),
    ("surface-duo", 540, 720),
    ("galaxy-z-fold-5", 344, 882),
    ("asus-zenbook-fold", 853, 1280),
    ("samsung-galaxy-a51-71", 412, 914),
    ("nest-hub", 1024, 600),
    ("nest-hub-max", 1280, 800),
];

pub fn viewport(v: &Value) -> Option<Value> {
    let dimensions = v.get("width").is_some() || v.get("height").is_some();
    let preset = v.get("preset");
    let orientation = v.get("orientation");
    match v["mode"].as_str()? {
        "fill" if !dimensions && preset.is_none() && orientation.is_none() => {
            Some(json!({"_tag":"fill"}))
        }
        "freeform" if preset.is_none() && orientation.is_none() => {
            let w = v["width"].as_u64()?;
            let h = v["height"].as_u64()?;
            ((240..=3840).contains(&w) && (240..=3840).contains(&h) && w * h <= 3840 * 2160)
                .then(|| json!({"_tag":"freeform","width":w,"height":h}))
        }
        "preset" if !dimensions => {
            let id = preset?.as_str()?;
            let &(_, mut w, mut h) = PRESETS.iter().find(|(name, _, _)| *name == id)?;
            if let Some(o) = orientation {
                let landscape = match o.as_str()? {
                    "landscape" => true,
                    "portrait" => false,
                    _ => return None,
                };
                if (w > h) != landscape {
                    std::mem::swap(&mut w, &mut h);
                }
            }
            Some(json!({"_tag":"preset","width":w,"height":h,"presetId":id}))
        }
        _ => None,
    }
}
