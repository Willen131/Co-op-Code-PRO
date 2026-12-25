use super::{cdp_transport::*, preflight::*, tab_pool::*, underlay::*};
use std::time::Duration;

#[test]
fn arbitrary_splits_and_coalesced_json() -> Result<(), FrameError> {
    let first = r#"{"method":"页面","value":"\u0000"}"#;
    let second = r#"{"id":2}"#;
    let wire = [
        CdpPipeFramer::encode(first)?,
        CdpPipeFramer::encode(second)?,
    ]
    .concat();
    for chunk_size in 1..=wire.len() {
        let mut framer = CdpPipeFramer::default();
        let mut frames = Vec::new();
        for chunk in wire.chunks(chunk_size) {
            framer.push(chunk, |json| frames.push(json.to_owned()))?;
        }
        framer.finish()?;
        assert_eq!(frames, [first, second]);
    }
    Ok(())
}

#[test]
fn rejects_corruption_and_incomplete_frames() -> Result<(), FrameError> {
    assert!(CdpPipeFramer::encode("\"a\0b\"").is_err());
    for bad in [b"\xff\0".as_slice(), b"\0", b"{\0", b"{}{}\0"] {
        let mut pipe = CdpPipeFramer::default();
        let mut frames = 0;
        let wire = [b"{}\0".as_slice(), bad].concat();
        assert!(pipe.push(&wire, |_| frames += 1).is_err());
        assert_eq!(frames, 1);
        assert!(matches!(
            pipe.push(b"{}\0", |_| {}),
            Err(FrameError::Failed)
        ));
    }
    let mut pipe = CdpPipeFramer::default();
    pipe.push(b"{}", |_| {})?;
    assert!(matches!(pipe.finish(), Err(FrameError::Truncated)));
    Ok(())
}

#[test]
fn cap_is_per_payload_and_applies_before_delimiter() -> Result<(), FrameError> {
    let mut input = " ".repeat(MAX_FRAME_BYTES - 2);
    input.push_str("{}");
    let mut pipe = CdpPipeFramer::default();
    let mut sizes = Vec::new();
    pipe.push(input.as_bytes(), |_| {})?;
    pipe.push(b"\0{}\0", |json| sizes.push(json.len()))?;
    assert_eq!(sizes, [MAX_FRAME_BYTES, 2]);
    pipe.push(input.as_bytes(), |_| {})?;
    assert!(matches!(pipe.push(b" ", |_| {}), Err(FrameError::Oversize)));
    drop(pipe);
    assert_eq!(CdpPipeFramer::encode(&input)?.len(), MAX_FRAME_BYTES + 1);
    input.push(' ');
    assert!(matches!(
        CdpPipeFramer::encode(&input),
        Err(FrameError::Oversize)
    ));
    input.push('\0');
    let mut pipe = CdpPipeFramer::default();
    assert!(matches!(
        pipe.push(input.as_bytes(), |_| {}),
        Err(FrameError::Oversize)
    ));
    Ok(())
}

fn rect(x: i32, y: i32, width: i32, height: i32) -> IntRect {
    IntRect {
        x,
        y,
        width,
        height,
    }
}

#[test]
fn every_pixel_is_delivered_once_or_blocked() {
    let slot = rect(-2, -1, 10, 8);
    let clip = rect(-1, -2, 8, 7);
    let menu = rect(0, 0, 4, 4);
    let overlays = [
        menu,
        rect(2, 2, 8, 2),
        menu,
        rect(-4, 1, 4, 2),
        rect(1, 1, -1, 2),
    ];
    for modal in [false, true] {
        let region = compute_unoccluded_hit_region(slot, clip, modal, &overlays);
        for y in -3..9 {
            for x in -4..11 {
                let hit =
                    |r: &IntRect| x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height;
                let allowed = !modal && hit(&slot) && hit(&clip) && !overlays.iter().any(hit);
                assert_eq!(
                    region.iter().filter(|r| hit(r)).count(),
                    usize::from(allowed)
                );
            }
        }
    }
    assert!(compute_unoccluded_hit_region(slot, clip, false, &[slot]).is_empty());
    let edge = rect(i32::MAX, i32::MIN, 2, 1);
    assert_eq!(
        compute_unoccluded_hit_region(edge, edge, false, &[]),
        [rect(i32::MAX, i32::MIN, 1, 1)]
    );
}

#[test]
fn control_distinguishes_viewers_owners_and_pending_dialogs() {
    use TabAction::*;
    use TabControlOwner::*;
    let actions = [Status, SnapshotOrWait, Mutate, ResolveDialog, Close];
    for (owner, reads, writes, closes) in [
        (CallerAgent, true, true, true),
        (Unclaimed, true, true, false),
        (OtherAgent, true, false, false),
        (
            HumanViewer {
                owned_by_caller: false,
            },
            true,
            false,
            false,
        ),
        (
            HumanViewer {
                owned_by_caller: true,
            },
            false,
            false,
            false,
        ),
    ] {
        assert_eq!(
            actions.map(|a| owner.allows(a, false)),
            [true, reads, writes, false, closes]
        );
        assert_eq!(
            actions.map(|a| owner.allows(a, true)),
            [true, false, false, writes, closes]
        );
    }
}

#[test]
fn suspend_requires_full_timeout_and_no_pins() {
    let idle = SuspendEligibility {
        hidden_idle_ms: 60_000,
        ..Default::default()
    };
    assert!(idle.can_try_suspend());
    for pinned in [
        SuspendEligibility {
            hidden_idle_ms: 59_999,
            ..idle
        },
        SuspendEligibility {
            visible: true,
            ..idle
        },
        SuspendEligibility {
            active_agent: true,
            ..idle
        },
        SuspendEligibility {
            screencast: true,
            ..idle
        },
        SuspendEligibility {
            picture_in_picture: true,
            ..idle
        },
        SuspendEligibility {
            audio: true,
            ..idle
        },
        SuspendEligibility {
            dialog: true,
            ..idle
        },
        SuspendEligibility {
            download: true,
            ..idle
        },
        SuspendEligibility {
            capture: true,
            ..idle
        },
        SuspendEligibility {
            pending_input: true,
            ..idle
        },
        SuspendEligibility {
            navigating: true,
            ..idle
        },
        SuspendEligibility {
            authenticating: true,
            ..idle
        },
    ] {
        assert!(!pinned.can_try_suspend(), "{pinned:?}");
    }
}

#[test]
fn only_published_refs_and_live_suspend_requests_survive() -> Result<(), &'static str> {
    let mut pool = PreviewTabPool::default();
    let first = pool.open("a").ok_or("open")?;
    let token = pool.publish_ref("a", first, "f2e31").ok_or("publish")?;
    assert_eq!(pool.resolve_ref("a", token.as_str()), Some("f2e31"));
    for bad in ["e1", "f2e31>>css=a", "f2e31 ", "fe31", "e", "e-2"] {
        assert!(
            pool.resolve_ref("a", &format!("coop-{first}-{bad}"))
                .is_none()
        );
    }
    assert!(pool.publish_ref("a", first, "e2>>e3").is_none());
    assert!(
        pool.resolve_ref("a", &format!("coop-0{first}-f2e31"))
            .is_none()
    );
    let idle = SuspendEligibility {
        hidden_idle_ms: 60_000,
        ..Default::default()
    };
    assert!(pool.can_try_suspend("a", first, idle));
    let next = pool.bump_generation("a", first).ok_or("handoff")?;
    assert!(!pool.can_try_suspend("a", first, idle));
    assert!(pool.publish_ref("a", first, "e9").is_none());
    assert!(pool.bump_generation("a", first).is_none());
    assert!(pool.resolve_ref("a", token.as_str()).is_none());
    assert!(pool.close("a", next));
    let reopened = pool.open("a").ok_or("reopen")?;
    assert!(!pool.close("a", next));
    assert!(pool.publish_ref("a", reopened, "f2e31").is_some());
    assert!(pool.resolve_ref("a", token.as_str()).is_none());
    Ok(())
}

#[test]
fn preflight_has_a_shared_strict_deadline() {
    use PreflightScenario::*;
    for scenario in [
        Win32WebView2RuntimeMissing,
        LinuxChromiumMissing,
        LinuxSnapFlatpakSandboxRestricted,
        LinuxWaylandCompanionWindowNotice,
        CdpHandshakeBlocked,
    ] {
        assert_eq!(
            scenario.issue().blocking,
            scenario != LinuxWaylandCompanionWindowNotice
        );
        assert_eq!(
            PreflightResult::at_elapsed(Duration::from_millis(199), Some(scenario)),
            PreflightResult::Issue(scenario.issue())
        );
        assert_eq!(
            PreflightResult::at_elapsed(Duration::from_millis(200), Some(scenario)),
            PreflightResult::Unknown
        );
    }
}
