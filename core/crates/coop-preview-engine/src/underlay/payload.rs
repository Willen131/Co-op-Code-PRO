use super::{
    BrowserSurfaceSlot, CompositionHost, CssRect, Portal, PreviewError, Surface, invalid_layout,
};
use serde::Deserialize;
use serde_json::Value;

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Occluder {
    data_slot: Option<String>,
    z_index: Option<i32>,
    #[serde(flatten)]
    rect: CssRect,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SlotPatch {
    tab_id: Option<String>,
    generation: Option<u64>,
    layout_revision: Option<u64>,
    frame_generation: Option<u64>,
    rect: Option<CssRect>,
    viewport: Option<CssRect>,
    clips: Option<Vec<CssRect>>,
    #[serde(alias = "scaleFactor")]
    dpr: Option<f64>,
    #[serde(alias = "cornerRadius")]
    radius: Option<f64>,
    shown: Option<bool>,
    modal: Option<bool>,
    occlusion_rects: Option<Vec<Occluder>>,
}

impl<H: CompositionHost> Surface<H> {
    /// Apply setBounds, setShown or setOcclusionRects and return the accepted frame version.
    pub fn apply_slot_payload(&mut self, payload: &Value) -> Result<(u64, u64), PreviewError> {
        let mut patch = SlotPatch::deserialize(payload).map_err(|_| invalid_layout())?;
        let (last_generation, last_revision) = self.last.unwrap_or((1, 0));
        let generation = patch.generation.unwrap_or(last_generation);
        let revision = patch
            .layout_revision
            .or(patch.frame_generation)
            .unwrap_or_else(|| last_revision.saturating_add(1));
        let previous = &self.payload;
        if patch.rect.is_none()
            && (payload.get("width").is_some() || payload.get("height").is_some())
        {
            patch.rect = Some(CssRect::deserialize(payload).map_err(|_| invalid_layout())?);
        }
        patch.rect = patch.rect.or(previous.rect);
        patch.viewport = patch.viewport.or(previous.viewport);
        patch.clips = patch.clips.or_else(|| previous.clips.clone());
        patch.dpr = patch.dpr.or(previous.dpr);
        patch.radius = patch.radius.or(previous.radius);
        patch.shown = patch.shown.or(previous.shown);
        patch.modal = patch.modal.or(previous.modal);
        patch.occlusion_rects = patch
            .occlusion_rects
            .or_else(|| previous.occlusion_rects.clone());

        let bounds = patch.rect.unwrap_or(CssRect {
            x: 0.,
            y: 38.,
            width: 1280.,
            height: 720.,
        });
        let portals: Vec<_> = patch
            .occlusion_rects
            .iter()
            .flatten()
            .map(|r| Portal {
                data_slot: r.data_slot.as_deref().unwrap_or("dialog-popup"),
                z_index: r.z_index.unwrap_or(50),
                rect: r.rect,
            })
            .collect();
        let tab_id = patch.tab_id.as_ref().unwrap_or(&self.tab_id).clone();
        self.update(&BrowserSurfaceSlot {
            tab_id: &tab_id,
            generation,
            revision,
            bounds,
            viewport: patch.viewport.unwrap_or(CssRect {
                x: 0.,
                y: 0.,
                width: (bounds.x + bounds.width).max(1280.),
                height: (bounds.y + bounds.height).max(800.),
            }),
            clips: patch.clips.as_deref().unwrap_or_default(),
            dpr: patch.dpr.unwrap_or(1.),
            radius: patch.radius.unwrap_or(0.),
            visible: patch.shown.unwrap_or(true),
            modal: patch.modal.unwrap_or(false),
            portals: &portals,
        })?;
        self.payload = patch;
        Ok((generation, revision))
    }
}
