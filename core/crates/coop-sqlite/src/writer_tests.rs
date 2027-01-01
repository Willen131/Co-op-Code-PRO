use super::*;

#[test]
fn passive_checkpoint_retries_after_reader_releases_snapshot()
-> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::temp_dir().join(format!("coop-wal-{}.sqlite", std::process::id()));
    let _ = std::fs::remove_file(&path);
    std::fs::File::create_new(&path)?;
    let db = Connection::open(&path)?;
    db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(x); INSERT INTO t VALUES(1)")?;
    let reader = Connection::open(&path)?;
    reader.execute_batch("BEGIN; SELECT * FROM t")?;
    db.execute_batch("INSERT INTO t VALUES(2)")?;
    let incomplete = passive_checkpoint(&db);
    reader.execute_batch("ROLLBACK")?;
    let completed = passive_checkpoint(&db);
    drop(reader);
    drop(db);
    std::fs::remove_file(path)?;
    assert!(!incomplete);
    assert!(completed);
    Ok(())
}

#[test]
fn wal_backoff_and_group_commit_byte_budget() {
    assert_eq!(wal_backoff_delay(0), Duration::from_millis(250));
    assert_eq!(wal_backoff_delay(1), Duration::from_millis(500));
    assert_eq!(wal_backoff_delay(2), Duration::from_millis(1_000));
    assert_eq!(wal_backoff_delay(3), Duration::from_millis(2_000));
    assert_eq!(wal_backoff_delay(4), Duration::from_millis(5_000));
    assert_eq!(wal_backoff_delay(99), Duration::from_millis(5_000));

    let policy = GroupCommitPolicy::default();
    assert!(!should_stop_batch(
        0,
        0,
        usize::MAX,
        Duration::ZERO,
        &policy
    ));
    assert!(!should_stop_batch(
        1,
        500_000,
        548_576,
        Duration::ZERO,
        &policy
    ));
    assert!(should_stop_batch(
        1,
        500_000,
        548_577,
        Duration::ZERO,
        &policy
    ));
    assert!(should_stop_batch(1, 1, usize::MAX, Duration::ZERO, &policy));
    assert!(should_stop_batch(64, 0, 0, Duration::ZERO, &policy));
    assert!(should_stop_batch(
        1,
        0,
        0,
        Duration::from_millis(100),
        &policy
    ));
}

#[test]
fn covering_index_statements_parse_every_ddl_entry() {
    let parsed = crate::migrations::covering_index_statements();
    let expected_raw = include_str!("migrations/indexes_covering.sql")
        .matches("CREATE INDEX IF NOT EXISTS")
        .count();
    assert_eq!(parsed.len(), expected_raw);
    assert!(parsed.len() >= 18);
    for (name, sql) in &parsed {
        assert!(name.starts_with("idx_"), "unexpected index name `{name}`");
        assert!(sql.contains(name), "sql missing `{name}`");
    }
}

struct TempDb {
    dir: std::path::PathBuf,
}

impl TempDb {
    fn new(label: &str) -> Result<Self, std::io::Error> {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "coop-writer-test-{label}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    fn path(&self) -> std::path::PathBuf {
        self.dir.join("statev2.sqlite")
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn deferred_index_defaults_and_exponential_backoff_schedule() {
    assert_eq!(Limits::DEFERRED_INDEX_STARTUP_QUIET_MS, 15_000);
    assert_eq!(Limits::DEFERRED_INDEX_WRITE_QUIET_MS, 5_000);
    assert_eq!(
        Limits::DEFERRED_INDEX_INTERRUPT_BACKOFF_MS,
        [5_000, 10_000, 20_000, 40_000, 60_000]
    );

    let default_policy = DeferredIndexPolicy::default();
    assert_eq!(default_policy.startup_delay, Duration::from_secs(15));
    assert_eq!(default_policy.write_quiet_delay, Duration::from_secs(5));
    assert_eq!(
        default_policy.interrupt_backoff_delay(0),
        Duration::from_secs(5)
    );
    assert_eq!(
        default_policy.interrupt_backoff_delay(1),
        Duration::from_secs(10)
    );
    assert_eq!(
        default_policy.interrupt_backoff_delay(2),
        Duration::from_secs(20)
    );
    assert_eq!(
        default_policy.interrupt_backoff_delay(3),
        Duration::from_secs(40)
    );
    assert_eq!(
        default_policy.interrupt_backoff_delay(4),
        Duration::from_secs(60)
    );
    assert_eq!(
        default_policy.interrupt_backoff_delay(5),
        Duration::from_secs(60)
    );
    assert_eq!(
        default_policy.interrupt_backoff_delay(99),
        Duration::from_secs(60)
    );

    let fast_policy = DeferredIndexPolicy {
        startup_delay: Duration::from_millis(25),
        write_quiet_delay: Duration::from_millis(10),
        on_step_start: None,
    };
    assert_eq!(
        fast_policy.interrupt_backoff_delay(0),
        Duration::from_millis(10)
    );
    assert_eq!(
        fast_policy.interrupt_backoff_delay(1),
        Duration::from_millis(20)
    );
    assert_eq!(
        fast_policy.interrupt_backoff_delay(2),
        Duration::from_millis(40)
    );
    assert_eq!(
        fast_policy.interrupt_backoff_delay(3),
        Duration::from_millis(80)
    );
    assert_eq!(
        fast_policy.interrupt_backoff_delay(4),
        Duration::from_millis(120)
    );
    assert_eq!(
        fast_policy.interrupt_backoff_delay(12),
        Duration::from_millis(120)
    );

    let zero_policy = DeferredIndexPolicy {
        startup_delay: Duration::ZERO,
        write_quiet_delay: Duration::ZERO,
        on_step_start: None,
    };
    assert_eq!(zero_policy.interrupt_backoff_delay(3), Duration::ZERO);
}

#[test]
fn startup_and_write_quiet_deadlines_defer_builds_during_oltp_bursts()
-> Result<(), Box<dyn std::error::Error>> {
    let boot = Instant::now();
    let mut scheduler = DeferredIndexScheduler::from_missing(
        VecDeque::from([("idx_a".into(), "SELECT 1".into())]),
        DeferredIndexPolicy::default(),
        boot,
    );
    assert_eq!(scheduler.compute_deadline(), boot + Duration::from_secs(15));

    scheduler.record_write(boot + Duration::from_secs(2));
    assert_eq!(scheduler.compute_deadline(), boot + Duration::from_secs(15));

    for sec in [12_u64, 14, 16] {
        scheduler.record_write(boot + Duration::from_secs(sec));
        assert_eq!(
            scheduler.compute_deadline(),
            boot + Duration::from_secs(sec + 5)
        );
    }

    let tmp = TempDb::new("quiet-burst")?;
    let mut db = Connection::open(tmp.path())?;
    configure(&db)?;
    crate::migrations::apply(&mut db, true)?;
    let started = Arc::new(AtomicUsize::new(0));
    let started_probe = Arc::clone(&started);
    let policy = DeferredIndexPolicy {
        startup_delay: Duration::from_secs(15),
        write_quiet_delay: Duration::from_secs(5),
        on_step_start: Some(Arc::new(move |_| {
            started_probe.fetch_add(1, Ordering::SeqCst);
        })),
    };
    let writer = Writer::start(db, true, policy)?;
    for i in 0..16_i64 {
        writer.submit(move |tx| {
            tx.execute_batch("CREATE TABLE IF NOT EXISTS burst_probe(id INTEGER PRIMARY KEY)")?;
            tx.execute("INSERT INTO burst_probe VALUES(?1)", [i])?;
            Ok(())
        })?;
    }
    assert_eq!(started.load(Ordering::SeqCst), 0);
    assert!(writer.deferred_indexes_remaining() >= 18);
    writer.shutdown()?;
    Ok(())
}

#[test]
fn sqlite_interrupt_escalates_backoff_to_cap_and_single_completion_resets()
-> Result<(), Box<dyn std::error::Error>> {
    use rusqlite::functions::FunctionFlags;
    use std::sync::atomic::AtomicBool;

    let db = Connection::open_in_memory()?;
    db.execute_batch(
        "CREATE TABLE items(x INTEGER);
         WITH RECURSIVE cnt(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM cnt WHERE x < 16)
         INSERT INTO items SELECT x FROM cnt;",
    )?;

    let should_interrupt = Arc::new(AtomicBool::new(false));
    let (entered_tx, mut entered_rx) = mpsc::channel::<()>();
    let (resume_tx, resume_rx) = mpsc::channel::<()>();
    let gate_flag = Arc::clone(&should_interrupt);
    let gate_resume = Mutex::new(resume_rx);
    db.create_scalar_function(
        "coop_interrupt_gate",
        1,
        FunctionFlags::SQLITE_DETERMINISTIC,
        move |ctx| {
            let val: i64 = ctx.get(0)?;
            if gate_flag.swap(false, Ordering::AcqRel) {
                let _ = entered_tx.send(());
                gate_resume.lock().recv_timeout(Duration::from_secs(10))
                    .map_err(|err| rusqlite::Error::UserFunctionError(Box::new(err)))?;
            }
            Ok(val)
        },
    )?;

    let boot = Instant::now();
    let missing = VecDeque::from([
        (
            "idx_gate_a".to_owned(),
            "CREATE INDEX IF NOT EXISTS idx_gate_a ON items(coop_interrupt_gate(x))".to_owned(),
        ),
        (
            "idx_gate_b".to_owned(),
            "CREATE INDEX IF NOT EXISTS idx_gate_b ON items(x)".to_owned(),
        ),
    ]);
    let mut scheduler =
        DeferredIndexScheduler::from_missing(missing, DeferredIndexPolicy::default(), boot);
    let pending = AtomicUsize::new(2);
    let interrupt = Arc::new(Mutex::new(InterruptState {
        closing: false,
        building_index: false,
        preemptible: false,
        preempted: false,
        handle: db.get_interrupt_handle(),
    }));

    for (idx, secs) in [10_u64, 20, 40, 60, 60].into_iter().enumerate() {
        should_interrupt.store(true, Ordering::Release);
        let irq = Arc::clone(&interrupt);
        let rx = &mut entered_rx;
        let tx = &resume_tx;
        let before = Instant::now();
        let (step, joined) = thread::scope(|scope| {
            let helper = scope.spawn(move || -> Result<(), mpsc::RecvTimeoutError> {
                rx.recv_timeout(Duration::from_secs(5))?;
                irq.lock().handle.interrupt();
                let _ = tx.send(());
                Ok(())
            });
            let step = scheduler.step_background(&db, &interrupt, &pending);
            (step, helper.join())
        });
        joined.map_err(|_| "interrupt helper panicked")??;
        assert!(!step?);
        assert_eq!(scheduler.interrupt_streak(), idx + 1);
        assert_eq!(scheduler.current_quiet_delay(), Duration::from_secs(secs));
        assert!(scheduler.compute_deadline() >= before + Duration::from_secs(secs));
        assert_eq!(pending.load(Ordering::Acquire), 2);
    }

    should_interrupt.store(false, Ordering::Release);
    assert!(scheduler.step_background(&db, &interrupt, &pending)?);
    assert_eq!(scheduler.interrupt_streak(), 0);
    assert_eq!(scheduler.current_quiet_delay(), Duration::from_secs(5));
    assert_eq!(pending.load(Ordering::Acquire), 1);

    assert!(scheduler.step_background(&db, &interrupt, &pending)?);
    assert_eq!(pending.load(Ordering::Acquire), 0);
    assert!(scheduler.next_deadline(&db, &pending).is_none());
    Ok(())
}

#[test]
fn writer_preempts_deferred_index_on_oltp_write_and_flushes_immediately()
-> Result<(), Box<dyn std::error::Error>> {
    use std::sync::atomic::AtomicBool;

    let tmp = TempDb::new("preempt-flush")?;
    let path = tmp.path();
    let mut db = Connection::open(&path)?;
    configure(&db)?;
    crate::migrations::apply(&mut db, true)?;
    let expected_total = crate::migrations::missing_covering_indexes(&db)?.len();
    assert!(expected_total >= 18);

    let pause_once = Arc::new(AtomicBool::new(true));
    let (started_tx, started_rx) = mpsc::channel::<String>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Mutex::new(release_rx);
    let policy = DeferredIndexPolicy {
        startup_delay: Duration::ZERO,
        write_quiet_delay: Duration::from_secs(10),
        on_step_start: Some(Arc::new(move |name| {
            if pause_once.swap(false, Ordering::AcqRel) {
                let _ = started_tx.send(name.to_owned());
                let _ = release_rx.lock().recv_timeout(Duration::from_secs(5));
            }
        })),
    };

    let writer = Writer::start(db, true, policy)?;
    let first_index = started_rx.recv_timeout(Duration::from_secs(5))?;

    let (job, write_rx) = pending(0, |tx| {
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS oltp_probe(id INTEGER PRIMARY KEY);
             INSERT INTO oltp_probe VALUES(7);",
        )?;
        Ok(7_i64)
    });
    writer.enqueue(VecDeque::from([job]))?;
    release_tx.send(())?;
    assert_eq!(write_rx.recv_timeout(Duration::from_secs(5))??, 7);

    assert_eq!(writer.deferred_indexes_remaining(), expected_total);
    let built_before_flush: bool = writer.submit({
        let name = first_index.clone();
        move |tx| {
            Ok(tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='index' AND name=?1)",
                [name],
                |r| r.get(0),
            )?)
        }
    })?;
    assert!(!built_before_flush);

    let t_flush = Instant::now();
    let built = writer.flush_deferred_indexes()?;
    assert!(t_flush.elapsed() < Duration::from_secs(5));
    assert_eq!(built, expected_total);
    assert_eq!(writer.deferred_indexes_remaining(), 0);
    assert_eq!(writer.flush_deferred_indexes()?, 0);

    let built_after_flush: bool = writer.submit(move |tx| {
        Ok(tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='index' AND name=?1)",
            [first_index],
            |r| r.get(0),
        )?)
    })?;
    assert!(built_after_flush);
    writer.shutdown()?;
    Ok(())
}

#[test]
fn failed_indexes_remain_pending_until_an_explicit_retry() -> Result<(), Box<dyn std::error::Error>>
{
    let db = Connection::open_in_memory()?;
    let missing = VecDeque::from([(
        "idx_retry".to_owned(),
        "CREATE INDEX idx_retry ON later(x)".to_owned(),
    )]);
    let mut scheduler = DeferredIndexScheduler::from_missing(
        missing,
        DeferredIndexPolicy::default(),
        Instant::now(),
    );
    let pending = AtomicUsize::new(1);
    let interrupt = Mutex::new(InterruptState {
        closing: false,
        building_index: false,
        preemptible: false,
        preempted: false,
        handle: db.get_interrupt_handle(),
    });
    assert!(
        scheduler
            .step_background(&db, &interrupt, &pending)
            .is_err()
    );
    assert_eq!(pending.load(Ordering::Acquire), 1);
    assert!(scheduler.next_deadline(&db, &pending).is_none());
    assert!(scheduler.flush_all(&db, &interrupt, &pending).is_err());
    db.execute_batch("CREATE TABLE later(x INTEGER)")?;
    assert_eq!(scheduler.flush_all(&db, &interrupt, &pending)?, 1);
    assert_eq!(pending.load(Ordering::Acquire), 0);
    Ok(())
}
