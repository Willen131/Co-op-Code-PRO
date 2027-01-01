use super::*;

#[test]
fn wsl_preferences_round_trip_without_a_local_environment() -> Result<(), Box<dyn std::error::Error>>
{
    let home = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../.tmp")
        .join(format!("wsl-{:032x}", rand::random::<u128>()));
    let settings = home.join("userdata/desktop-settings.json");
    write_client_settings_atomic(
        &settings,
        &json!({"localEnvironmentEnabled":false,"mainWindowBounds":{"x":42}}),
    )?;
    let open = || LiveDesktopHostPort {
        home_dir: Some(home.clone()),
        remote_push: RemotePushController::with_runner(Arc::new(ForbiddenProbe)),
        ..Default::default()
    };
    open().invoke_host(SET_WSL_DISTRO_CHANNEL, &json!("Test VM"))?;
    open().invoke_host(SET_WSL_ONLY_CHANNEL, &json!(true))?;
    open().invoke_host(SET_WSL_BACKEND_ENABLED_CHANNEL, &json!(true))?;
    let current = open().invoke_host(GET_WSL_STATE_CHANNEL, &Value::Null)?;
    assert_eq!(
        current,
        json!({"available":false,"distros":[],"enabled":true,"wslOnly":true,"preflightError":null,"distro":"Test VM"})
    );
    let disabled = open().invoke_host(SET_WSL_BACKEND_ENABLED_CHANNEL, &json!(false))?;
    assert_eq!(disabled["wslOnly"], false);
    assert_eq!(
        open().invoke_host(SET_WSL_DISTRO_CHANNEL, &json!(".."))?["distro"],
        Value::Null
    );
    assert_eq!(
        read_client_settings_file(&settings)["mainWindowBounds"]["x"],
        42
    );
    write_client_settings_atomic(&settings, &json!({"localEnvironmentEnabled":true}))?;
    assert!(
        open()
            .invoke_host(SET_WSL_BACKEND_ENABLED_CHANNEL, &json!(true))
            .is_err()
    );
    assert!(read_client_settings_file(&settings)["wslBackendEnabled"].is_null());
    fs::remove_dir_all(home)?;
    Ok(())
}

struct ForbiddenProbe;
impl crate::remote_push::RemoteCommandRunner for ForbiddenProbe {
    fn run<'a>(
        &'a self,
        _: &'a str,
        _: &'a [String],
        _: Option<&'a [u8]>,
    ) -> crate::remote_push::BoxRemoteFuture<'a> {
        panic!("local environment disabled")
    }
}

#[test]
fn malformed_targets_do_not_fall_back_to_another_ssh_destination() {
    for target in [
        json!({"hostname":"remote","port":99999}),
        json!({"hostname":"remote","port":0}),
        json!({"hostname":"remote","port":"22"}),
        json!({"hostname":"remote","alias":"-obad"}),
        json!({"hostname":"remote","username":"other@user"}),
        json!({"host":"remote","identity_file":"untrusted"}),
    ] {
        assert!(unpack_ssh_target(ENSURE_SSH_ENVIRONMENT_CHANNEL, &target).is_err());
    }
}

struct ListProbe(Vec<u8>);
impl crate::remote_push::RemoteCommandRunner for ListProbe {
    fn run<'a>(
        &'a self,
        program: &'a str,
        args: &'a [String],
        stdin: Option<&'a [u8]>,
    ) -> crate::remote_push::BoxRemoteFuture<'a> {
        assert_eq!(program, "wsl.exe");
        assert_eq!(args, ["--list", "--verbose"]);
        assert!(stdin.is_none());
        Box::pin(async move {
            Ok(crate::remote_push::RemoteCommandOutput {
                exit_code: 0,
                stdout: self.0.clone(),
                stderr: vec![],
            })
        })
    }
}

#[tokio::test]
async fn wsl_probe_handles_console_encodings_and_rejects_unknown_versions()
-> Result<(), Box<dyn std::error::Error>> {
    let text = "  NAME             STATE      VERSION\r\n* Test VM          Running       2\r\n  Legacy           Stopped       1\r\n  Other            Stopped       9\r\n";
    for data in [
        text.as_bytes().to_vec(),
        text.encode_utf16().flat_map(u16::to_le_bytes).collect(),
        [0xfeff]
            .into_iter()
            .chain(text.encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect(),
    ] {
        let distros = RemotePushController::with_runner(Arc::new(ListProbe(data)))
            .list_wsl_distros()
            .await?;
        assert_eq!(distros.len(), 2);
        assert!(distros[0].is_default);
        assert_eq!(distros[0].name, "Test VM");
        assert_eq!(distros[1].version, 1);
    }
    Ok(())
}

#[tokio::test]
async fn ssh_http_rejects_non_loopback_and_credential_urls() {
    for url in [
        "http://outside.invalid/",
        "http://127.0.0.1@outside.invalid/",
        "http://bad@127.0.0.1/",
        "file:///",
        "http://127.0.0.1/?bad",
    ] {
        assert!(
            http::request(
                FETCH_SSH_ENVIRONMENT_DESCRIPTOR_CHANNEL,
                &json!({"httpBaseUrl":url})
            )
            .await
            .is_err()
        );
    }
}

#[cfg(windows)]
const FIXTURE: &str = r###"
use std::{env,fs::OpenOptions,net::TcpListener,io::{self,Read,Write,BufReader,BufRead}};
fn main(){
    let channel=env::var("COOP_CODE_SSH_ASKPASS_CHANNEL").unwrap();
    let mut pipe=OpenOptions::new().read(true).write(true).open(format!(r"\\.\pipe\coop-askpass-{}",&channel[..32])).unwrap();
    pipe.write_all(&channel.as_bytes()[32..]).unwrap();
    let mut n=[0u8;4];
    pipe.read_exact(&mut n).unwrap();
    assert_eq!(u32::from_le_bytes(n),32);
    let mut secret=[0u8;32];
    pipe.read_exact(&mut secret).unwrap();
    assert!(secret.iter().all(|b|b.is_ascii_hexdigit()));
    secret.fill(0);
    drop(pipe);
    let args=env::args().collect::<Vec<_>>();
    assert!(args.contains(&"test@fixture".to_string()));
    assert!(args.windows(2).any(|p|p==["-p","2222"]));
    let forward=&args[args.iter().position(|a|a=="-L").unwrap()+1];
    let addr=forward.strip_suffix(":127.0.0.1:3773").or_else(||forward.strip_suffix(":127.0.0.1:8181")).unwrap();
    assert!(addr.starts_with("127.0.0.1:"));
    let listener=TcpListener::bind(addr).unwrap();
    std::thread::spawn(move||{
        for conn in listener.incoming(){
            let mut s=conn.unwrap();
            let mut input=BufReader::new(&s);
            let mut method=String::new();
            input.read_line(&mut method).unwrap();
            let mut auth=false;
            let mut len=0usize;
            loop{
                let mut line=String::new();
                if input.read_line(&mut line).unwrap()==0 || line.trim().is_empty(){break;}
                let line=line.to_ascii_lowercase();
                if line.starts_with("authorization: bearer "){auth=true;}
                if let Some(size)=line.strip_prefix("content-length: "){len=size.trim().parse().unwrap();}
            }
            let mut body=vec![0u8;len];
            input.read_exact(&mut body).unwrap();
            let doc=if method.starts_with("GET /.well-known/coop/environment "){r#"{"environmentId":"isolated"}"#}
            else if method.starts_with("POST /oauth/token ") && String::from_utf8_lossy(&body).contains("subject_token="){r#"{"access_token":"fixture"}"#}
            else if method.starts_with("GET /api/auth/session ") && auth{r#"{"authenticated":true}"#}
            else{panic!()};
            write!(s,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",doc.len(),doc).unwrap();
        }
    });
    println!("coop-ssh-ready");
    for line in io::stdin().lock().lines(){
        if line.unwrap()=="pair"{println!("{}",r#"{"credential":"synthetic"}"#);}
    }
}
"###;

#[cfg(windows)]
#[tokio::test]
async fn ssh_pipe_forward_reuse_http_exchange_and_disconnect()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir()
        .join(format!("ssh-{:032x}", rand::random::<u128>()));
    fs::create_dir(&dir)?;
    fs::write(dir.join("ssh.rs"), FIXTURE)?;
    let exe = dir.join("fixture.exe");
    let mut compiler = coop_process_guard::silent_command(
        std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()),
    );
    assert!(
        compiler
            .current_dir(&dir)
            .args(["--edition=2024", "ssh.rs", "-o", "fixture.exe"])
            .status()?
            .success()
    );
    let host = LiveDesktopHostPort::default();
    let (tx, mut rx) = mpsc::channel(64);
    *host.outbound_tx.lock() = Some(tx);
    let payload = json!({"target":{"alias":"fixture","hostname":"test.invalid","username":"test","port":2222},"options":{"issuePairingToken":true}});
    let open = host.tunnel(&exe, ENSURE_SSH_ENVIRONMENT_CHANNEL, &payload);
    let prompt = async {
        let ask = rx.recv().await.ok_or("missing prompt")?;
        assert_eq!(ask.channel, SSH_PASSWORD_PROMPT_CHANNEL);
        assert_eq!(ask.payload["destination"], "fixture");
        let id = &ask.payload["requestId"];
        let reply = json!({"requestId":id,"password":format!("{:032x}",rand::random::<u128>())});
        host.invoke_host(RESOLVE_SSH_PASSWORD_PROMPT_CHANNEL, &reply)?;
        assert!(
            host.invoke_host(RESOLVE_SSH_PASSWORD_PROMPT_CHANNEL, &reply)
                .is_err()
        );
        let done = rx.recv().await.ok_or("missing settled event")?;
        assert_eq!(done.channel, SSH_PASSWORD_PROMPT_SETTLED_CHANNEL);
        assert_eq!(done.payload, *id);
        Ok::<_, Box<dyn std::error::Error>>(())
    };
    let (opened, resolved) = timeout(Duration::from_secs(12), async {
        tokio::join!(open, prompt)
    })
    .await?;
    resolved?;
    let opened = opened?;
    let base = &opened["httpBaseUrl"];
    let doc = http::request(
        FETCH_SSH_ENVIRONMENT_DESCRIPTOR_CHANNEL,
        &json!({"httpBaseUrl":base}),
    )
    .await?;
    assert_eq!(doc["environmentId"], "isolated");
    let auth = http::request(
        BOOTSTRAP_SSH_BEARER_SESSION_CHANNEL,
        &json!({"httpBaseUrl":base,"credential":opened["pairingToken"]}),
    )
    .await?;
    let session = http::request(
        FETCH_SSH_SESSION_STATE_CHANNEL,
        &json!({"httpBaseUrl":base,"bearerToken":auth["access_token"]}),
    )
    .await?;
    assert_eq!(session["authenticated"], true);
    let reused = host
        .tunnel(&exe, ENSURE_SSH_ENVIRONMENT_CHANNEL, &payload)
        .await?;
    assert_eq!(reused["httpBaseUrl"], *base);
    let input=json!({"environmentId":"isolated","remotePort":8181});
    let (forward,answer)=timeout(Duration::from_secs(12),async {
        tokio::join!(host.tunnel(&exe,PORT_FORWARD_START_CHANNEL,&input),async {
            let prompt=rx.recv().await.ok_or("no forwarding prompt")?;
            assert_eq!(prompt.channel,SSH_PASSWORD_PROMPT_CHANNEL);
            // Listing forwards must not block while Tunnel::open awaits interactive credentials.
            assert_eq!(host.tunnel(&exe,PORT_FORWARD_LIST_CHANNEL,&Value::Null).await?,json!([]));
            host.invoke_host(RESOLVE_SSH_PASSWORD_PROMPT_CHANNEL,&json!({"requestId":prompt.payload["requestId"],"password":format!("{:032x}",rand::random::<u128>())}))?;
            Ok::<_,Box<dyn std::error::Error>>(())
        })
    }).await?;
    answer?;
    let forward=forward?;
    assert_eq!(forward["remotePort"],8181);
    assert_eq!(host.tunnel(&exe,PORT_FORWARD_START_CHANNEL,&input).await?,forward);
    assert_eq!(host.tunnel(&exe,PORT_FORWARD_LIST_CHANNEL,&Value::Null).await?,json!([forward]));
    host.tunnel(&exe,PORT_FORWARD_STOP_CHANNEL,&input).await?;
    assert_eq!(host.tunnel(&exe,PORT_FORWARD_LIST_CHANNEL,&Value::Null).await?,json!([]));
    while rx.try_recv().is_ok() {}
    host.tunnel(&exe, DISCONNECT_SSH_ENVIRONMENT_CHANNEL, &payload["target"])
        .await?;
    assert!(
        http::request(
            FETCH_SSH_ENVIRONMENT_DESCRIPTOR_CHANNEL,
            &json!({"httpBaseUrl":base})
        )
        .await
        .is_err()
    );
    let cancel = async {
        let event = rx.recv().await.ok_or("missing cancellation prompt")?;
        host.invoke_host(
            RESOLVE_SSH_PASSWORD_PROMPT_CHANNEL,
            &json!({"requestId":event.payload["requestId"],"password":null}),
        )?;
        Ok::<_, Box<dyn std::error::Error>>(())
    };
    let (cancelled, result) = timeout(Duration::from_secs(12), async {
        tokio::join!(
            host.tunnel(&exe, ENSURE_SSH_ENVIRONMENT_CHANNEL, &payload),
            cancel
        )
    })
    .await?;
    result?;
    assert!(matches!(cancelled,Err(v) if v==SSH_PASSWORD_PROMPT_CANCELLED_RESULT));
    fs::remove_dir_all(dir)?;
    Ok(())
}
