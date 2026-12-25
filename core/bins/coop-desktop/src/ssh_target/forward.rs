//! @layer L4
//! @purpose SSH loopback port forwarding with short-lock ownership and zombie-free child reaping.
//! @invariants Never holds `ssh.active` lock across `Tunnel::open` or network I/O; always emits UI updates.
//! @public-surface forward, emit_forward_snapshot

use super::*;

fn list(active: &mut HashMap<Key, Tunnel>) -> Value {
    let mut rows = Vec::new();
    for tunnel in active.values_mut() {
        tunnel
            .forwards
            .retain(|_, forward| matches!(forward.child.try_wait(), Ok(None)));
        for (remote, forward) in &tunnel.forwards {
            rows.push(json!({"environmentId": tunnel.environment, "remotePort": remote, "localPort": forward.port}));
        }
    }
    rows.sort_by_key(|row| row["localPort"].as_u64());
    Value::Array(rows)
}

impl LiveDesktopHostPort {
    pub(super) async fn emit_forward_snapshot(&self) -> Result<(), String> {
        let snapshot = {
            let mut active = self.ssh.active.lock().await;
            list(&mut active)
        };
        self.emit_event(PORT_FORWARD_CHANGE_CHANNEL, &snapshot)
            .map_err(|err| err.to_string())
    }

    pub(super) async fn forward(&self, program: &Path, channel: &str, p: &Value) -> Response {
        if channel == PORT_FORWARD_LIST_CHANNEL {
            let mut active = self.ssh.active.lock().await;
            return Ok(list(&mut active));
        }
        let id = p["environmentId"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("Missing environment ID.")?;
        let local = id == self.runtime_state.read().environment_id;
        if channel == PORT_FORWARD_SHARES_LOOPBACK_CHANNEL {
            return Ok(json!(local));
        }
        if local {
            return Err("Local ports already share loopback.".into());
        }
        let port = p["remotePort"]
            .as_u64()
            .and_then(|v| u16::try_from(v).ok())
            .filter(|v| *v != 0)
            .ok_or("Invalid remote port.")?;
        if channel == PORT_FORWARD_STOP_CHANNEL {
            let removed = {
                let mut active = self.ssh.active.lock().await;
                let mut matches = active.values_mut().filter(|t| t.environment == id);
                let owner = matches.next().ok_or("SSH environment is not connected.")?;
                if matches.next().is_some() {
                    return Err("Multiple SSH targets for this environment.".into());
                }
                owner.forwards.remove(&port)
            };
            if let Some(mut old) = removed {
                reap_child(&mut old.child).await;
            }
            self.emit_forward_snapshot().await?;
            return Ok(Value::Null);
        }
        let (owner_key, target, base) = {
            let mut active = self.ssh.active.lock().await;
            let mut keys: Vec<Key> = active
                .iter()
                .filter(|(_, t)| t.environment == id)
                .map(|(k, _)| k.clone())
                .collect();
            if keys.is_empty() {
                return Err("SSH environment is not connected.".into());
            }
            if keys.len() > 1 {
                return Err("Multiple SSH targets for this environment.".into());
            }
            let key = keys.remove(0);
            let Some(owner) = active.get_mut(&key) else {
                return Err("SSH environment is not connected.".into());
            };
            if !matches!(owner.child.try_wait(), Ok(None)) {
                return Err("SSH session closed.".into());
            }
            if let Some(old) = owner.forwards.get_mut(&port)
                && matches!(old.child.try_wait(), Ok(None))
            {
                return Ok(json!({"environmentId": id, "remotePort": port, "localPort": old.port}));
            }
            (key, owner.target.clone(), owner.base())
        };
        let descriptor = http::request(
            FETCH_SSH_ENVIRONMENT_DESCRIPTOR_CHANNEL,
            &json!({"httpBaseUrl": base}),
        )
        .await?;
        if descriptor["environmentId"].as_str() != Some(id) {
            return Err("SSH environment changed.".into());
        }
        let tunnel = Tunnel::open(program, &target, self, Some(port)).await?;
        let record = json!({"environmentId": id, "remotePort": port, "localPort": tunnel.port});
        let outcome = {
            let mut active = self.ssh.active.lock().await;
            match active.get_mut(&owner_key) {
                Some(owner) if owner.environment == id => {
                    if let Some(existing) = owner.forwards.get_mut(&port)
                        && matches!(existing.child.try_wait(), Ok(None))
                    {
                        Ok((
                            json!({"environmentId": id, "remotePort": port, "localPort": existing.port}),
                            Some(tunnel),
                            None,
                        ))
                    } else {
                        owner.forwards.insert(port, tunnel);
                        Ok((record, None, Some(list(&mut active))))
                    }
                }
                _ => Err((tunnel, "SSH environment is not connected.")),
            }
        };
        match outcome {
            Ok((res, duplicate, snapshot)) => {
                if let Some(mut extra) = duplicate {
                    reap_child(&mut extra.child).await;
                }
                if let Some(snap) = snapshot {
                    self.emit_event(PORT_FORWARD_CHANGE_CHANNEL, &snap)
                        .map_err(|err| err.to_string())?;
                }
                Ok(res)
            }
            Err((mut orphan, msg)) => {
                reap_child(&mut orphan.child).await;
                Err(msg.into())
            }
        }
    }
}
