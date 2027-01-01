//! Share the writer's blocking receive with the deferred index scheduler.
use super::outbox::Pruner;
use super::retention::StepRetention;
use rusqlite::Connection;
use std::time::{Duration, Instant};

// A kernel without a server ready signal (e.g. a local tool) still drains
// its first burst. The server explicitly completes this step before ready.
const STARTUP_QUIET: Duration = Duration::from_secs(1);
const WRITE_QUIET: Duration =
    Duration::from_millis(crate::SqlitePragmas::DEFERRED_INDEX_WRITE_QUIET_MS);

#[derive(Debug, PartialEq, Eq)]
pub(super) enum IdleAction {
    Index,
    Maintain,
    Wait(Duration),
    Park,
}

#[derive(Default)]
enum Timer {
    #[default]
    Pending,
    Armed(Instant),
    Done,
}

#[derive(Default)]
pub(super) struct IdleMaintenance {
    timer: Timer,
    maintained: bool,
    prune: Pruner,
    retention: StepRetention,
}

impl IdleMaintenance {
    pub(super) fn finish_startup(&mut self, db: &mut Connection, indexes_ready: bool) {
        self.run(db, indexes_ready);
        self.timer = Timer::Done;
        self.maintained = true;
    }

    pub(super) fn record_activity(&mut self) {
        self.timer = Timer::Pending;
    }

    // Arm on first empty queue after the work completes, even for long writes.
    pub(super) fn next(
        &mut self,
        now: Instant,
        index: Option<Instant>,
        closing: bool,
    ) -> IdleAction {
        if closing {
            return IdleAction::Park;
        }
        // Avoid an extra maintenance pass before deferred indexes are ready.
        if let Some(at) = index {
            if at > now {
                return IdleAction::Wait(at - now);
            }
            self.record_activity();
            return IdleAction::Index;
        }
        if matches!(self.timer, Timer::Pending) {
            let quiet = if self.maintained {
                WRITE_QUIET
            } else {
                STARTUP_QUIET
            };
            self.timer = Timer::Armed(now + quiet);
        }
        match self.timer {
            Timer::Armed(at) if at > now => IdleAction::Wait(at - now),
            Timer::Armed(_) => {
                self.timer = Timer::Done;
                self.maintained = true;
                IdleAction::Maintain
            }
            _ => IdleAction::Park,
        }
    }

    pub(super) fn run(&mut self, db: &mut Connection, indexes_ready: bool) {
        if indexes_ready && let Err(error) = self.prune.batch(db) {
            tracing::debug!(%error, "could not prune settled outbox");
        }
        if indexes_ready && let Err(error) = self.retention.batch(db) {
            tracing::debug!(%error, "could not trim expired history");
        }
        if let Err(error) = crate::maintenance::incremental(db, 64) {
            tracing::debug!(%error, "could not reclaim idle database pages");
        }
        if let Err(error) = db.execute_batch("PRAGMA shrink_memory") {
            tracing::debug!(%error, "could not release SQLite writer memory");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    use std::sync::mpsc;

    #[test]
    fn ready_writer_parks_immediately_without_a_delayed_checkpoint() -> rusqlite::Result<()> {
        let mut db = Connection::open_in_memory()?;
        let mut idle = IdleMaintenance::default();
        let now = Instant::now();
        idle.record_activity();
        idle.finish_startup(&mut db, true);
        for seconds in [0, 1, 2, 5, 30, 45] {
            assert_eq!(
                idle.next(now + Duration::from_secs(seconds), None, false),
                IdleAction::Park
            );
        }
        idle.record_activity();
        assert_eq!(idle.next(now, None, false), IdleAction::Wait(WRITE_QUIET));
        Ok(())
    }

    #[test]
    fn shrink_once_after_quiet_and_park_until_activity() -> rusqlite::Result<()> {
        let mut db = Connection::open_in_memory()?;
        let (sent, observed) = mpsc::channel();
        db.authorizer(Some(move |ctx: AuthContext<'_>| {
            if let AuthAction::Pragma {
                pragma_name: "shrink_memory",
                ..
            } = ctx.action
            {
                let _ = sent.send(());
            }
            Authorization::Allow
        }));
        let mut idle = IdleMaintenance::default();
        let start = Instant::now();
        let sec = Duration::from_secs(1);
        assert_eq!(idle.next(start, None, false), IdleAction::Wait(sec));
        // A write during boot restarts the quiet period after the queue drains.
        idle.record_activity();
        let drained = start + sec / 2;
        assert_eq!(idle.next(drained, None, false), IdleAction::Wait(sec));
        assert_eq!(
            idle.next(start + sec, None, false),
            IdleAction::Wait(sec / 2)
        );
        assert_eq!(idle.next(drained + sec, None, false), IdleAction::Maintain);
        // Even an unavailable pruning index must not suppress shrink.
        idle.run(&mut db, true);
        for t in [2, 15, 30, 45, 60, 3600] {
            assert_eq!(idle.next(start + t * sec, None, false), IdleAction::Park);
        }
        assert_eq!(observed.try_iter().count(), 1);
        idle.record_activity();
        let later = start + 3601 * sec;
        assert_eq!(idle.next(later, None, false), IdleAction::Wait(5 * sec));
        assert_eq!(
            idle.next(later + 5 * sec, None, false),
            IdleAction::Maintain
        );
        idle.run(&mut db, false);
        assert_eq!(observed.try_iter().count(), 1);
        Ok(())
    }

    #[test]
    fn quiet_vacuum_obeys_page_limit_without_converting_legacy_databases()
    -> Result<(), crate::SqliteError> {
        for (mode, reclaimed) in [("NONE", 0), ("INCREMENTAL", 64)] {
            let mut db = Connection::open_in_memory()?;
            db.execute_batch(&format!("PRAGMA auto_vacuum={mode}"))?;
            crate::migrations::apply(&mut db, false)?;
            db.execute_batch(
                "CREATE TABLE t(x); INSERT INTO t VALUES(zeroblob(1048576)); DROP TABLE t",
            )?;
            let free =
                |db: &Connection| db.query_row("PRAGMA freelist_count", [], |r| r.get::<_, u32>(0));
            let before = free(&db)?;
            assert!(before > 64);
            IdleMaintenance::default().run(&mut db, true);
            assert_eq!(before - free(&db)?, reclaimed);
        }
        Ok(())
    }

    #[test]
    fn index_deadline_and_close_take_precedence() {
        let mut idle = IdleMaintenance::default();
        let now = Instant::now();
        let delay = Duration::from_secs(5);
        let index = Some(now + delay);
        assert_eq!(idle.next(now, index, false), IdleAction::Wait(delay));
        assert_eq!(idle.next(now + delay, index, false), IdleAction::Index);
        assert_eq!(
            idle.next(now + delay, None, false),
            IdleAction::Wait(STARTUP_QUIET)
        );
        assert_eq!(
            idle.next(now + delay + STARTUP_QUIET, None, true),
            IdleAction::Park
        );
    }
}
