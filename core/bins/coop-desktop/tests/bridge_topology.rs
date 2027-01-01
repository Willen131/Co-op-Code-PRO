//! Exercise the generated desktop bridge against an external WebView message transport.
use coop_contracts::generated::ipc_channels::{
    LOCAL_ENVIRONMENT_BOOTSTRAPS_CHANGED_CHANNEL, READ_LOCAL_ENVIRONMENT_BOOTSTRAPS_CHANNEL,
};
use coop_desktop::bridge_script::{BootSnapshot, generate_bridge_script};
use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn topology_reply_timeout_refresh_and_late_delivery() -> Result<(), Box<dyn std::error::Error>> {
    let bridge = generate_bridge_script(&BootSnapshot {
        platform: "linux".into(),
        local_environment_bootstraps: vec![serde_json::json!({"id":"initial"})],
        ..BootSnapshot::default()
    })?;
    let mut child = Command::new("node")
        .args(["--input-type=module", "-"])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().ok_or(std::io::Error::from(std::io::ErrorKind::BrokenPipe))?;
    writeln!(input, "const readChannel={READ_LOCAL_ENVIRONMENT_BOOTSTRAPS_CHANNEL:?};")?;
    writeln!(input, "const changed={LOCAL_ENVIRONMENT_BOOTSTRAPS_CHANGED_CHANNEL:?};")?;
    input.write_all(PRELUDE.as_bytes())?;
    input.write_all(bridge.as_bytes())?;
    input.write_all(CHECKS.as_bytes())?;
    drop(input);
    let result = child.wait_with_output()?;
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    Ok(())
}

const PRELUDE: &str = r#"
import assert from 'node:assert/strict';
const timers=new Set(), calls=[], notifications=[];
function setTimeout(cb,ms){ assert.ok(ms>0 && ms<=10000); timers.add(cb); return cb; }
function clearTimeout(cb){ timers.delete(cb); }
let receive;
const document={fullscreenElement:null,addEventListener(){}};
const window={addEventListener(){},chrome:{webview:{
  postMessage(msg){
    if(msg.channel===readChannel)calls.push(msg.id);
    else if(msg.channel?.endsWith('-thread-notification'))notifications.push(msg);
    else if(msg.kind==='invoke')queueMicrotask(()=>reply(msg.id,'ignored'));
  },
  addEventListener(_,handler){ receive=handler; }
}}};
function reply(id,label){ receive({data:{kind:'reply',id,ok:true,result:[{id:label}]}}); }
"#;

const CHECKS: &str = r#"
const api=window.desktopBridge;
const current=()=>api.getLocalEnvironmentBootstraps()[0].id;
assert.equal(current(),'initial');
const first=api.readLocalEnvironmentBootstraps();
assert.equal(timers.size,1);
for(const expire of timers){ timers.delete(expire); expire(); }
await assert.rejects(first,/timed out/i);
assert.equal(current(),'initial');
const next=api.readLocalEnvironmentBootstraps();
reply(calls[1],'recovered');
await next;
assert.equal(current(),'recovered');
assert.equal(timers.size,0);
reply(calls[0],'obsolete');
assert.equal(current(),'recovered');
receive({data:{kind:'event',channel:changed}});
const onChange=api.readLocalEnvironmentBootstraps();
assert.equal(calls.length,3);
reply(calls[2],'updated');
await onChange;
assert.equal(current(),'updated');
assert.equal(timers.size,0);
const stale=api.readLocalEnvironmentBootstraps();
receive({data:{kind:'event',channel:changed}});
const latest=api.readLocalEnvironmentBootstraps();
reply(calls[4],'newer');
await latest;
reply(calls[3],'older');
assert.equal((await stale)[0].id,'newer');
assert.equal(current(),'newer');
assert.equal(timers.size,0);

const target={environmentId:'ssh:dev',threadId:'th_1-2.3'};
const delivery={...target,deliveryId:'msg-1'};
const input={...delivery,title:'Done',body:'Updated',source:'Dev',openLabel:'Open'};
const show=api.showThreadNotification(input);
assert.equal(notifications[0].channel,'desktop:show-thread-notification');
assert.deepEqual(notifications[0].payload,input);
receive({data:{kind:'reply',id:notifications[0].id,ok:true,result:false}});
assert.equal(await show,false);
assert.equal(timers.size,0);
const clicks=[];
const failures=[];
const stopFailure=api.onThreadNotificationFailed(event=>failures.push(event));
const unsubscribe=api.onThreadNotificationActivated(event=>clicks.push(event));
const activate=()=>receive({data:{kind:'event',channel:'desktop:thread-notification-activated',args:[target]}});
const fail=()=>receive({data:{kind:'event',channel:'desktop:thread-notification-failed',args:[delivery]}});
fail();
stopFailure();
fail();
assert.deepEqual(failures,[delivery]);
assert.equal(clicks.length,0);
activate();
unsubscribe();
activate();
assert.deepEqual(clicks,[target]);
const dismiss=api.dismissThreadNotification(target);
assert.equal(notifications[1].channel,'desktop:dismiss-thread-notification');
assert.deepEqual(notifications[1].payload,target);
receive({data:{kind:'reply',id:notifications[1].id,ok:true,result:null}});
await dismiss;
assert.equal(timers.size,0);
const stalled=api.showThreadNotification(input);
assert.equal(timers.size,1);
for(const expire of timers){ timers.delete(expire); expire(); }
await assert.rejects(stalled,/notification timed out/i);
receive({data:{kind:'reply',id:notifications[2].id,ok:true,result:true}});
assert.equal(timers.size,0);
"#;
