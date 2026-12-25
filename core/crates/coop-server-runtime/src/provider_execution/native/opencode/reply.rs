use super::*;
use std::collections::HashMap;
use std::time::Instant;

pub(super) async fn stream_v1_async(
    server: &Server,
    mut stream: Response,
    session: &str,
    job: &Job,
    state: &mut Turn<'_>,
    reply: &mut Reply,
) -> Result {
    let mut decoder = rpc::SseDecoder::new();
    let mut acc = rpc::OpenCodeV1StreamState::new();
    let mut line = Vec::new();
    let mut size = 0;
    let mut parts_order: Vec<String> = Vec::new();
    let mut texts: HashMap<String, String> = HashMap::new();
    loop {
        let chunk = timeout(rpc::OPENCODE_V2_SILENT_STREAM_TIMEOUT, stream.chunk())
            .await
            .map_err(|_| "OpenCode stream timeout")?
            .map_err(|_| "OpenCode stream failed")?
            .ok_or("OpenCode stream closed")?;
        for bytes in chunk.split_inclusive(|b| *b == b'\n') {
            size += bytes.len();
            if size > LIMIT {
                return Err("OpenCode event too large");
            }
            line.extend_from_slice(bytes);
            if !line.ends_with(b"\n") {
                continue;
            }
            if line == b"\n" || line == b"\r\n" {
                size = 0;
            }
            let frames = decoder.push(std::str::from_utf8(&line).map_err(|_| "invalid SSE text")?);
            line.clear();
            for frame in frames {
                let event: Value =
                    serde_json::from_str(&frame.data).map_err(|_| "invalid OpenCode event")?;
                let _ = rpc::normalize_v1_event_with_state(session, &event, &mut acc);
                let p = &event["properties"];
                match event["type"].as_str() {
                    Some("session.idle") if p["sessionID"] == session => {
                        reply.flush(state, true).await?;
                        return Ok(());
                    }
                    Some("session.status")
                        if p["sessionID"] == session && p["status"]["type"] == "idle" =>
                    {
                        reply.flush(state, true).await?;
                        return Ok(());
                    }
                    Some("session.error") if p["sessionID"] == session => {
                        return Err("OpenCode execution failed");
                    }
                    Some("permission.asked") if p["sessionID"] == session => {
                        if let Some(req_id) = p["id"].as_str() {
                            let allow = if full(job) {
                                true
                            } else if job.access.read_only {
                                false
                            } else {
                                let label = p["permission"]
                                    .as_str()
                                    .or_else(|| p["title"].as_str())
                                    .unwrap_or("permission");
                                permission::ask(job, state, "opencode", &format!("OpenCode {label}"))
                                    .await?
                            };
                            let route = rpc::v1_routes::permission_reply(session, req_id, Some(&job.cwd));
                            let _ = send(
                                server
                                    .http
                                    .request(route.method.clone(), route.url_for(&server.origin))
                                    .json(&json!({"reply": if allow { "once" } else { "reject" }})),
                            )
                            .await;
                        }
                    }
                    Some("question.asked") if p["sessionID"] == session => {
                        if let Some(req_id) = p["id"].as_str() {
                            let route = rpc::v1_routes::question_reply(req_id, Some(&job.cwd));
                            let _ = send(
                                server
                                    .http
                                    .request(route.method.clone(), route.url_for(&server.origin))
                                    .json(&json!({"answers": []})),
                            )
                            .await;
                        }
                    }
                    Some("message.part.updated") => {
                        let part = &p["part"];
                        if part["sessionID"] != session || part["ignored"] == true {
                            continue;
                        }
                        let Some(id) = part["id"].as_str() else { continue };
                        let done = part["time"]["end"].is_number();
                        if part["type"] == "tool" || part["type"] == "reasoning" {
                            reply.v1_activity(state, id, part, None, done).await?;
                        } else if part["type"] == "text"
                            && let Some(val) = part["text"].as_str()
                        {
                            if !texts.contains_key(id) {
                                parts_order.push(id.to_owned());
                            }
                            texts.insert(id.to_owned(), val.to_owned());
                            reply.text.clear();
                            for k in &parts_order {
                                if let Some(t) = texts.get(k) {
                                    append(&mut reply.text, t)?;
                                }
                            }
                            reply.flush(state, done).await?;
                        }
                    }
                    Some("message.part.delta")
                        if p["sessionID"] == session && p["field"] == "text" =>
                    {
                        if let (Some(id), Some(delta)) =
                            (p["partID"].as_str(), p["delta"].as_str())
                        {
                            if !texts.contains_key(id) {
                                parts_order.push(id.to_owned());
                            }
                            append(texts.entry(id.to_owned()).or_default(), delta)?;
                            reply.text.clear();
                            for k in &parts_order {
                                if let Some(t) = texts.get(k) {
                                    append(&mut reply.text, t)?;
                                }
                            }
                            reply.flush(state, false).await?;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

pub(super) async fn stream_v1(mut stream:Response,session:&str,state:&mut Turn<'_>,reply:&mut Reply,request:impl std::future::Future<Output=Result<Value>>)->Result<Value> {
    tokio::pin!(request);
    let mut decoder=rpc::SseDecoder::new();
    let mut line=Vec::new();
    let mut size=0;
    let mut assistants=HashSet::new();
    let mut parts=HashMap::new();
    let mut texts:Vec<String>=Vec::new();
    loop {
        // Only race network reads: dropping a pending projection write loses its receipt.
        let chunk = tokio::select! {
            response = &mut request => return response,
            chunk = stream.chunk() => match chunk {
                Ok(Some(bytes)) => bytes,
                _ => return request.await,
            }
        };
        for bytes in chunk.split_inclusive(|b| *b==b'\n') {
            size+=bytes.len();
            if size>LIMIT{return Err("OpenCode event too large");}
            line.extend_from_slice(bytes);
            if !line.ends_with(b"\n"){continue;}
            if line==b"\n" || line==b"\r\n" {size=0;}
            let frames=decoder.push(std::str::from_utf8(&line).map_err(|_|"invalid SSE text")?);
            line.clear();
            for frame in frames {
                let event:Value=serde_json::from_str(&frame.data).map_err(|_|"invalid OpenCode event")?;
                let p=&event["properties"];
                if event["type"]=="message.updated" && p["info"]["sessionID"]==session && p["info"]["role"]=="assistant" && let Some(id)=p["info"]["id"].as_str(){assistants.insert(id.to_owned());continue;}
                let snapshot=event["type"]=="message.part.updated";
                if !snapshot && (event["type"]!="message.part.delta" || p["field"]!="text"){continue;}
                let part=if snapshot {&p["part"]}else{p};
                if part["sessionID"]!=session || !part["messageID"].as_str().is_some_and(|id|assistants.contains(id)) || part["ignored"]==true {continue;}
                let Some(id)=part[if snapshot{"id"}else{"partID"}].as_str() else {continue};
                if snapshot && part["type"]=="tool" {
                    reply.v1_activity(state,id,part,None,false).await?;
                    continue;
                }
                if snapshot && matches!(part["type"].as_str(),Some("text"|"reasoning")) && !parts.contains_key(id){
                    if parts.len()>=16384{return Err("too many OpenCode parts");}
                    parts.insert(id.to_owned(),(texts.len(),part["type"]=="reasoning"));
                    texts.push(String::new());
                }
                let Some(&(index,reasoning))=parts.get(id) else {continue};
                let done=part["time"]["end"].is_number();
                if reasoning {
                    reply.v1_activity(state,id,part,Some(&p["delta"]),done).await?;
                }else{
                    if let Some(value)=part["text"].as_str(){texts[index]=value.to_owned();}
                    else if let Some(delta)=p["delta"].as_str(){append(&mut texts[index],delta)?;}
                    reply.text.clear();
                    for text in &texts {append(&mut reply.text,text)?;}
                    reply.flush(state,done).await?;
                }
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Reply {
    execution: Option<String>,
    started: bool,
    parts: HashSet<(String, u64)>,
    active: Option<((String,u64),usize)>,
    pub(super) text: String,
    published: Option<Instant>,
    items:HashMap<String,(usize,Value,Option<Instant>)>,
}

impl Reply {
    pub(super) async fn v1_activity(&mut self,state:&mut Turn<'_>,id:&str,part:&Value,delta:Option<&Value>,done:bool)->Result {
        if part["type"]=="tool" {
            let tool=&part["state"];
            let kind=match tool["status"].as_str(){Some("completed")=>"session.tool.success",Some("error")=>"session.tool.failed",_=>"session.tool.called"};
            self.activity(state,kind,&json!({"id":id,"name":part["tool"],"input":tool["input"],"output":tool.get("output").unwrap_or(&tool["error"])})).await?;
        } else if part["type"]=="reasoning" || delta.is_some() {
            self.activity(state,if done{"session.reasoning.ended"}else{"session.reasoning.delta"},&json!({"assistantMessageID":id,"ordinal":0,"text":part["text"],"delta":delta})).await?;
        }
        Ok(())
    }
    pub(super) fn observe(&mut self, kind: &str, data: &Value) -> Result<bool> {
        if let (Some(active), Some(incoming)) = (&self.execution, data["executionID"].as_str())
            && incoming != active
        {
            return Err("OpenCode execution changed");
        }
        match kind {
            "session.execution.started" => {
                self.started = true;
                self.execution = data["executionID"].as_str().map(str::to_owned);
            }
            "session.text.delta" | "session.text.ended" => {
                let id = data["assistantMessageID"].as_str().ok_or("missing OpenCode message id")?;
                let ordinal = data["ordinal"].as_u64().ok_or("missing OpenCode part ordinal")?;
                let key=(id.to_owned(),ordinal);
                if self.parts.contains(&key){return Ok(false);}
                if self.parts.len() >= 16384 {return Err("too many OpenCode parts");}
                let (current,start)=self.active.get_or_insert_with(||(key.clone(),self.text.len()));
                if current!=&key {return Err("overlapping OpenCode text parts");}
                if kind=="session.text.delta" {
                    append(&mut self.text,data["delta"].as_str().ok_or("missing OpenCode delta")?)?;
                } else {
                    let text=data["text"].as_str().ok_or("missing OpenCode text")?;
                    self.text.truncate(*start);
                    append(&mut self.text,text)?;
                    self.parts.insert(key);
                    self.active=None;
                }
            }
            "session.execution.succeeded" if self.started || !self.parts.is_empty() || self.active.is_some()=>return Ok(true),
            "session.execution.failed" | "session.error" => return Err("OpenCode execution failed"),
            "session.execution.interrupted" => return Err("interrupted"),
            _ => {}
        }
        Ok(false)
    }

    pub(super) async fn flush(&mut self,state:&mut Turn<'_>,force:bool)->Result {
        if self.text.is_empty() || (!force && self.published.is_some_and(|t|t.elapsed()<Duration::from_millis(80))) {return Ok(());}
        if state.messages.is_empty(){state.messages.push((format!("opencode:{}",state.turn_id.as_deref().unwrap_or_default()),String::new()));}
        if state.messages[0].1!=self.text {
            state.messages[0].1.clone_from(&self.text);
            state.partial(0).await.map_err(|_|"Cannot publish OpenCode text")?;
            self.published=Some(Instant::now());
        }
        Ok(())
    }

    pub(super) async fn activity(&mut self,state:&mut Turn<'_>,kind:&str,data:&Value)->Result {
        let reasoning=kind.starts_with("session.reasoning.");
        let key=if reasoning {format!("reason:{}:{}",data["assistantMessageID"],data["ordinal"])} else {format!("tool:{}",data["id"].as_str().ok_or("missing tool id")?)};
        let next=self.items.len();
        if next>=16384 {return Err("too many OpenCode activities");}
        let (index,item,last)=self.items.entry(key).or_insert_with(||(next,if reasoning {json!({"type":"reasoning","text":""})}else{json!({"type":"dynamic_tool","toolName":null,"input":null})},None));
        let done=matches!(kind,"session.tool.success"|"session.tool.failed"|"session.reasoning.ended");
        if matches!(item["status"].as_str(),Some("completed"|"failed")) {return Ok(());}
        item["status"]=json!(if kind=="session.tool.failed" {"failed"}else if done {"completed"}else{"running"});
        if reasoning {
            item["streaming"]=json!(!done);
            if let Some(s)=data["text"].as_str(){item["text"]=json!(s);}
            else if let Some(delta)=data["delta"].as_str() && let Value::String(text)=&mut item["text"] {append(text,delta)?;}
            if !done && last.is_some_and(|t|t.elapsed()<Duration::from_millis(80)){return Ok(());}
        } else {
            if data["name"].is_string(){item["toolName"]=data["name"].clone();}
            if let Some(input)=data.get("input"){item["input"]=input.clone();}
            if let Some(output)=data.get("output").or_else(||data.get("error")).or_else(||data.get("metadata")){item["output"]=output.clone();}
        }
        *last=Some(Instant::now());
        state.activity(*index,item.clone()).await
    }
}
