use super::*;
use crate::ws_rpc_window::WsRpcDispatcher;

#[tokio::test]
async fn local_registry_agent_rechecks_permissions_and_persists_provider_changes()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let (home, service, mut caller) = fixture()?;
    let script = home.0.join("fixture.cjs");
    std::fs::write(
        &script,
        r#"
const fs=require('node:fs');
const send=(id,result)=>console.log(JSON.stringify({jsonrpc:"2.0",id,result}));
const file="provider-state.json";
const session="native.json";
require('node:readline').createInterface({input:process.stdin}).on("line",line=>{
 const {id,method,params,result}=JSON.parse(line);
 switch(method){
 case "initialize":return send(id,{protocolVersion:1,agentCapabilities:{providers:{},auth:{logout:{}},loadSession:true,sessionCapabilities:{list:{},delete:{}}},authMethods:[{id:'browser',name:'Browser',type:'agent'}]});
 case "providers/list":return send(id,{providers:[{providerId:"demo",required:false,supported:["chat"],current:fs.existsSync(file)?JSON.parse(fs.readFileSync(file)):null}]});
 case "providers/set":fs.writeFileSync(file,JSON.stringify(params));return send(id,{});
 case "providers/disable":fs.unlinkSync(file);return send(id,{});
 case "logout":fs.writeFileSync("logged-out","ok");return send(id,{});
 case "session/list":return send(id,{sessions:fs.existsSync(session)?[{sessionId:"id",cwd:process.cwd(),title:"test"}]:[],nextCursor:null});
 case "session/delete":fs.unlinkSync(session);return send(id,{});
 case "session/load":{
   for(const [role,text] of [["user","question"],["agent","part "],["agent","two"]]){
     console.log(JSON.stringify({jsonrpc:"2.0",method:"session/update",params:{sessionId:params.sessionId,update:{sessionUpdate:role+"_message_chunk",content:{type:"text",text}}}}));
   }
   return send(id,{});
 }
 case "authenticate":global.request=id;return console.log(JSON.stringify({jsonrpc:'2.0',id:'consent',method:'elicitation/create',params:{mode:'url',elicitationId:'link',url:'https://example.invalid/consent'}}));
 case "session/new":return send(id,{sessionId:"verified"});
 default: if(id==='consent'&&result.action==='accept'){fs.writeFileSync('accepted','ok');return send(global.request,{});}
 process.exit(2);
 }
});
"#,
    )?;
    let command = acp_catalog::resolve("node").ok_or("node required")?;
    service.settings_store().apply_patch(&json!({"providerInstances":{"demo":{"driver":"acpRegistry","enabled":true,"config":{"source":"local","commandPath":command,"commandArgs":[script]}}}}))?;
    service.shell_store().mutate_project(
        &json!({"type":"project.create","projectId":"p","title":"Fixture","workspaceRoot":home.0}),
    )?;
    let base = json!({"projectId":"p","instanceId":"demo"});
    let set = json!({"projectId":"p","instanceId":"demo","providerId":"demo","apiType":"chat","baseUrl":"https://example.invalid","headers":{"x-synthetic":"not-for-output"}});
    assert!(
        service
            .dispatch("server.setAcpRegistryProvider", set.clone(), &caller)
            .await
            .is_err()
    );
    assert!(!home.0.join("provider-state.json").exists());
    caller.scopes.push("providers:manage".into());
    let mut invalid = set.clone();
    invalid["apiType"] = json!("other");
    assert!(
        service
            .dispatch("server.setAcpRegistryProvider", invalid, &caller)
            .await
            .is_err()
    );
    service
        .dispatch("server.setAcpRegistryProvider", set.clone(), &caller)
        .await?;
    let WsRpcOutcome::Unary(result) = service
        .dispatch("server.listAcpRegistryProviders", base.clone(), &caller)
        .await?
    else {
        return Err("list".into());
    };
    assert_eq!(result["providers"][0]["current"]["apiType"], "chat");
    assert!(!result.to_string().contains("not-for-output"));
    service
        .dispatch("server.disableAcpRegistryProvider", set, &caller)
        .await?;
    assert!(!home.0.join("provider-state.json").exists());
    std::fs::write(home.0.join("native.json"), "fixture")?;
    let WsRpcOutcome::Unary(result) = service
        .dispatch("server.listAcpRegistrySessions", base.clone(), &caller)
        .await?
    else {
        return Err("sessions".into());
    };
    assert_eq!(result["sessions"][0]["sessionId"], "id");
    let delete = json!({"projectId":"p","instanceId":"demo","sessionId":"id"});
    assert!(
        service
            .dispatch("server.deleteAcpRegistrySession", delete.clone(), &caller)
            .await
            .is_err()
    );
    caller.scopes.push("orchestration:operate".into());
    service
        .dispatch("server.deleteAcpRegistrySession", delete, &caller)
        .await?;
    assert!(!home.0.join("native.json").exists());
    std::fs::write(home.0.join("native.json"), "fixture")?;
    let import = json!({"projectId":"p","instanceId":"demo","sessionId":"id","title":"Imported"});
    for expected in [true, false] {
        let WsRpcOutcome::Unary(out) = service
            .dispatch("server.importAcpRegistrySession", import.clone(), &caller)
            .await?
        else {
            return Err("import".into());
        };
        assert_eq!(out["imported"], expected);
        let projection = service
            .shell_store()
            .thread_projection(out["threadId"].as_str().ok_or("thread")?)?;
        assert_eq!(projection["messages"][0]["text"], "question");
        assert_eq!(projection["messages"][1]["text"], "part two");
    }
    assert!(
        service
            .dispatch("server.deleteAcpRegistrySession", import, &caller)
            .await
            .is_err()
    );
    assert!(home.0.join("native.json").exists());
    service
        .dispatch(
            "server.logoutAcpRegistry",
            json!({"instanceId":"demo"}),
            &caller,
        )
        .await?;
    assert!(home.0.join("logged-out").exists());
    let WsRpcOutcome::LiveStream { mut rx, .. } = service
        .dispatch(
            "provider.auth.subscribe",
            json!({"instanceId":"demo"}),
            &caller,
        )
        .await?
    else {
        return Err("subscription".into());
    };
    for action in ["provider.auth.respond", "server.acceptAcpRegistryUrlAuth"] {
        let WsRpcOutcome::Unary(start) = service
            .dispatch(
                "provider.auth.start",
                json!({"instanceId":"demo","methodId":"browser"}),
                &caller,
            )
            .await?
        else {
            return Err("auth start".into());
        };
        let event = async |rx: &mut tokio::sync::mpsc::Receiver<Value>, phase: &str| {
            while let Some(value) = rx.recv().await {
                if value["phase"] == phase || value["phase"] == "failed" {
                    return Some(value);
                }
            }
            None
        };
        let waiting = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            event(&mut rx, "waiting"),
        )
        .await?
        .ok_or("missing waiting")?;
        assert_eq!(waiting["interaction"]["id"], "link");
        let mut other = caller.clone();
        other.session_id = "unrelated".into();
        let request = json!({"instanceId":"demo","flowId":start["flowId"],"interactionId":"link","response":{"type":"browser","action":"accept"}});
        assert!(
            service
                .dispatch("provider.auth.respond", request.clone(), &other)
                .await
                .is_err()
        );
        let request = if action.starts_with("server.") {
            json!({"instanceId":"demo","elicitationId":"link"})
        } else {
            request
        };
        service.dispatch(action, request, &caller).await?;
        let accepted = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            event(&mut rx, "succeeded"),
        )
        .await?
        .ok_or("missing completion")?;
        assert_eq!(accepted["phase"], "succeeded");
        assert!(home.0.join("accepted").exists());
        std::fs::remove_file(home.0.join("accepted"))?;
    }
    Ok(())
}
