use super::BoundedLru;

#[test]
fn promotion_relinks_middle_in_place_and_peek_does_not_promote() {
    let mut cache = BoundedLru::new(4096);
    for i in 0..4096 {
        assert_eq!(cache.insert(i, i), None);
    }
    let slot = cache.map[&2048];
    assert_eq!(cache.get(&2048), Some(&2048));
    assert_eq!(cache.tail, Some(slot));
    assert_eq!(cache.nodes[slot].prev, Some(cache.map[&4095]));
    assert_eq!(cache.nodes[cache.map[&2047]].next, Some(cache.map[&2049]));
    assert_eq!(cache.nodes[cache.map[&2049]].prev, Some(cache.map[&2047]));
    assert_eq!(cache.get(&0), Some(&0));
    assert_eq!(cache.peek(&1), Some(&1));
    assert_eq!(cache.insert(4096, 1), Some((1, 1)));
    assert_eq!(cache.insert(2, 22), None);
    assert_eq!(cache.insert(4097, 1), Some((3, 3)));
    assert_eq!(cache.get(&2), Some(&22));
    assert_eq!(cache.len(), 4096);
}

#[test]
fn removal_reuses_storage_and_preserves_neighbors() {
    let mut cache = BoundedLru::new(4);
    for key in ["a", "b", "c", "d"] {
        cache.insert(key.to_owned(), 1);
    }
    for key in ["b", "a", "d", "c"] {
        assert_eq!(cache.remove(key), Some(1));
        assert_eq!(cache.remove(key), None);
    }
    assert!(cache.is_empty());
    for i in 0..100 {
        let evicted = cache.insert(i.to_string(), i);
        assert_eq!(evicted, (i >= 4).then(|| ((i - 4).to_string(), i - 4)));
        assert!(cache.nodes.len() <= 4);
    }
    cache.clear();
    assert!(cache.is_empty());
    assert_eq!(cache.get("99"), None);
    assert_eq!(cache.insert(String::from("new"), 7), None);
    assert_eq!(cache.get("new"), Some(&7));
}

#[test]
fn zero_capacity_returns_every_insert_and_one_replaces_in_place() {
    let mut disabled = BoundedLru::new(0);
    assert_eq!(disabled.insert(1, 2), Some((1, 2)));
    assert!(disabled.is_empty());
    let mut one = BoundedLru::new(1);
    assert_eq!(one.insert(1, 2), None);
    assert_eq!(one.insert(1, 3), None);
    assert_eq!(one.insert(2, 4), Some((1, 3)));
    assert_eq!(one.remove(&2), Some(4));
    assert!(one.is_empty());
}
