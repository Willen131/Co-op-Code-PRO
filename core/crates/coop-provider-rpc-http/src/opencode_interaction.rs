use serde_json::Value;

/// Resolve all supported owners, including the outer SSE envelope. A conflicting
/// or malformed owner must never fall through to another session on the feed.
pub(crate) fn session_owner<'a>(data: &'a Value, envelope: Option<&'a Value>) -> Option<&'a str> {
    let mut owners = envelope
        .into_iter()
        .chain(
            std::iter::once(data)
                .chain(data.get("request"))
                .flat_map(|v| {
                    std::iter::once(v).chain(
                        ["form", "permission", "question"]
                            .into_iter()
                            .filter_map(move |k| v.get(k)),
                    )
                }),
        )
        .flat_map(|v| {
            [
                v.get("sessionID"),
                v.get("session").and_then(|s| s.get("id")),
            ]
        })
        .flatten();
    let id = owners.next()?.as_str()?;
    (!id.is_empty() && id == id.trim() && owners.all(|other| other == id)).then_some(id)
}

/// A pending interaction bound to one unambiguous session and request.
pub struct OpenCodeRequest<'a> {
    pub session: &'a str,
    pub id: &'a str,
    pub payload: &'a Value,
}

/// 2.6 emits `form.created` under `data.form`. Other versions put requests
/// directly on data/properties or wrap them in `request`. Never use a parent
/// session to authorize a conflicting nested request on the shared SSE feed.
pub fn opencode_request<'a>(kind: &str, data: &'a Value) -> Option<OpenCodeRequest<'a>> {
    let (keys, id_keys): (&[&str], &[&str]) = match kind {
        "permission.asked" => (&["permission"], &["id", "requestID", "permissionID"]),
        "question.asked" | "form.asked" | "form.created" => (
            &["form", "question"],
            &["id", "requestID", "formID", "questionID"],
        ),
        _ => return None,
    };
    let request = data.get("request").unwrap_or(data);
    if !request.is_object()
        || (data.get("request").is_some() && keys.iter().any(|k| data[*k].is_object()))
    {
        return None;
    }
    let mut nested = keys
        .iter()
        .filter_map(|k| request.get(*k))
        .filter(|v| v.is_object());
    let payload = nested.next().unwrap_or(request);
    if nested.next().is_some() {
        return None;
    }
    let session = session_owner(data, None)?;
    let mut ids = [payload, request, data]
        .into_iter()
        .flat_map(|v| id_keys.iter().filter_map(move |k| v.get(*k)));
    let id = ids.next()?.as_str()?;
    if id.trim().is_empty()
        || id.len() > 1024
        || matches!(id, "." | "..")
        || ids.any(|other| other != id)
    {
        return None;
    }
    Some(OpenCodeRequest {
        session,
        id,
        payload,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use coop_provider_core::ProviderAdapterEvent;
    use serde_json::json;

    #[test]
    fn nested_owners_and_form_aliases_are_shared_by_decoder_and_projection()
    -> Result<(), Box<dyn std::error::Error>> {
        for (kind, data) in [
            (
                "form.created",
                json!({"form":{"sessionID":"s","id":"f","fields":[]}}),
            ),
            (
                "form.asked",
                json!({"formID":"f","form":{"sessionID":"s","questions":[]}}),
            ),
            (
                "form.asked",
                json!({"request":{"form":{"id":"f","sessionID":"s","questions":[]}}}),
            ),
            (
                "question.asked",
                json!({"question":{"sessionID":"s","requestID":"f","question":"Color?"}}),
            ),
            (
                "question.asked",
                json!({"form":{"sessionID":"s","id":"f","schema":{}}}),
            ),
            (
                "permission.asked",
                json!({"permission":{"sessionID":"s","permissionID":"f","action":"read"}}),
            ),
        ] {
            let mut raw = json!({"type":kind,"data":data});
            let crate::OpenCode2StreamEvent::Event(decoded) =
                crate::decode_v2_sse_event(&raw.to_string())
            else {
                return Err("missing decoded event".into());
            };
            assert_eq!(decoded.data.get("sessionID"), Some(&json!("s")));
            let events = crate::normalize_v2_event("opencode", &raw)?;
            let [
                ProviderAdapterEvent::RuntimeRequestUpdated {
                    runtime_request, ..
                },
            ] = events.as_slice()
            else {
                return Err("missing pending request".into());
            };
            assert_eq!(runtime_request["requestID"], "f");
            raw["sessionID"] = json!("foreign");
            assert!(matches!(
                crate::decode_v2_sse_event(&raw.to_string()),
                crate::OpenCode2StreamEvent::Skipped { .. }
            ));
            assert!(crate::normalize_v2_event("opencode", &raw)?.is_empty());
        }
        Ok(())
    }

    #[test]
    fn v26_form_and_flat_legacy_form_have_the_same_owner() -> Result<(), Box<dyn std::error::Error>>
    {
        for data in [
            json!({"form":{"id":"frm_1","sessionID":"ses_1","title":"Questions","fields":[
                {"key":"color","type":"string","options":[{"label":"Blue","value":"blue"}]}
            ]}}),
            json!({"sessionID":"ses_1","formID":"frm_1"}),
        ] {
            let raw = json!({"type":"form.created","id":"evt_1","data":data});
            let events = crate::normalize_v2_event("opencode", &raw)?;
            let [
                ProviderAdapterEvent::RuntimeRequestUpdated {
                    thread_id: Some(thread),
                    runtime_request,
                    ..
                },
            ] = events.as_slice()
            else {
                return Err("expected one pending form".into());
            };
            assert_eq!(thread.as_str(), "ses_1");
            assert_eq!(runtime_request["sessionID"], "ses_1");
            assert_eq!(runtime_request["requestID"], "frm_1");
            assert_eq!(runtime_request["status"], "pending");
        }
        Ok(())
    }

    #[test]
    fn ambiguous_request_identity_never_becomes_an_approval()
    -> Result<(), Box<dyn std::error::Error>> {
        for data in [
            json!({"sessionID":"a","form":{"id":"f","sessionID":"b"}}),
            json!({"sessionID":"a","request":{"form":{"id":"f","sessionID":"b"}}}),
            json!({"sessionID":"a","form":{"id":"f","session":{"id":"b"}}}),
            json!({"sessionID":"a","form":{"id":"f","sessionID":null}}),
            json!({"sessionID":"a","formID":"x","form":{"id":"f","sessionID":"a"}}),
            json!({"form":{"id":"f"}}),
            json!({"form":{"sessionID":"a","id":".."}}),
        ] {
            let event = json!({"type":"form.created","data":data});
            assert!(crate::normalize_v2_event("opencode", &event)?.is_empty());
        }
        let data = json!({"sessionID":"a","request":{"sessionID":"b","id":"p","action":"shell"}});
        for kind in ["question.asked", "permission.asked"] {
            assert!(
                crate::normalize_v1_event("opencode", &json!({"type":kind,"properties":data}))?
                    .is_empty()
            );
        }
        assert!(
            crate::normalize_v2_event("opencode", &json!({"type":"permission.asked","data":data}))?
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn matching_nested_requests_keep_their_payload_and_encoded_routes()
    -> Result<(), Box<dyn std::error::Error>> {
        let data =
            json!({"sessionID":"s", "request":{"id":"req/1","sessionID":"s","action":"shell"}});
        let req = opencode_request("permission.asked", &data).ok_or("missing request")?;
        assert_eq!(req.payload["action"], "shell");
        let route = crate::v1_routes::permission_request_reply(req.id, Some("x y"));
        assert_eq!(route.method, reqwest::Method::POST);
        assert_eq!(route.path, "/permission/req%2F1/reply");
        assert_eq!(
            route.query,
            vec![("directory".to_owned(), "x y".to_owned())]
        );
        let route = crate::extra_routes::permission_reply(req.session, req.id);
        assert_eq!(route.path, "/api/session/s/permission/req%2F1/reply");
        Ok(())
    }
}
