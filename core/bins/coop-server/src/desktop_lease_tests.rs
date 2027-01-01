use super::*;
use tokio::net::windows::named_pipe::ClientOptions;

type Test = Result<(), Box<dyn std::error::Error>>;

fn options() -> Result<(ServeOptions, BootstrapEnvelope), Box<dyn std::error::Error>> {
    let home = std::env::temp_dir().join(format!(
        "coop-orphan-{}",
        coop_server_gateway::auth::random_hex(5)
    ));
    let CliCommand::Serve(opts) = parse_args(&[
        "serve",
        "--mode",
        "desktop",
        "--home-dir",
        &home.to_string_lossy(),
    ])
    .map_err(io::Error::other)?
    else {
        return Err("expected serve".into());
    };
    let env = BootstrapEnvelope::parse_ndjson_line(
        &serde_json::json!({
            "mode":"desktop","port":0,"host":"127.0.0.1",
            "desktopBootstrapToken":"test", "desktopReadinessSecret":"bb".repeat(32),
            "desktopLease":"aa".repeat(32)
        })
        .to_string(),
    )
    .map_err(io::Error::other)?;
    Ok((opts, env))
}

#[tokio::test]
async fn lease_rejects_unauthenticated_quit_and_can_be_reacquired() -> Test {
    let (opts, mut env) = options()?;
    let mut lease = Lease::prepare(Some(&env), &opts)?.ok_or("missing lease")?;
    let path = format!(r"\\.\pipe\coop-desktop-lease-{}", std::process::id());
    let mut bad = ClientOptions::new().open(&path)?;
    let rejected = async {
        bad.write_all(&[b'Q'; 65]).await?;
        assert!(bad.read_u8().await.is_err());
        Ok::<_, io::Error>(())
    };
    tokio::select! {
        () = lease.accept() => return Err("unauthorized host admitted".into()),
        res = timeout(Duration::from_secs(5), rejected) => res??,
    }
    drop(bad);
    let mut client = ClientOptions::new().open(&path)?;
    let hello = async {
        client.write_all("aa".repeat(32).as_bytes()).await?;
        assert_eq!(client.read_u8().await?, b'A');
        Ok::<_, io::Error>(())
    };
    let (_, res) = tokio::join!(lease.accept(), hello);
    res?;
    drop(client);
    assert!(lease.pipe.read_u8().await.is_err());
    lease.pipe.disconnect()?;
    // Windows requires ConnectNamedPipe after DisconnectNamedPipe before
    // another client can open the single instance.
    let reconnect = async {
        let mut client = ClientOptions::new().open(path)?;
        client.write_all(&[b'a'; 64]).await?;
        assert_eq!(client.read_u8().await?, b'A');
        Ok::<_, io::Error>(client)
    };
    let (_, res) = tokio::join!(biased; lease.accept(), reconnect);
    let mut client = res?;
    client.write_all(b"Q").await?;
    assert_eq!(lease.pipe.read_u8().await?, b'Q');
    env.desktop_lease = Some("broken".into());
    assert!(Lease::prepare(Some(&env), &opts).is_err());
    assert!(Lease::prepare(None, &opts)?.is_none());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn orphan_grace_restarts_after_last_client_and_never_expires_during_a_run() -> Test {
    let (opts, env) = options()?;
    let home = opts.home_dir.clone();
    let db = db_path_for(&home);
    ensure_parent_dir(&db)?;
    let sqlite = Arc::new(SqliteKernel::open(&db)?);
    let recovery = coop_server_runtime::EventSink::prepare_boot_recovery(&sqlite)?;
    recovery.run_deferred_sweep_now()?;
    let secrets = Arc::new(ServerSecretStore::new(secrets_dir_for(&home))?);
    let pool = PtySessionPool::default();
    let (_, gateway, shell) = build_gateway_state(
        &opts,
        Some(&env),
        4157,
        Arc::clone(&sqlite),
        secrets,
        pool.clone(),
    )?;
    let (tx, clients) = watch::channel(0);
    let activity = Activity {
        shell,
        pool,
        clients,
        recovery,
    };
    assert!(activity.idle());
    let mut orphan = Box::pin(activity.orphaned());
    assert!(timeout(ORPHAN_GRACE / 2, &mut orphan).await.is_err());
    tx.send_replace(1);
    assert!(timeout(ORPHAN_GRACE * 4, &mut orphan).await.is_err());
    assert!(activity.work_finished());
    let writer = rusqlite::Connection::open(&db)?;
    writer.execute(
        "INSERT INTO orchestration_v2_projection_runs
        (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
        VALUES ('r','t',1,'codex','waiting','now','{}')",
        [],
    )?;
    tx.send_replace(0);
    assert!(!activity.idle());
    assert!(timeout(ORPHAN_GRACE * 4, &mut orphan).await.is_err());
    writer.execute(
        "UPDATE orchestration_v2_projection_runs SET status='queued'",
        [],
    )?;
    assert!(!activity.work_finished());
    assert!(!activity.idle());
    check_tray_commands(&activity, &writer).await?;
    writer.execute(
        "UPDATE orchestration_v2_projection_runs SET status='completed'",
        [],
    )?;
    tokio::time::resume();
    check_renderer_disconnect(&activity, &tx, &writer).await?;
    check_idle_handoff(&activity, &tx, &writer).await?;
    tokio::time::pause();
    tx.send_replace(1);
    assert!(timeout(ORPHAN_GRACE * 2, &mut orphan).await.is_err());
    tx.send_replace(0);
    assert!(
        timeout(ORPHAN_GRACE - Duration::from_secs(1), &mut orphan)
            .await
            .is_err()
    );
    timeout(Duration::from_secs(2), &mut orphan).await?;
    drop(orphan);
    check_terminal_grace(&activity, &gateway).await?;
    drop(writer);
    drop(activity);
    drop(gateway);
    sqlite.shutdown()?;
    drop(sqlite);
    let _ = std::fs::remove_dir_all(home);
    Ok(())
}

async fn check_renderer_disconnect(
    activity: &Activity,
    clients: &watch::Sender<usize>,
    writer: &rusqlite::Connection,
) -> Test {
    for queued in [false, true] {
        clients.send_replace(2);
        let mut drain = Box::pin(activity.renderer_disconnected());
        assert!(
            timeout(Duration::from_millis(10), &mut drain)
                .await
                .is_err()
        );
        clients.send_replace(1);
        assert!(
            timeout(Duration::from_millis(10), &mut drain)
                .await
                .is_err()
        );
        if queued {
            assert_eq!(
                writer.execute(
                    "UPDATE orchestration_v2_projection_runs SET status='queued'",
                    [],
                )?,
                1
            );
        }
        clients.send_replace(0);
        assert_eq!(drain.await, !queued);
        assert_eq!(
            writer.execute(
                "UPDATE orchestration_v2_projection_runs SET status='completed'",
                [],
            )?,
            1
        );
    }
    Ok(())
}

async fn check_idle_handoff(
    activity: &Activity,
    clients: &watch::Sender<usize>,
    writer: &rusqlite::Connection,
) -> Test {
    for scenario in ["remote", "transient", "queued", "timeout", "extra", "idle"] {
        let name = format!(
            r"\\.\pipe\coop-handoff-{}",
            coop_server_gateway::auth::random_hex(12)
        );
        let mut pipe = ServerOptions::new()
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .create(&name)?;
        let mut client = ClientOptions::new().open(&name)?;
        pipe.connect().await?;
        let mut held = None;
        let caller = async {
            if scenario == "remote" {
                client.write_u8(b'S').await?;
                assert_eq!(client.read_u8().await?, b'I');
                clients.send_replace(1);
                client.write_u8(b'X').await?;
                assert_eq!(client.read_u8().await?, b'B');
                client.write_u8(b'U').await?;
                return Test::Ok(());
            }
            client.write_u8(b'U').await?;
            assert_eq!(client.read_u8().await?, b'D');
            match scenario {
                "transient" => {
                    clients.send_replace(1);
                    clients.send_replace(0);
                }
                "queued" => {
                    writer.execute(
                        "UPDATE orchestration_v2_projection_runs SET status='queued'",
                        [],
                    )?;
                }
                "timeout" => {
                    tokio::time::pause();
                    tokio::time::advance(Duration::from_secs(3)).await;
                    held = Some(client);
                    return Test::Ok(());
                }
                "extra" => client.write_u8(b'S').await?,
                _ => {}
            }
            drop(client);
            Test::Ok(())
        };
        let (stopped, result) = tokio::join!(serve_host(&mut pipe, activity), caller);
        result?;
        if held.is_some() {
            tokio::time::resume();
        }
        assert_eq!(stopped, scenario == "idle", "{scenario}");
        clients.send_replace(0);
        writer.execute(
            "UPDATE orchestration_v2_projection_runs SET status='completed'",
            [],
        )?;
    }
    Ok(())
}

async fn check_terminal_grace(activity: &Activity, gateway: &GatewayState) -> Test {
    let session = gateway
        .auth
        .ensure_desktop_bootstrap_session(coop_server_gateway::unix_now_secs())?;
    let rpc = |method, payload| {
        gateway
            .ws_rpc
            .dispatcher
            .dispatch(method, payload, &session)
    };
    let config = serde_json::json!({
        "threadId":"t", "terminalId":"shell", "shell":"cmd.exe", "cwd":std::env::temp_dir()
    });
    let mut orphan = Box::pin(activity.orphaned());
    assert!(timeout(ORPHAN_GRACE / 2, &mut orphan).await.is_err());

    // Both transitions happen between polls without a client metadata subscription.
    rpc("terminal.open", config.clone()).await?;
    assert!(!activity.idle());
    rpc("terminal.close", config.clone()).await?;
    assert!(activity.idle());
    let almost = ORPHAN_GRACE - Duration::from_secs(1);
    assert!(timeout(almost, &mut orphan).await.is_err());

    rpc("terminal.open", config).await?;
    assert!(timeout(ORPHAN_GRACE * 2, &mut orphan).await.is_err());
    // Let the real shell reach EOF before advancing the virtual grace clock.
    let mut metadata = activity
        .shell
        .subscribe_terminal_metadata()
        .ok_or("missing terminal relay")?;
    assert_eq!(activity.pool.active_count(), 1);
    tokio::time::resume();
    rpc(
        "terminal.write",
        serde_json::json!({"threadId":"t", "terminalId":"shell", "data":"exit\r"}),
    )
    .await?;
    let event = timeout(Duration::from_secs(10), metadata.recv()).await??;
    assert_eq!(event["terminal"]["status"], "exited");
    assert_eq!(activity.pool.active_count(), 0);
    tokio::time::pause();
    assert_eq!(activity.pool.session_count(), 1);
    assert!(activity.idle());
    assert!(timeout(almost, &mut orphan).await.is_err());
    timeout(Duration::from_secs(2), &mut orphan).await?;
    assert!(activity.pool.shutdown_all());
    Ok(())
}

async fn check_tray_commands(activity: &Activity, writer: &rusqlite::Connection) -> Test {
    let name = format!(
        r"\\.\pipe\coop-tray-{}",
        coop_server_gateway::auth::random_hex(12)
    );
    let mut pipe = ServerOptions::new()
        .first_pipe_instance(true)
        .reject_remote_clients(true)
        .create(&name)?;
    let mut client = ClientOptions::new().open(&name)?;
    pipe.connect().await?;
    let caller = async {
        // A cancelled quit leaves the lease active and can be checked again.
        client.write_u8(b'S').await?;
        assert_eq!(client.read_u8().await?, b'B');
        writer.execute(
            "UPDATE orchestration_v2_projection_runs SET status='completed'",
            [],
        )?;
        client.write_u8(b'S').await?;
        assert_eq!(client.read_u8().await?, b'I');
        writer.execute(
            "UPDATE orchestration_v2_projection_runs SET status='queued'",
            [],
        )?;
        client.write_u8(b'X').await?;
        assert_eq!(client.read_u8().await?, b'B');
        client.write_u8(b'U').await?;
        Test::Ok(())
    };
    let (stopped, result) = tokio::join!(serve_host(&mut pipe, activity), caller);
    result?;
    assert!(!stopped, "a new queued run must block an upgrade");
    Ok(())
}
