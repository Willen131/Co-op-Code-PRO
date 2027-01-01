use super::*;
#[tokio::test]
async fn reads_after_noise_and_large_frame_at_eof() -> Result {
    let mut input = b"warning\n\xff\n".to_vec();
    input.resize(LIMIT + 100, b' ');
    input.extend_from_slice(b"{}\n{\"id\":1}");
    let mut output = BufReader::with_capacity(4096, input.as_slice());
    let mut frames = Frames::default();
    assert_eq!(
        read_frame(&mut output, &mut frames).await?,
        Some((json!({"id":1}), 8))
    );
    assert_eq!(read_frame(&mut output, &mut frames).await?, None);
    Ok(())
}
#[test]
fn acp_requires_agent_managed_login_and_compatible_modes() {
    let mut params = json!({"sessionId":"s","update":{"sessionUpdate":"available_commands_update","availableCommands":[]}});
    assert_eq!(advertised_compact(&params), None);
    params["update"]["availableCommands"] = json!([{"name":"clear"}]);
    assert_eq!(advertised_compact(&params), Some(("s".into(), false)));
    params["update"]["availableCommands"] = json!([{"name":"compact"}]);
    assert_eq!(advertised_compact(&params), Some(("s".into(), true)));
    let methods = [
        json!({"id":"terminal","type":"terminal"}),
        json!({"id":"login","type":"agent"}),
    ];
    assert_eq!(acp_session::managed_auth(&methods, None), Ok("login"));
    assert!(acp_session::managed_auth(&methods, Some("terminal")).is_err());
    assert!(acp_session::managed_auth(&methods, Some("missing")).is_err());
    let result = json!({"modes":{"availableModes":[{"id":"full-access"},{"id":"ask"}]}});
    assert_eq!(
        acp_session::restricted_mode(&result, false),
        Ok(Some("ask"))
    );
    assert!(acp_session::restricted_mode(&result, true).is_err());
    assert_eq!(
        acp_session::restricted_mode(
            &json!({"configOptions":[{"id":"mode","options":[{"value":"plan"}]}]}),
            true
        ),
        Ok(Some("plan"))
    );
    assert_eq!(acp_session::restricted_mode(&json!({}), false), Ok(None));
    assert!(acp_session::restricted_mode(&json!({}), true).is_err());
}
