use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_orchestrator::{
    PositionPlacement, ThreadProjection, TurnItemPositionAllocator, apply_event_to_projection,
};
use coop_primitives::{EventSequence, RunOrdinal};
use serde_json::{Value, json};

fn fold(
    projection: &mut ThreadProjection,
    ty: &str,
    payload: Value,
) -> Result<(), Box<dyn std::error::Error>> {
    let event = OrchestrationDomainEvent {
        base: EventBase {
            id: "e".into(),
            thread_id: "t".into(),
            occurred_at: "now".into(),
            run_id: None,
            node_id: None,
            driver: None,
            provider_instance_id: None,
            raw_event_id: None,
        },
        event_type: ty.into(),
        payload,
    };
    apply_event_to_projection(projection, &event, EventSequence(1))?;
    Ok(())
}

#[test]
fn snapshot_continues_folding_with_first_match_and_stable_visible_positions()
-> Result<(), Box<dyn std::error::Error>> {
    let mut p = ThreadProjection::empty("t");
    p.messages = vec![json!({"id":"a"}), json!(null), json!({"id":"a"})];
    for thread in ["t", "other"] {
        fold(
            &mut p,
            "turn-item.updated",
            json!({"threadId":thread,"id":"x"}),
        )?;
    }
    fold(&mut p, "run.created", json!({"id":"r"}))?;
    let bytes = serde_json::to_vec(&p)?;
    let mut restored: ThreadProjection = serde_json::from_slice(&bytes)?;
    assert_eq!(p, restored);
    assert_eq!(serde_json::to_vec(&restored)?, bytes);
    assert!(serde_json::to_value(&p)?.get("indexes").is_none());

    for state in [&mut p, &mut restored] {
        fold(state, "message.updated", json!({"id":"a","text":"new"}))?;
        fold(state, "message.updated", json!({"id":7}))?;
        fold(state, "message.updated", json!({"id":7}))?;
        fold(state, "turn-item.updated", json!({"id":"x","value":1}))?;
        fold(state, "run.background-work-cancelled", json!({"runId":"r"}))?;
    }
    assert_eq!(serde_json::to_vec(&restored)?, serde_json::to_vec(&p)?);
    assert_eq!(p.messages.len(), 5);
    assert_eq!(p.messages[0]["text"], "new");
    assert_eq!(p.messages[2], json!({"id":"a"}));
    assert_eq!(p.turn_items.len(), 1);
    assert_eq!(p.visible_turn_items.len(), 2);
    assert_eq!(p.visible_turn_items[0].item, p.turn_items[0]);
    assert_eq!(p.visible_turn_items[1].item["threadId"], "other");
    assert_eq!(p.runs[0]["restartCancelledBackgroundWork"]["runId"], "r");
    Ok(())
}

#[test]
fn replacements_and_detach_keep_original_order() -> Result<(), Box<dyn std::error::Error>> {
    let mut p = ThreadProjection::empty("t");
    for (ty, plural, singular) in [
        ("thread.issue-synced", "issues", "issue"),
        ("thread.pull-request-synced", "pullRequests", "pullRequest"),
    ] {
        fold(&mut p, ty, json!({(singular):{"id":"a"}}))?;
        fold(&mut p, ty, json!({(plural):[{"id":"b"}]}))?;
        fold(&mut p, ty, json!({(singular):{"id":"a"}}))?;
        fold(&mut p, ty, json!({(singular):{"id":"b","n":2}}))?;
    }
    assert_eq!(
        p.thread.issues,
        vec![json!({"id":"b","n":2}), json!({"id":"a"})]
    );
    assert_eq!(p.thread.pull_requests, p.thread.issues);
    fold(&mut p, "plan.updated", json!({"id":"old"}))?;
    p.plans[0]["id"] = json!("new");
    p.invalidate_indexes();
    fold(&mut p, "plan.updated", json!({"id":"new","n":1}))?;
    assert_eq!(p.plans, vec![json!({"id":"new","n":1})]);
    for id in ["a", "b", "c"] {
        fold(&mut p, "provider-session.attached", json!({"id":id}))?;
    }
    fold(&mut p, "provider-session.detached", json!({"id":"a"}))?;
    fold(&mut p, "provider-session.updated", json!({"id":"c","n":2}))?;
    assert_eq!(
        p.provider_sessions,
        vec![json!({"id":"b"}), json!({"id":"c","n":2})]
    );
    Ok(())
}

#[test]
fn positions_match_scanned_ranges_before_fifo_eviction() {
    let bands = [
        i64::MIN,
        i64::MIN / 1_000_000,
        -1,
        0,
        1,
        i64::MAX / 1_000_000,
        i64::MAX,
    ];
    for capacity in [1, 4, 13] {
        let mut allocator = TurnItemPositionAllocator::with_limits(capacity, 1);
        let mut rows: Vec<(String, i64)> = Vec::new();
        let mut seed = 17_u32;
        for _ in 0..3000 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let id = (seed % 17).to_string();
            let run = RunOrdinal(bands[(seed as usize >> 8) % bands.len()]);
            let keep = seed & 16 != 0;
            let start = seed & 32 != 0;
            let placement = if start {
                PositionPlacement::RunStart
            } else {
                PositionPlacement::Append
            };
            let (lo, hi) = run.turn_item_slot_bounds();
            let current = rows.iter().position(|(key, _)| key == &id);
            let expected = match current.map(|i| rows[i].1) {
                Some(value) if keep || (lo..=hi).contains(&value) => value,
                _ => {
                    let occupied = rows
                        .iter()
                        .map(|row| row.1)
                        .filter(|n| (lo..=hi).contains(n));
                    if start && !occupied.clone().any(|n| n == lo) {
                        lo
                    } else {
                        occupied.fold(lo, i64::max).saturating_add(1).min(hi)
                    }
                }
            };
            assert_eq!(
                allocator.normalize(&id, Some(run), placement, keep),
                expected
            );
            if let Some(i) = current {
                rows[i].1 = expected;
            } else {
                if rows.len() == capacity {
                    let (evicted, _) = rows.remove(0);
                    assert_eq!(allocator.get(&evicted), None);
                }
                rows.push((id, expected));
            }
        }
    }
}
