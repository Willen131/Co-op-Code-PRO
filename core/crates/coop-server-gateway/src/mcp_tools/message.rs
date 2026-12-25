//! Persist the tool output that the client renders inline, including on reconnect.
use super::*;

pub(super) async fn send(services:&Services,scope:&McpInvocationScope,args:&Value)->ResultValue{
    let caller=services.require_thread_scope(scope)?;
    let message=args["message"].as_str().filter(|s| !s.is_empty() && s.encode_utf16().count()<=4000)
        .ok_or_else(||invalid("Expected a message of 1 to 4000 characters."))?;
    let response=json!({"sentMessage":message,"message":"Shown to the user. Don't repeat it."});
    let shell=services.shell.clone().ok_or_else(denied)?;
    let thread_id=caller.thread_id.clone();
    let fields=serde_json::Map::from_iter([
        ("providerInstanceId".to_owned(),json!(caller.provider_instance_id)),
        ("output".to_owned(),response.clone()),
    ]);
    tokio::task::spawn_blocking(move ||{
        shell.publish_inline_message(thread_id,fields)
    }).await.map_err(|_|invalid("Message delivery failed."))?.map_err(|_|denied())?;
    Ok(response)
}
