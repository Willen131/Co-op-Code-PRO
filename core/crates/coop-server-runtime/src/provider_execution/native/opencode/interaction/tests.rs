use super::*;

#[test]
fn only_named_native_skill_reads_can_ask_in_read_only_sessions() {
    assert_eq!(
        skill_read(V1, &json!({"permission":"skill","patterns":["audit"]})),
        Some("audit")
    );
    assert_eq!(
        skill_read(V2, &json!({"action":"skill","resource":"audit"})),
        Some("audit")
    );
    for payload in [
        json!({"title":"skill","resource":"audit"}),
        json!({"action":"shell","title":"skill","resource":"audit"}),
        json!({"action":"skill","permission":"edit","resource":"audit"}),
        json!({"action":"skill","resource":"../secrets"}),
        json!({"action":"skill","resources":["audit","*"]}),
        json!({"permission":"skill","patterns":["*"]}),
        json!({"permission":"skill","patterns":["a"],"resource":"b"}),
    ] {
        assert_eq!(skill_read(V1, &payload), None);
        assert_eq!(skill_read(V2, &payload), None);
    }
}

#[test]
fn only_explicit_persistent_approval_sends_always() {
    assert_eq!(permission_body(V1, Some("accept")), json!({"reply":"once"}));
    assert_eq!(
        permission_body(V2, Some("accept")),
        json!({"decision":"once"})
    );
    for (version, key) in [(V1, "reply"), (V2, "decision")] {
        let declined = permission_body(version, Some("decline"));
        assert_eq!(declined[key], "reject");
        assert!(declined["message"].is_string());
        assert_eq!(
            permission_body(version, Some("acceptAlways"))[key],
            "always"
        );
        assert_eq!(
            permission_body(version, Some("acceptForSession"))[key],
            "once"
        );
        for decision in [None, Some("cancel"), Some("unknown")] {
            let denied = permission_body(version, decision);
            assert_eq!(denied[key], "reject");
            assert!(denied.get("message").is_none());
        }
    }
}

#[test]
fn v1_questions_are_positional_and_dismissal_is_bodyless()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let server = Server {
        http: Client::builder().no_proxy().build()?,
        origin: "http://127.0.0.1:9".into(),
    };
    let dir = Some("repo a");
    let request = question_response(
        &server,
        "q/1",
        dir,
        Some(vec![
            vec!["web".into(), "desktop".into()],
            vec!["free text".into()],
        ]),
    )
    .build()?;
    assert_eq!(request.url().path(), "/question/q%2F1/reply");
    let body = request
        .body()
        .and_then(reqwest::Body::as_bytes)
        .ok_or("missing answers")?;
    assert_eq!(
        serde_json::from_slice::<Value>(body)?,
        json!({"answers":[["web","desktop"],["free text"]]})
    );
    let rejected = question_response(&server, "q/1", dir, None).build()?;
    assert_eq!(rejected.method(), &reqwest::Method::POST);
    assert_eq!(rejected.url().path(), "/question/q%2F1/reject");
    assert_eq!(rejected.url().query(), request.url().query());
    assert!(rejected.body().is_none());
    Ok(())
}

#[test]
fn v2_form_answers_keep_types_and_cancel_uses_delete() {
    let fields = json!({"enabled":false, "count":4, "fraction":0.5, "choices":["blue","red"]});
    let (route, body) = form_response("s", "f/1", Some(fields.clone()));
    assert_eq!(route.method, reqwest::Method::POST);
    assert_eq!(route.path, "/api/session/s/form/f%2F1/reply");
    assert_eq!(body, json!({"answer":fields}));
    let (route, body) = form_response("s", "f/1", None);
    assert_eq!(route.method, reqwest::Method::DELETE);
    assert_eq!(route.path, "/api/session/s/form/f%2F1");
    assert_eq!(body, json!({}));
}

#[test]
fn missing_and_alternate_resources_still_prompt_without_guessing_rules() -> Result {
    for data in [
        json!({"action":"read"}),
        json!({"action":"read","resources":[]}),
        json!({"title":"read","save":["*"]}),
        json!({"action":"read","save":[false]}),
    ] {
        let request = approval(V2, &data).ok_or("missing prompt")?;
        assert!(request.prompt.contains("read"));
        assert!(request.patterns.is_none());
    }
    for data in [
        json!({"action":"shell","resource":"echo hello","save":["echo *"]}),
        json!({"action":"shell","resources":[],"patterns":["echo hello"],"save":["echo *"]}),
        json!({"action":"shell","resources":"echo hello","save":"echo *"}),
    ] {
        let request = approval(V2, &data).ok_or("missing action")?;
        assert!(request.prompt.contains("echo hello"));
        assert!(request.prompt.contains("echo *"));
        assert_eq!(request.patterns, Some([json!("echo *")].as_slice()));
    }
    assert!(approval(V2, &json!({"action":"shell","resources":[42]})).is_none());
    assert!(
        approval(V1, &json!({"permission":"bash","always":["echo *"]}))
            .is_some_and(|request| request.patterns.is_some())
    );
    Ok(())
}
