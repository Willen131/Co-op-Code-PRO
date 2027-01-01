use super::*;

#[test]
fn public_fetch_rejects_local_credentials_and_non_http_targets() -> Result<(), std::net::AddrParseError> {
    for address in [
        "http://127.0.0.1",
        "http://[::ffff:127.0.0.1]",
        "http://0x7f000001",
        "https://host.internal./",
        "http://metadata",
        "file:///etc/passwd",
        "http://user@example.com",
    ] {
        assert!(web::validate(address).is_err(), "{address}");
    }
    assert!(web::validate("https://example.com/path").is_ok());
    assert!(!web::public("169.254.169.254".parse()?));
    assert!(!web::public("64:ff9b::a00:1".parse()?));
    assert!(web::public("2606:4700:4700::1111".parse()?));
    Ok(())
}

#[test]
fn exec_modes_never_override_readonly_or_plan() {
    for mode in [
        "approval-required",
        "auto-accept-edits",
        "auto",
        "full-access",
        "unknown",
    ] {
        assert!(!exec::allowed(mode, "plan", &json!([])));
        assert!(!exec::allowed(mode, "default", &json!(["coop:read-only"])));
        assert!(!exec::allowed(mode, "default", &json!(["read-only"])));
        assert_eq!(
            exec::allowed(mode, "default", &json!([])),
            matches!(mode, "auto" | "full-access")
        );
    }
}

#[tokio::test]
async fn folds_and_resolves_only_the_owning_thread() -> Result<(), Box<dyn std::error::Error>> {
    let diet = OutputDietStore::default();
    let owner = ThreadId::new("owner")?;
    let other = ThreadId::new("other")?;
    let output = (0..900)
        .map(|i| format!("long line of test output {i}\n"))
        .collect::<String>();
    let folded = diet.store_and_fold(&StoreAndFoldInput {
        thread_id: owner.clone(),
        text: &output,
        command: None,
        tool_name: Some("coop_smart_exec"),
        exit_code: Some(0),
        workspace_root: None,
        threshold_chars: None,
    });
    let args = json!({"refId":folded.ref_id.ok_or("not folded")?,"startLine":2,"endLine":4});
    assert!(expand(&diet, other.clone(), &args, |_| None).is_err());
    let parent = expand(&diet, other.clone(), &args, |child| {
        (child == &owner).then(|| other.clone())
    })?;
    let response = expand(&diet, owner, &args, |_| None)?;
    assert_eq!(response, parent);
    assert_eq!(response["startLine"], 2);
    assert_eq!(response["endLine"], 4);
    assert!(
        response["text"]
            .as_str()
            .is_some_and(|s| s.contains("test output"))
    );
    Ok(())
}

#[test]
fn byte_expansion_is_raw_and_line_limits_are_explicit() -> Result<(), Box<dyn std::error::Error>> {
    let store = OutputDietStore::default();
    let owner = ThreadId::new("owner")?;
    let raw = "😀x\r\n".repeat(5000);
    let (id, _) = store.store_snapshot(&owner, &raw);
    let query = |args| expand(&store, owner.clone(), &args, |_| None);
    let page = query(json!({"refId":id,"byteOffset":0,"maxBytes":6}))?;
    assert_eq!(page["text"], "😀x\r");
    assert_eq!(page["nextByteOffset"], 6);
    assert_eq!(page["totalBytes"], raw.len());
    assert!(query(json!({"refId":id,"byteOffset":1})).is_err());
    assert!(query(json!({"refId":id,"byteOffset":0,"grep":"x"})).is_err());
    let lines = query(json!({"refId":id,"maxChars":256}))?;
    assert_eq!(lines["truncated"], true);
    Ok(())
}
