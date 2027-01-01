use super::*;

fn entry() -> Value {
    json!({
        "selector":"button[data-testid=\"save\"] >>> div:nth-of-type(2)", "tagName":"button",
        "text":"Save & Exit", "rect":{"x":-1,"y":0,"width":70.5,"height":20,"extra":"LEAK"},
        "url":"https://frame.example/view?key=LEAK#LEAK","title":"Frame",
        "htmlPreview":"<button onclick='LEAK()' value='LEAK'>Save & Exit</button>",
        "styles":"color: rgb(0, 1, 2);\nwidth: 10px; content: LEAK; --private: LEAK;cursor: URL(LEAK)",
        "componentName":"SaveButton", "source":{"functionName":"Save","fileName":"C:\\Users\\LEAK\\src\\Button.tsx?x=LEAK","lineNumber":7,"columnNumber":2,"data":"LEAK"},
        "stack":[{"fileName":"webpack:///src/Page.tsx#LEAK", "functionName":"Page"}],
        "id":"LEAK"
    })
}

#[test]
fn builds_only_trusted_annotation_fields() -> Result<(), &'static str> {
    let raw = json!({"elements":[entry(), entry()],"url":"https://user:LEAK@site.test:42/path?token=LEAK#LEAK","title":"Page",
        "id":"LEAK","screenshot":{"dataUrl":"LEAK"},"submission":"send","comment":"LEAK","includeDiagnostics":true});
    let result = submission(&raw, "host", "now")?;
    assert!(!result.to_string().contains("LEAK"));
    assert_eq!(result["submission"], "attach");
    let a = &result["annotation"];
    assert_eq!(a["id"], "host");
    assert_eq!(a["createdAt"], "now");
    assert_eq!(a["pageUrl"], "https://site.test:42/path");
    assert_eq!(a["pageTitle"], "Page");
    assert_eq!(a["comment"], "");
    assert_eq!(a["screenshot"], Value::Null);
    assert!(a.get("includeDiagnostics").is_none());
    for key in ["regions", "strokes", "styleChanges"] {
        assert_eq!(a[key], json!([]));
    }
    let targets = a["elements"].as_array().ok_or("missing elements")?;
    assert_eq!(targets.len(), 2);
    assert_ne!(targets[0]["id"], targets[1]["id"]);
    assert_eq!(
        targets[0]["rect"],
        json!({"x":-1,"y":0,"width":70.5,"height":20})
    );
    let e = &targets[0]["element"];
    assert_eq!(e["selector"], entry()["selector"]);
    assert_eq!(e["pageUrl"], "https://frame.example/view");
    assert_eq!(e["componentName"], "SaveButton");
    assert_eq!(
        e["source"],
        json!({"functionName":"Save","fileName":"src/Button.tsx","lineNumber":7,"columnNumber":2})
    );
    assert_eq!(e["stack"][0]["fileName"], "src/Page.tsx");
    assert_eq!(e["htmlPreview"], "<button>Save &amp; Exit</button>");
    assert_eq!(e["styles"], "color: rgb(0, 1, 2); width: 10px;");
    assert_eq!(e["pickedAt"], "now");
    Ok(())
}

#[test]
fn drops_forms_credentials_and_oversized_diagnostics() -> Result<(), &'static str> {
    for tag in ["input", "textarea", "select", "div"] {
        let mut e = entry();
        e["text"] = json!("LEAK");
        e["tagName"] = json!(tag);
        e["htmlPreview"] = json!("<div contenteditable>LEAK</div>");
        e["selector"] = json!("input[value='LEAK']");
        e["url"] = json!("data:text/plain,LEAK");
        e["title"] = json!("Bearer LEAK");
        e["componentName"] = json!("LEAK".repeat(4096));
        e["stack"] = json!(vec![json!({"functionName":"App","lineNumber":-1}); 100]);
        e["source"] = json!({"fileName":"../../src/../LEAK.ts","functionName":"api_key=LEAK"});
        let result = submission(
            &json!({"elements":[e],"url":"file:///LEAK","title":"password: LEAK"}),
            "id",
            "now",
        )?;
        assert!(!result.to_string().contains("LEAK"));
        let e = &result["annotation"]["elements"][0]["element"];
        assert_eq!(e["pageUrl"], "");
        assert!(e["selector"].is_null() && e["source"].is_null());
        assert_eq!(e["stack"].as_array().ok_or("stack")?.len(), 16);
        assert!(e["stack"][0]["lineNumber"].is_null());
    }
    Ok(())
}

#[test]
fn preserves_and_escapes_legitimate_symbols_in_annotation_text() -> Result<(), &'static str> {
    let mut e = entry();
    e["text"] = json!("Need help? a < b & c > d = 0\n  @team");
    e["htmlPreview"] = json!("<button>Need help?</button>");
    e["title"] = json!("Docs > FAQ? a = b");
    let result = submission(
        &json!({"elements":[e],"url":"https://site.test/help","title":"Help? Docs > Guide"}),
        "id",
        "now",
    )?;
    assert_eq!(result["annotation"]["pageTitle"], "Help? Docs > Guide");
    let item = &result["annotation"]["elements"][0]["element"];
    assert_eq!(item["pageTitle"], "Docs > FAQ? a = b");
    assert_eq!(
        item["htmlPreview"],
        "<button>Need help? a &lt; b &amp; c &gt; d = 0 @team</button>"
    );

    let mut hostile = entry();
    hostile["text"] = json!("<script>alert(1)</script>");
    hostile["htmlPreview"] = json!("<button>safe</button>");
    let escaped = submission(
        &json!({"elements":[hostile],"url":"https://site.test/"}),
        "id",
        "now",
    )?;
    assert_eq!(
        escaped["annotation"]["elements"][0]["element"]["htmlPreview"],
        "<button>&lt;script&gt;alert(1)&lt;/script&gt;</button>"
    );

    let mut leaked = entry();
    leaked["text"] = json!("password=LEAK");
    leaked["htmlPreview"] = json!("<button>x</button>");
    let dropped = submission(
        &json!({"elements":[leaked],"url":"https://site.test/"}),
        "id",
        "now",
    )?;
    assert!(!dropped.to_string().contains("LEAK"));
    assert_eq!(
        dropped["annotation"]["elements"][0]["element"]["htmlPreview"],
        "<button></button>"
    );
    Ok(())
}

#[test]
fn only_explicit_null_is_a_valid_cancellation() {
    assert_eq!(submission(&Value::Null, "a", "b"), Ok(Value::Null));
    for raw in [
        json!({}),
        json!({"elements":[]}),
        json!({"elements":[{}]}),
        json!({"elements":vec![entry();21]}),
    ] {
        assert!(submission(&raw, "a", "b").is_err());
    }
    for width in [json!(-1), json!(1e30), json!("10"), Value::Null] {
        let mut e = entry();
        e["rect"]["width"] = width;
        assert!(submission(&json!({"elements":[e]}), "a", "b").is_err());
    }
    assert!(value(json!({"exceptionDetails":{},"result":{"value":null}})).is_err());
    assert!(value(json!({"result":{"type":"undefined"}})).is_err());
    assert!(value(json!([])).is_err());
}

const TEST_CONTEXT_ID: i64 = 17;

fn start(method: &str, p: Value) -> Reply {
    match method {
        "Page.getFrameTree" => Ok(json!({"frameTree":{"frame":{"id":"main-frame"}}})),
        "Page.createIsolatedWorld" => {
            assert_eq!(p["frameId"], "main-frame");
            assert_eq!(p["worldName"], WORLD);
            Ok(json!({"executionContextId": TEST_CONTEXT_ID}))
        }
        "Runtime.evaluate" => {
            assert_eq!(p["expression"], PICK.as_str());
            assert_eq!(p["awaitPromise"], false);
            assert_eq!(p["contextId"], TEST_CONTEXT_ID);
            Ok(json!({"result":{"subtype":"promise","objectId":"handle"}}))
        }
        _ => Err("unexpected start method"),
    }
}

#[test]
fn isolated_world_creation_failure_never_falls_back_to_main_world() {
    let mut slot = Slot::default();
    let mut evaluated = false;
    let res = slot.start(1, |method, _| match method {
        "Page.getFrameTree" => Ok(json!({"frameTree":{"frame":{"id":"main-frame"}}})),
        "Page.createIsolatedWorld" => Err("isolated world denied"),
        "Runtime.evaluate" => {
            evaluated = true;
            Ok(json!({}))
        }
        _ => Err("unexpected method"),
    });
    assert!(res.is_err());
    assert!(!evaluated);
    assert!(slot.delay().is_none());
}

#[test]
fn pending_does_not_block_cancel_and_releases_once() {
    let mut slot = Slot::default();
    assert!(slot.delay().is_none());
    assert!(slot.start(1, start).is_ok());
    assert_eq!(slot.start(2, start), Err((2, "Picker already active")));
    assert!(slot.check(|_|false, |method,p| {
        assert_eq!(method,"Runtime.getProperties");
        assert_eq!(p["objectId"],"handle");
        Ok(json!({"internalProperties":[{"name":"[[PromiseState]]","value":{"value":"pending"}}]}))
    }).is_none());
    let mut calls = vec![];
    let reply = slot.check(
        |_| true,
        |m, p| {
            calls.push(m.to_string());
            if m == "Runtime.evaluate" {
                assert_eq!(p, evaluate(TEST_CONTEXT_ID, true));
            }
            Err("navigation destroyed context")
        },
    );
    assert_eq!(reply, Some((1, Ok(Value::Null))));
    assert_eq!(calls, ["Runtime.evaluate", "Runtime.releaseObjectGroup"]);
    assert!(slot.delay().is_none());
    assert!(slot.check(|_| true, start).is_none());
}

#[test]
fn timeout_and_failed_start_release_handles_and_restore_idle() -> Result<(), &'static str> {
    let mut slot = Slot::default();
    let mut released = 0;
    let mut calls = |method: &str, params: Value| match method {
        "Page.getFrameTree" => Ok(json!({"frameTree":{"frame":{"id":"main-frame"}}})),
        "Page.createIsolatedWorld" => Ok(json!({"executionContextId": TEST_CONTEXT_ID})),
        "Runtime.releaseObjectGroup" => {
            assert_eq!(params["objectGroup"], GROUP);
            released += 1;
            Ok(json!({}))
        }
        "Runtime.evaluate" => {
            assert_eq!(params["contextId"], TEST_CONTEXT_ID);
            Ok(json!({"result":{"value":{"submission":"send"}}}))
        }
        _ => Err("unexpected call"),
    };
    assert!(slot.start(1, &mut calls).is_err());
    assert!(slot.delay().is_none());
    slot.start(2, start).map_err(|(_, e)| e)?;
    slot.0.as_mut().ok_or("missing request")?.0.deadline = Instant::now();
    assert_eq!(
        slot.check(|_| false, &mut calls),
        Some((2, Ok(Value::Null)))
    );
    assert_eq!(released, 2);
    assert!(slot.delay().is_none());
    Ok(())
}

#[test]
fn only_await_a_fulfilled_promise_and_fail_closed_on_context_loss() {
    for state in ["fulfilled", "rejected", "missing"] {
        let mut slot = Slot::default();
        assert!(slot.start(7, start).is_ok());
        let reply = slot.check(
            |_| false,
            |m, p| match m {
                "Runtime.getProperties" => Ok(json!({
                    "internalProperties":[{"name":"[[PromiseState]]","value":{"value":state}}]
                })),
                "Runtime.awaitPromise" => {
                    assert_eq!(state, "fulfilled");
                    assert_eq!(p["promiseObjectId"], "handle");
                    Ok(json!({"result":{"value":123}}))
                }
                "Runtime.evaluate" | "Runtime.releaseObjectGroup" => Ok(json!({})),
                _ => Err("unexpected call"),
            },
        );
        if state == "fulfilled" {
            assert_eq!(reply, Some((7, Ok(json!(123)))));
        } else {
            assert!(matches!(reply, Some((7, Err(_)))));
        }
        assert!(slot.delay().is_none());
    }
}

#[test]
fn chromium_pipe_handles_input_and_cancellation_during_picker()
-> Result<(), Box<dyn std::error::Error>> {
    let profile = std::env::temp_dir().join(format!("picker-{}", std::process::id()));
    std::fs::create_dir(&profile)?;
    let mut browser = coop_process_guard::BrowserPipe::launch(&profile, 800, 600)?;
    browser.call("Page.enable", json!({}))?;
    browser.call("Runtime.evaluate",json!({"expression":r#"
        const csp = document.createElement('meta');
        csp.httpEquiv = 'Content-Security-Policy';
        csp.content = "style-src 'none'";
        document.head.append(csp);
        document.body.innerHTML = '<button id="save" data-component="SaveButton" data-source="/home/LEAK/src/Save.tsx:7:1" data-key="LEAK">Save &amp; &lt;Go?&gt;</button>';
        const btn = document.querySelector('#save');
        btn.style.position = 'fixed';
        btn.style.left = '100px';
        btn.style.top = '100px';
        btn.style.width = '200px';
        btn.style.height = '100px';
        // Main-world forgery attempt must not interfere with the isolated-world picker.
        globalThis.cancelCoopPicker = () => { throw new Error('forged'); };
        Array.prototype.map = () => [{
            selector: '#forged', text: "LEAK", componentName: "Forged",
            stack: [], source: null, submission: "send"
        }];
        HTMLElement.prototype.showPopover = () => { throw new DOMException('blocked', 'InvalidStateError'); };
    "#}))?;
    let mut slot = Slot::default();
    for cancel in [true, false] {
        slot.start(1, |m, p| browser.call(m, p).map_err(|_| "start"))
            .map_err(|(_, e)| e)?;
        assert!(
            slot.check(|_| false, |m, p| browser.call(m, p).map_err(|_| "get"))
                .is_none()
        );
        if !cancel {
            for (kind, buttons) in [("mousePressed", 1), ("mouseReleased", 0)] {
                browser.call("Input.dispatchMouseEvent",json!({"type":kind,"x":150,"y":130,"button":"left","buttons":buttons,"clickCount":1}))?;
            }
        }
        let started = Instant::now();
        let raw = loop {
            if let Some((_, r)) =
                slot.check(|_| cancel, |m, p| browser.call(m, p).map_err(|_| "check"))
            {
                break r?;
            }
            if started.elapsed() > Duration::from_secs(3) {
                return Err("picker stuck".into());
            }
            // sleep-ok: exercise the picker deadline against a real Chromium process on its own clock.
            std::thread::sleep(slot.delay().ok_or("picker gone")?);
        };
        assert_eq!(raw.is_null(), cancel);
        if !cancel {
            let r = submission(&raw, "id", "now")?;
            let e = &r["annotation"]["elements"][0]["element"];
            assert_eq!(e["selector"], "#save");
            assert_eq!(r["submission"], "attach");
            assert_eq!(e["componentName"], "SaveButton");
            assert_eq!(e["source"]["fileName"], "src/Save.tsx");
            assert_eq!(e["htmlPreview"], "<button>Save &amp; &lt;Go?&gt;</button>");
            assert!(!r.to_string().contains("LEAK"));
        }
        let tree = browser.call("Page.getFrameTree", json!({}))?;
        let frame = tree["frameTree"]["frame"]["id"].as_str().ok_or("frame")?;
        let world = browser.call("Page.createIsolatedWorld", isolated_world_params(frame))?;
        let ctx = world["executionContextId"].as_i64().ok_or("ctx")?;
        let cleaned = browser.call(
            "Runtime.evaluate",
            json!({"contextId":ctx,"expression":"typeof globalThis.cancelCoopPicker","returnByValue":true}),
        )?;
        assert_eq!(cleaned["result"]["value"], "undefined");
    }
    drop(browser);
    std::fs::remove_dir_all(profile)?;
    Ok(())
}
