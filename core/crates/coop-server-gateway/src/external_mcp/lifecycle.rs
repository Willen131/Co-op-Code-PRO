//! A disabled desktop retains only the inputs for an authorized settings request.
//! No listener, controller, output store, or background task survives disable.
use super::*;
use crate::external_mcp::{ExternalMcpConfig, telemetry::ExternalMcpTelemetry};
use crate::ws_rpc_shell_store::ShellStore;

pub struct Registration {
    env_id: String,
    shell: Arc<ShellStore>,
    config: Arc<ExternalMcpConfig>,
    telemetry: Arc<ExternalMcpTelemetry>,
    file: PathBuf,
    slot: Mutex<Slot>,
}

#[derive(Default)]
struct Slot {
    closed: bool,
    live: Option<(Control, Runtime)>,
}

pub(super) fn controller(
    ctx: Arc<ExternalMcpContext>,
    file: PathBuf,
    prefs: Preferences,
) -> (Control, Runtime) {
    prefs.publish(&ctx);
    let checks = Checks {
        listener: "disabled",
        ..Default::default()
    };
    (
        Control {
            ctx,
            file,
            funnel: TailscaleFunnelController::system(),
        },
        Runtime {
            prefs,
            checks,
            dns: None,
            listener: None,
        },
    )
}

pub async fn install(
    ctx: Arc<ExternalMcpContext>,
    listener: Option<TcpListener>,
) -> Result<Arc<Registration>, GatewayError> {
    let file = ctx
        .shell
        .home_dir()
        .join("userdata/external-mcp-access.json");
    let prefs = Preferences::load(ctx.clone(), &file).await?;
    let registration = Arc::new(Registration {
        env_id: ctx.env_id.clone(),
        shell: ctx.shell.clone(),
        config: ctx.config.clone(),
        telemetry: ctx.telemetry.clone(),
        file: file.clone(),
        slot: Mutex::default(),
    });
    let mut slot = registration.slot.lock().await;
    ctx.state
        .auth
        .external_mcp
        .set(Arc::downgrade(&registration))
        .map_err(|_| unavailable())?;
    if prefs.listener_enabled || prefs.funnel_enabled {
        let (control, mut rt) = controller(ctx, file, prefs);
        control.restore(&mut rt, listener).await?;
        if rt.prefs.listener_enabled || rt.prefs.funnel_enabled {
            slot.live = Some((control, rt));
        }
    }
    drop(slot);
    Ok(registration)
}

impl Control {
    pub(super) async fn restore(
        &self,
        rt: &mut Runtime,
        listener: Option<TcpListener>,
    ) -> Result<(), GatewayError> {
        // Close a route left by an unclean exit before serving requests again.
        if rt.prefs.auto_close_funnel
            && rt.prefs.funnel_enabled
            && let Err(err) = self.disable(rt).await
        {
            rt.checks.funnel = diagnostic(&err);
            tracing::warn!(
                reason = rt.checks.funnel,
                "External MCP Funnel cleanup pending"
            );
            // A still-published proxy could immediately expose a rebound local socket.
            rt.checks.listener = "disabled";
            return Ok(());
        }
        if rt.prefs.listener_enabled {
            self.start(rt, listener).await?;
        }
        Ok(())
    }
}

pub async fn execute(state: &Arc<GatewayState>, body: Value) -> Result<Value, GatewayError> {
    if body["target"] != "geminiMcp" {
        return Err(invalid());
    }
    let cmd = serde_json::from_value(body).map_err(|_| invalid())?;
    let registration = state
        .auth
        .external_mcp
        .get()
        .and_then(Weak::upgrade)
        .ok_or_else(unavailable)?;
    let mut slot = registration.slot.lock().await;
    if slot.closed {
        return Err(unavailable());
    }
    let (control, rt) = match slot.live.as_mut() {
        Some(pair) => pair,
        None => {
            let ctx = Arc::new(ExternalMcpContext {
                env_id: registration.env_id.clone(),
                state: state.clone(),
                shell: registration.shell.clone(),
                config: registration.config.clone(),
                telemetry: registration.telemetry.clone(),
                access: Default::default(),
                diet: Default::default(),
            });
            let prefs = Preferences::load(ctx.clone(), &registration.file).await?;
            slot.live
                .insert(controller(ctx, registration.file.clone(), prefs))
        }
    };
    let result = change_and_view(control, rt, cmd).await;
    if !rt.running() && !rt.prefs.funnel_enabled {
        slot.live = None;
    }
    result
}

async fn change_and_view(
    control: &Control,
    rt: &mut Runtime,
    cmd: Command,
) -> Result<Value, GatewayError> {
    let pairing = control.change(rt, cmd).await?;
    let ctx = control.ctx.clone();
    let clients = spawn_blocking(move || grants::clients(&ctx))
        .await
        .map_err(|_| unavailable())?;
    let mut view = serde_json::to_value(&rt.prefs).map_err(|_| unavailable())?;
    view["target"] = json!("geminiMcp");
    view["listenerEnabled"] = json!(rt.running());
    view["localPort"] = json!(control.ctx.config.port);
    view["dnsName"] = json!(rt.dns);
    view["checks"] = json!(rt.checks);
    view["clients"] = json!(clients);
    view["logs"] = control.ctx.telemetry.logs();
    if let Some(pairing) = pairing {
        view["pairing"] = pairing;
    }
    Ok(view)
}

pub async fn shutdown(state: &Arc<GatewayState>) -> Result<(), GatewayError> {
    let Some(registration) = state.auth.external_mcp.get().and_then(Weak::upgrade) else {
        return Ok(());
    };
    let mut slot = registration.slot.lock().await;
    slot.closed = true;
    let Some((control, mut rt)) = slot.live.take() else {
        return Ok(());
    };
    let result = if rt.prefs.auto_close_funnel && rt.prefs.funnel_enabled {
        control.disable(&mut rt).await
    } else {
        Ok(())
    };
    rt.stop().await;
    control
        .ctx
        .shell
        .direct
        .shutdown(&control.ctx.shell)
        .await?;
    result
}
