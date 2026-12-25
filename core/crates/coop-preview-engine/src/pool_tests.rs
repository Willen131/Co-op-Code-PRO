use super::*;
use coop_ffi_desktop_os::{RecorderCodec, RecorderFps};

struct Recorder(Vec<u8>);
impl MediaRecorderContract for Recorder {
    type Texture = [u8];
    fn start(_: RecorderConfig) -> std::result::Result<Self, DesktopOsError> {
        Ok(Self(Vec::new()))
    }
    fn submit_texture(&mut self, data: &[u8], _: u64) -> std::result::Result<(), DesktopOsError> {
        self.0.extend_from_slice(data);
        Ok(())
    }
    fn push_input(
        &mut self,
        _: OverlayInputEvent<'_>,
        _: u64,
    ) -> std::result::Result<(), DesktopOsError> {
        Ok(())
    }
    fn stop_and_drain(self) -> std::result::Result<Vec<u8>, DesktopOsError> {
        Ok(self.0)
    }
}

#[derive(Default)]
struct Host {
    created: u64,
    suspended: Vec<u64>,
    resumes: usize,
}

impl BrowserHost for Host {
    type Environment = u64;
    type Recorder = Recorder;
    fn environment(&mut self, _: &Profile) -> Result<u64> {
        self.created += 1;
        Ok(self.created)
    }
    fn create(&mut self, _: &u64, _: &str, _: &Value) -> Result<()> {
        Ok(())
    }
    fn close(&mut self, _: &str) -> Result<()> {
        Ok(())
    }
    fn ipc(&mut self, _: &str, _: Ipc, args: Value) -> Result<Value> {
        Ok(args)
    }
    fn automate(&mut self, _: &str, op: Tool, args: Value) -> Result<Value> {
        if op == Tool::PreviewSnapshot {
            return Ok(json!({"tree":"button [ref=f2e31]"}));
        }
        Ok(args)
    }
    fn recording_config(&self, _: &str, _: &Value) -> Result<RecorderConfig> {
        Ok(RecorderConfig {
            width: 800.try_into().map_err(|_| PoolError::Invalid)?,
            height: 600.try_into().map_err(|_| PoolError::Invalid)?,
            fps: RecorderFps::Fps30,
            codec: RecorderCodec::H264Mp4,
            hw_accel: false,
        })
    }
    fn save(&mut self, _: &str, data: Vec<u8>) -> Result<Value> {
        Ok(json!(data))
    }
    fn try_suspend(&mut self, _: &str, ticket: u64) -> Result<()> {
        self.suspended.push(ticket);
        Ok(())
    }
    fn resume(&mut self, _: &str) -> Result<()> {
        self.resumes += 1;
        Ok(())
    }
}

fn profile() -> Profile {
    Profile {
        environment: "env".into(),
        id: "default".into(),
        private: false,
        runtime: "webview2".into(),
    }
}

#[test]
fn shared_profiles_and_private_lifetimes() -> Result<()> {
    let mut tabs = TabEngine::new(Host::default());
    for (id, private) in [("a", false), ("b", false), ("c", true), ("d", true)] {
        tabs.tool(
            "agent",
            id,
            Profile {
                private,
                ..profile()
            },
            Tool::PreviewOpen,
            json!({}),
        )?;
    }
    assert_eq!(tabs.host.created, 3);
    tabs.tool("agent", "a", profile(), Tool::CoopPreviewClose, json!({}))?;
    assert_eq!(tabs.profiles.len(), 1);
    tabs.tool("agent", "b", profile(), Tool::CoopPreviewClose, json!({}))?;
    assert!(tabs.profiles.is_empty());
    Ok(())
}

#[test]
fn handoff_and_navigation_invalidate_published_refs() -> Result<()> {
    use Tool::*;
    let mut tabs = TabEngine::new(Host::default());
    tabs.tool("agent", "a", profile(), PreviewOpen, json!({}))?;
    for handoff in [true, false] {
        let result = tabs.tool("agent", "a", profile(), PreviewSnapshot, json!({}))?;
        let token = format!("coop-{}-f2e31", tabs.generation("a")?);
        assert_eq!(result["tree"], format!("button [ref={token}]"));
        let click = json!({"action":"click","locator":format!("aria-ref={token}")});
        assert_eq!(
            tabs.tool("agent", "a", profile(), PreviewAct, click.clone())?["locator"],
            "aria-ref=f2e31"
        );
        if handoff {
            tabs.human_control("a", "viewer", true)?;
            assert!(tabs.human_control("a", "other", false).is_err());
            assert!(matches!(
                tabs.tool("agent", "a", profile(), PreviewAct, click.clone()),
                Err(PoolError::Denied)
            ));
            tabs.human_control("a", "viewer", false)?;
        } else {
            tabs.tool(
                "agent",
                "a",
                profile(),
                PreviewNavigate,
                json!({"url":"about:blank"}),
            )?;
        }
        assert!(matches!(
            tabs.tool("agent", "a", profile(), PreviewAct, click),
            Err(PoolError::Stale)
        ));
    }
    Ok(())
}

#[test]
fn late_suspend_resumes_and_recording_pins_tab() -> Result<()> {
    use Tool::*;
    let mut tabs = TabEngine::new(Host::default());
    tabs.tool("agent", "a", profile(), PreviewOpen, json!({}))?;
    let due = tabs.next_suspend().ok_or(PoolError::Invalid)?;
    tabs.suspend_due(due - Duration::from_millis(1))?;
    assert!(tabs.host.suspended.is_empty());
    tabs.suspend_due(due)?;
    assert_eq!(tabs.host.suspended, [1]);
    tabs.tool("agent", "a", profile(), PreviewRecordingStart, json!({}))?;
    tabs.suspend_finished("a", 1, true, due)?;
    assert_eq!(tabs.host.resumes, 1);
    assert!(tabs.next_suspend().is_none());
    tabs.recorder("a")?.submit_texture(&[4, 8], 1)?;
    assert_eq!(
        tabs.tool("agent", "a", profile(), PreviewRecordingStop, json!({}))?,
        json!([4, 8])
    );
    let next = tabs.next_suspend().ok_or(PoolError::Invalid)?;
    tabs.suspend_due(next)?;
    tabs.suspend_finished("a", 2, true, next)?;
    assert!(tabs.next_suspend().is_none());
    tabs.tool(
        "agent",
        "a",
        profile(),
        PreviewAct,
        json!({"action":"press","key":"Enter"}),
    )?;
    assert_eq!(tabs.host.resumes, 2);
    Ok(())
}

#[test]
fn thread_listing_does_not_cross_environment_boundaries() -> Result<()> {
    let mut tabs = TabEngine::new(Host::default());
    tabs.tool("thread", "a", profile(), Tool::PreviewOpen, json!({}))?;
    let other = Profile {
        environment: "other".into(),
        ..profile()
    };
    let list = tabs.tool(
        "thread",
        "",
        other.clone(),
        Tool::CoopPreviewList,
        json!({}),
    )?;
    assert_eq!(list["tabs"], json!([]));
    assert!(matches!(
        tabs.ipc("thread", "a", other, Ipc::CloseTab, json!({})),
        Err(PoolError::Denied)
    ));
    Ok(())
}
