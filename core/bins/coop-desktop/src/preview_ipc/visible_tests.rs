use super::*;

#[test]
fn isolated_find_emits_match_before_completion() -> Result<(), Box<dyn std::error::Error>> {
    let (tx, mut rx) = tokio::sync::mpsc::channel(2);
    let payload = json!({
        "tabId":"sample", "text":"needle", "forward":true, "newSession":true,
        "surfaceRequest":{"id":7,"token":"01234567-89ab-cdef-0123-456789abcdef"}
    });
    let home = Path::new(".");
    let channel = PREVIEW_FIND_IN_PAGE_CHANNEL;
    let mut op = Operation::new(
        home,
        Some(tx),
        channel,
        &payload,
        options(channel, &payload, home)?,
    )?;
    let (method, _) = op.start();
    assert_eq!(method, "Page.getFrameTree");
    let (world, params) = op
        .next(method, &json!({"frameTree":{"frame":{"id":"main"}}}))
        .ok_or("missing world")?;
    assert_eq!(world, "Page.createIsolatedWorld");
    assert_eq!(params["frameId"], "main");
    let (eval, params) = op
        .next(world, &json!({"executionContextId":4}))
        .ok_or("missing eval")?;
    assert_eq!(eval, "Runtime.evaluate");
    assert_eq!(params["contextId"], 4);
    op.finish(json!({"result":{"value":{"matches":2,"activeMatchOrdinal":1}}}));
    let found = rx.try_recv()?;
    assert_eq!(found.channel, PREVIEW_FIND_RESULT_CHANNEL);
    assert_eq!(found.payload["tabId"], "sample");
    assert_eq!(found.payload["matches"], 2);
    let complete = rx.try_recv()?;
    assert_eq!(complete.payload["id"], 7);
    assert!(complete.payload["value"].is_null());
    Ok(())
}

#[test]
fn picker_only_executes_in_isolated_world_and_sanitizes_completion()
-> Result<(), Box<dyn std::error::Error>> {
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    let payload = json!({"tabId":"tab","expression":"LEAK","contextId":42,
        "surfaceRequest":{"id":5,"token":"01234567-89ab-cdef-0123-456789abcdef"}});
    let op = |ch| {
        Operation::new(
            Path::new("."),
            Some(tx.clone()),
            ch,
            &payload,
            payload.clone(),
        )
    };
    for cancel in [false, true] {
        let mut operation = op(if cancel {
            PREVIEW_CANCEL_PICK_ELEMENT_CHANNEL
        } else {
            PREVIEW_PICK_ELEMENT_CHANNEL
        })?;
        let (method, _) = operation.start();
        assert_eq!(method, "Page.getFrameTree");
        let (world, world_params) = operation
            .next(method, &json!({"frameTree":{"frame":{"id":"main"}}}))
            .ok_or("missing isolated world")?;
        assert_eq!(world, "Page.createIsolatedWorld");
        assert_eq!(world_params["frameId"], "main");
        assert_eq!(world_params["worldName"], picker::WORLD);
        let (eval, params) = operation
            .next(world, &json!({"executionContextId":9}))
            .ok_or("missing eval")?;
        assert_eq!(eval, "Runtime.evaluate");
        assert_eq!(
            params["expression"],
            if cancel { picker::CANCEL } else { picker::PICK.as_str() }
        );
        assert_eq!(params["contextId"], 9);
        assert_eq!(params["awaitPromise"], !cancel);
        operation.finish(json!({"result":{"value":{"elements":[{"tagName":"input","text":"LEAK",
            "rect":{"x":0,"y":0,"width":3,"height":4}}],"url":"https://example.org/?x=LEAK","submission":"send"}}}));
        let event = rx.try_recv()?;
        assert_eq!(event.channel, "desktop:surface-result");
        assert_eq!(event.payload["id"], 5);
        assert_eq!(event.payload["token"], payload["surfaceRequest"]["token"]);
        assert!(!event.payload.to_string().contains("LEAK"));
        assert!(event.payload.get("error").is_none());
        if cancel {
            assert_eq!(event.payload.get("value"), Some(&Value::Null));
        } else {
            let value = &event.payload["value"];
            assert_eq!(value["submission"], "attach");
            assert_eq!(value["annotation"]["pageUrl"], "https://example.org/");
            assert!(
                value["annotation"]["createdAt"]
                    .as_str()
                    .is_some_and(|s| s.ends_with('Z'))
            );
        }
    }
    op(PREVIEW_PICK_ELEMENT_CHANNEL)?.finish(json!({"result":{"value":null}}));
    assert_eq!(rx.try_recv()?.payload.get("value"), Some(&Value::Null));
    op(PREVIEW_PICK_ELEMENT_CHANNEL)?.finish(json!({"result":{"value":{"submission":"send"}}}));
    assert!(rx.try_recv()?.payload["error"].is_string());
    Ok(())
}
