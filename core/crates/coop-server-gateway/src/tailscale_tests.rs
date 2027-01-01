use super::*;
use parking_lot::Mutex;
use serde_json::json;

type Test = Result<(), Box<dyn std::error::Error>>;

struct MockServe {
    port: u16,
    config: Mutex<Value>,
    dns: Mutex<String>,
    fail_install: bool,
    mutations: Mutex<Vec<&'static str>>,
}

impl MockServe {
    fn new() -> Self {
        Self {
            port: 49152 | rand::random::<u16>(),
            config: Mutex::new(json!({"Web":{"pc.tail.ts.net:8443":{"Handlers":{}}}})),
            dns: Mutex::new("pc.tail.ts.net".into()),
            fail_install: false,
            mutations: Mutex::default(),
        }
    }

    fn route(&self) -> Value {
        json!({"Handlers":{"/":{"Proxy":format!("http://127.0.0.1:{}",self.port)}}})
    }
}

impl TailscaleCommandRunner for MockServe {
    fn run<'a>(
        &'a self,
        args: &'a [&'a str],
        _: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<TailscaleCommandOutput, GatewayError>> + Send + 'a>>
    {
        Box::pin(async move {
            let mut status_code = 0;
            let stdout = match args {
                ["status", "--json"] => {
                    json!({"BackendState":"Running","Self":{"DNSName":*self.dns.lock()}})
                        .to_string()
                }
                ["serve", "status", "--json"] => self.config.lock().to_string(),
                ["serve", "--bg", "--https=443", target] => {
                    assert_eq!(*target, format!("http://127.0.0.1:{}", self.port));
                    self.mutations.lock().push("install");
                    if self.fail_install {
                        status_code = 1;
                    } else {
                        self.config.lock()["Web"]["pc.tail.ts.net:443"] = self.route();
                    }
                    String::new()
                }
                ["serve", "--https=443", "--set-path=/", "off"] => {
                    self.mutations.lock().push("off");
                    let removed = self.config.lock()["Web"]
                        .as_object_mut()
                        .and_then(|sites| sites.remove("pc.tail.ts.net:443"));
                    assert!(removed.is_some());
                    String::new()
                }
                _ => panic!("unexpected command {args:?}"),
            };
            Ok(TailscaleCommandOutput {
                status_code,
                stdout,
                stderr: String::new(),
            })
        })
    }
}

#[tokio::test]
async fn server_share_removes_only_its_new_root_mapping() -> Test {
    let mock = Arc::new(MockServe::new());
    let original = mock.config.lock().clone();
    let controller = TailscaleController::new(mock.clone());
    let (_, created) = controller.enable_tracked_serve(mock.port).await?;
    let (_, reused) = controller.enable_tracked_serve(mock.port).await?;
    assert!(reused.is_none());
    assert_eq!(*mock.mutations.lock(), ["install"]);
    controller
        .close_created_serve(created.ok_or("missing handle")?)
        .await?;
    assert_eq!(*mock.mutations.lock(), ["install", "off"]);
    assert_eq!(*mock.config.lock(), original);
    Ok(())
}

#[tokio::test]
async fn changed_ownership_or_unknown_status_prevents_cleanup() -> Test {
    for change in ["port", "handler", "funnel", "dns", "invalid", "removed"] {
        let mock = Arc::new(MockServe::new());
        let controller = TailscaleController::new(mock.clone());
        let (_, created) = controller.enable_tracked_serve(mock.port).await?;
        let changed = {
            let mut config = mock.config.lock();
            match change {
                "port" => {
                    config["Web"]["pc.tail.ts.net:443"]["Handlers"]["/"]["Proxy"] =
                        json!(format!("http://127.0.0.1:{}", mock.port ^ 1));
                }
                "handler" => config["Web"]["pc.tail.ts.net:443"]["Handlers"]["/x"] = json!({}),
                "funnel" => config["AllowFunnel"] = json!({"pc.tail.ts.net:443":true}),
                "dns" => *mock.dns.lock() = "other.tail.ts.net".into(),
                "invalid" => *config = json!([]),
                "removed" => *config = json!({}),
                _ => unreachable!(),
            }
            config.clone()
        };
        let result = controller
            .close_created_serve(created.ok_or("missing handle")?)
            .await;
        assert_eq!(result.is_err(), change == "invalid", "{change}");
        assert_eq!(*mock.mutations.lock(), ["install"], "{change}");
        assert_eq!(*mock.config.lock(), changed, "{change}");
    }
    Ok(())
}

#[tokio::test]
async fn failed_install_does_not_claim_the_route() {
    let mock = Arc::new(MockServe {
        fail_install: true,
        ..MockServe::new()
    });
    let original = mock.config.lock().clone();
    let controller = TailscaleController::new(mock.clone());
    assert!(controller.enable_tracked_serve(mock.port).await.is_err());
    assert_eq!(*mock.mutations.lock(), ["install"]);
    assert_eq!(*mock.config.lock(), original);
}
