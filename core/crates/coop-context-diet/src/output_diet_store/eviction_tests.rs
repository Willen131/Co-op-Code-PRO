use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn tiny_snapshots_are_bounded_and_removed_from_all_indexes() -> TestResult {
    let owner = ThreadId::new("owner")?;
    for text in ["", "x"] {
        let store = OutputDietStore::default();
        let (first, _) = store.store_snapshot(&owner, text);
        for _ in 1..MAX_THREAD_SNAPSHOTS {
            store.store_snapshot(&owner, text);
        }
        assert!(store.inner.lock().ref_index.contains_key(&first));
        let (last, _) = store.store_snapshot(&owner, text);
        {
            let inner = store.inner.lock();
            let bucket = &inner.buckets[&owner];
            assert_eq!(bucket.order.len(), MAX_THREAD_SNAPSHOTS);
            assert_eq!(bucket.snapshots.len(), MAX_THREAD_SNAPSHOTS);
            assert_eq!(bucket.total_bytes, MAX_THREAD_SNAPSHOTS * text.len());
            assert_eq!(inner.ref_index.len(), MAX_THREAD_SNAPSHOTS);
            assert!(!inner.ref_index.contains_key(&first));
            assert!(!bucket.snapshots.contains_key(&first));
            assert!(bucket.snapshots.contains_key(&last));
            for (id, snapshot) in &bucket.snapshots {
                assert_eq!(bucket.order.get(&snapshot.position), Some(id));
                assert_eq!(inner.ref_index.get(id), Some(&owner));
            }
        }
        store.gc_thread(&owner);
        assert!(store.inner.lock().ref_index.is_empty());
    }
    Ok(())
}

#[test]
fn full_text_budget_is_available_after_multiple_evictions() -> TestResult {
    let store = OutputDietStore::new(1, 4096);
    let thread = ThreadId::new("owner")?;
    for text in ["", "x", "second"] {
        store.store_snapshot(&thread, text);
    }
    let full = "abcd".repeat(1024);
    let (id, clamped) = store.store_snapshot(&thread, &full);
    assert!(!clamped);
    let inner = store.inner.lock();
    let bucket = &inner.buckets[&thread];
    assert_eq!(bucket.total_bytes, full.len());
    assert_eq!(bucket.snapshots.len(), 1);
    assert_eq!(bucket.order.len(), 1);
    assert_eq!(inner.ref_index.len(), 1);
    assert_eq!(inner.ref_index.get(&id), Some(&thread));
    assert_eq!(&*bucket.snapshots[&id].text, full.as_str());
    Ok(())
}

#[test]
fn only_successful_expansions_refresh_snapshot_and_thread_lru() -> TestResult {
    let a = ThreadId::new("a")?;
    let b = ThreadId::new("b")?;
    let c = ThreadId::new("c")?;
    let parent = ThreadId::new("parent")?;
    let external = ExpandCallerScope::ExternalClient;
    for bytes in [false, true] {
        let store = OutputDietStore::new(2, 6);
        let (first, _) = store.store_snapshot(&a, "abc");
        let (second, _) = store.store_snapshot(&a, "def");
        let (other, _) = store.store_snapshot(&b, "ghi");
        let caller = ExpandCallerScope::Thread(parent.clone());
        let lineage = |_: &ThreadId| {
            assert!(store.inner.try_lock().is_some());
            Some(parent.clone())
        };
        let reference = format!("#{first}");
        if bytes {
            let page = store.expand_bytes(&reference, &caller, 0, 3, lineage)?;
            assert_eq!(page.text, "abc");
        } else {
            let input = ExpandRefInput {
                ref_id: &reference,
                caller,
                start_line: None,
                end_line: None,
                grep: None,
                max_chars: None,
            };
            assert_eq!(store.expand_ref(&input, lineage)?.text, "1: abc");
        }
        for id in [&second, &other] {
            let denied = ExpandCallerScope::Thread(c.clone());
            assert!(matches!(
                store.expand_bytes(id, &denied, 0, 3, |_| None),
                Err(ContextDietError::AccessDenied { .. })
            ));
            assert!(matches!(
                store.expand_bytes(id, &external, 4, 3, |_| None),
                Err(ContextDietError::InvalidRequest { .. })
            ));
        }
        store.store_snapshot(&c, "jkl");
        store.store_snapshot(&a, "mno");
        let inner = store.inner.lock();
        assert!(inner.ref_index.contains_key(&first));
        assert!(!inner.ref_index.contains_key(&second));
        assert!(!inner.ref_index.contains_key(&other));
        assert_eq!(inner.buckets[&a].total_bytes, 6);
    }
    Ok(())
}

#[test]
fn lineage_callback_can_collect_owner_without_resurrecting_it() -> TestResult {
    let store = OutputDietStore::new(1, 8);
    let owner = ThreadId::new("owner")?;
    let parent = ThreadId::new("parent")?;
    let (id, _) = store.store_snapshot(&owner, "snapshot");
    let caller = ExpandCallerScope::Thread(parent.clone());
    let page = store.expand_bytes(&id, &caller, 0, 8, |_| {
        assert!(store.inner.try_lock().is_some());
        store.gc_thread(&owner);
        store.store_snapshot(&parent, "new");
        Some(parent.clone())
    })?;
    assert_eq!(page.text, "snapshot");
    let inner = store.inner.lock();
    assert!(!inner.buckets.contains_key(&owner));
    assert!(inner.buckets.contains_key(&parent));
    Ok(())
}
