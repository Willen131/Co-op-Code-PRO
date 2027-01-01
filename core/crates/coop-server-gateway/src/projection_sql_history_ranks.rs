//! Snapshot-local, bounded history cursor rank cache.
use super::super::{MAX_CURSOR_LEN, read_application_sequence_conn};
use super::{Connection, ThreadHistoryCursor, Value, VecDeque};

// Positions are client input. Only reuse ranks from local pages issued on the same
// database snapshot. A stale or evicted anchor pays for one exact relocation.
#[derive(PartialEq, Eq)]
struct Rank {
    database: String,
    sequence: u64,
    thread: String,
    item: String,
    position: usize,
    total: usize,
}

const MAX_REMEMBERED_RANKS: usize = 256;
static RANKS: parking_lot::Mutex<VecDeque<Rank>> = parking_lot::Mutex::new(VecDeque::new());

fn touch_rank(ranks: &mut VecDeque<Rank>, matches: impl Fn(&Rank) -> bool) -> Option<usize> {
    let index = ranks.iter().rposition(matches)?;
    let rank = ranks.remove(index)?;
    let position = rank.position;
    ranks.push_back(rank);
    Some(position)
}

fn insert_rank(ranks: &mut VecDeque<Rank>, rank: Rank) {
    if touch_rank(ranks, |r| *r == rank).is_some() {
        return;
    }
    if ranks.len() >= MAX_REMEMBERED_RANKS {
        ranks.pop_front();
    }
    ranks.push_back(rank);
}

pub(super) fn remembered_rank(
    conn: &Connection,
    c: &ThreadHistoryCursor,
    total: usize,
) -> Option<usize> {
    let database = conn.path()?;
    let sequence = read_application_sequence_conn(conn);
    let position = touch_rank(&mut RANKS.lock(), |r| {
        r.sequence == sequence
            && r.database == database
            && r.thread == c.st
            && r.item == c.si
            && r.position == c.p
            && r.total == total
    })?;
    position.checked_add(usize::from(c.inclusive == Some(true)))
}

pub(super) fn remember_rank(conn: &Connection, id: &str, row: &Value, total: usize) {
    let (Some(database), Some(item), Some(p)) = (
        conn.path(),
        row["sourceItemId"].as_str(),
        row["position"].as_u64(),
    ) else {
        return;
    };
    if item.len() + id.len() > MAX_CURSOR_LEN {
        return;
    }
    let rank = Rank {
        database: database.to_owned(),
        sequence: read_application_sequence_conn(conn),
        thread: id.to_owned(),
        item: item.to_owned(),
        position: p as usize,
        total,
    };
    insert_rank(&mut RANKS.lock(), rank);
}

#[test]
fn rank_hits_and_reissued_anchors_refresh_the_bounded_lru() {
    let mut ranks = VecDeque::new();
    let rank = |position| Rank {
        database: "db".into(),
        sequence: 7,
        thread: "thread".into(),
        item: format!("item-{position}"),
        position,
        total: 1000,
    };
    insert_rank(&mut ranks, rank(0));
    insert_rank(&mut ranks, rank(0));
    assert_eq!(ranks.len(), 1);
    for position in 1..MAX_REMEMBERED_RANKS {
        insert_rank(&mut ranks, rank(position));
    }
    assert_eq!(touch_rank(&mut ranks, |r| r.position == 0), Some(0));
    insert_rank(&mut ranks, rank(1));
    assert_eq!(ranks.len(), MAX_REMEMBERED_RANKS);
    assert_eq!(touch_rank(&mut ranks, |r| r.sequence == 8), None);
    insert_rank(&mut ranks, rank(MAX_REMEMBERED_RANKS));
    assert_eq!(ranks.len(), MAX_REMEMBERED_RANKS);
    assert_eq!(touch_rank(&mut ranks, |r| r.position == 2), None);
    assert_eq!(touch_rank(&mut ranks, |r| r.position == 0), Some(0));
    assert_eq!(touch_rank(&mut ranks, |r| r.position == 1), Some(1));
}
