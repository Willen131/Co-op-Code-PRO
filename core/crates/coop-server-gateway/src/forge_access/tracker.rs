use super::*;
use coop_sqlite::SqliteKernel;

const SLOT: &str = "issue-tracker-bGluZWFy-token";

fn descriptor() -> Value {
    json!({"tracker":"linear","displayName":"Linear","host":"linear.app","scopeNoun":"team",
        "credential":{"label":"Personal API key","helpUrl":"https://linear.app/settings/account/security"},
        "connected":false,"account":null,"detail":null,"scopes":[]})
}

async fn probe(service: &ForgeAccess, token: &str) -> Output {
    if token.len() > 4096 || token.chars().any(char::is_control) {
        return Err(invalid());
    }
    let request=service.http()?.post(&service.urls.linear).header("Authorization",token).json(&json!({
        "query":"query CoopViewer{viewer{id displayName name email} organization{urlKey} teams(first:250){nodes{id key name}}}"
    }));
    let reply = response(request).await?;
    if reply.get("errors").is_some() {
        return Err(failed());
    }
    let data = &reply["data"];
    let mut row = descriptor();
    let account = ["displayName", "name", "email", "id"]
        .iter()
        .find_map(|k| text(&data["viewer"], k).ok())
        .ok_or_else(failed)?;
    let scopes = data["teams"]["nodes"]
        .as_array()
        .ok_or_else(failed)?
        .iter()
        .map(|v| Ok(json!({"key":text(v,"key")?,"name":text(v,"name")?})))
        .collect::<Result<Vec<_>>>()?;
    row["connected"] = json!(true);
    row["account"] = json!(account);
    row["workspace"] = json!(text(&data["organization"], "urlKey")?);
    row["scopes"] = json!(scopes);
    Ok(row)
}

fn bind(db: &SqliteKernel, p: &Value) -> Output {
    let project = text(p, "projectId")?.to_owned();
    let binding = p.get("binding").ok_or_else(invalid)?;
    let scope = if binding.is_null() {
        None
    } else {
        if binding["tracker"] != "linear" {
            return Err(invalid());
        }
        Some(text(binding, "scope")?.to_owned())
    };
    db.submit_write(move|tx|{
        if let Some(scope)=scope{
            let changed=tx.execute("INSERT INTO issue_tracker_bindings(project_id,tracker,scope,updated_at)
                SELECT project_id,'linear',?2,strftime('%Y-%m-%dT%H:%M:%fZ','now') FROM projection_projects WHERE project_id=?1 AND deleted_at IS NULL
                ON CONFLICT(project_id) DO UPDATE SET tracker='linear',scope=excluded.scope,updated_at=excluded.updated_at",
                (&project,scope))?;
            if changed!=1{return Err(coop_sqlite::SqliteError::WriteRejected{reason:"project not found".into()});}
        }else{tx.execute("DELETE FROM issue_tracker_bindings WHERE project_id=?1",[project])?;}
        Ok(Value::Null)
    }).map_err(|_|failed())
}

pub(super) async fn execute(
    service: &ForgeAccess,
    method: &str,
    p: &Value,
    store: &ServerSecretStore,
    db: &SqliteKernel,
) -> Output {
    match method {
        "issueTrackers.bindProject" => bind(db, p),
        "issueTrackers.connect" if p["tracker"] == "linear" => {
            if p.get("token") == Some(&Value::Null) {
                let previous = store.get(SLOT).map_err(|_| failed())?;
                store.delete(SLOT).map_err(|_| failed())?;
                if db
                    .submit_write(|tx| {
                        Ok(tx.execute(
                            "DELETE FROM issue_tracker_bindings WHERE tracker='linear'",
                            [],
                        )?)
                    })
                    .is_err()
                {
                    if let Some(old) = previous {
                        store.set(SLOT, old.expose_secret()).map_err(|_| failed())?;
                    }
                    return Err(failed());
                }
                return Ok(descriptor());
            }
            let token = text(p, "token")?;
            let status = probe(service, token).await?;
            store.set(SLOT, token.as_bytes()).map_err(|_| failed())?;
            Ok(status)
        }
        "issueTrackers.list" => {
            let status = if let Some(secret) = store.get(SLOT).map_err(|_| failed())? {
                let token = std::str::from_utf8(secret.expose_secret()).map_err(|_| failed())?;
                probe(service, token).await.unwrap_or_else(|_| {
                    let mut row = descriptor();
                    row["connected"] = json!(true);
                    row["detail"] = json!("Linear could not verify the stored credential.");
                    row
                })
            } else {
                descriptor()
            };
            let bindings=db.read(|db|{
                let mut stmt=db.prepare("SELECT project_id,tracker,scope FROM issue_tracker_bindings")?;
                let mut bindings=json!({});
                let mut rows=stmt.query([])?;
                while let Some(row)=rows.next()?{
                    bindings[row.get::<_,String>(0)?]=json!({"tracker":row.get::<_,String>(1)?,"scope":row.get::<_,String>(2)?});
                }
                Ok(bindings)
            }).map_err(|_|failed())?;
            Ok(json!({"trackers":[status],"bindings":bindings}))
        }
        _ => Err(invalid()),
    }
}
