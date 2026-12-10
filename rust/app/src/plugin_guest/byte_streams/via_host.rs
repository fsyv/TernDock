use std::time::Duration;

use serde_json::{Value, json};
use tauri::{AppHandle, Manager};
use tokio::{sync::oneshot, time::timeout};

use crate::ssh::desktop::{PluginTunnel, open_plugin_tunnel};

use super::{
    Endpoint, GuestError, HOST_PERMISSION, InstalledPlugin, Plugins, ReadyStream, Reservation,
    Socket, declarations, denied, failure, field, tls,
};

pub(super) struct Request<'a> {
    pub(super) app: &'a AppHandle,
    pub(super) plugin: &'a InstalledPlugin,
    pub(super) runtime: &'a str,
    pub(super) revision: &'a str,
}

pub(super) struct ReadyHost {
    pub(super) tunnel: PluginTunnel,
    pub(super) binding: Option<String>,
    pub(super) completed: oneshot::Sender<()>,
}

pub(super) async fn connect(
    host: &Plugins,
    request: Request<'_>,
    params: &Value,
    endpoint: &Endpoint,
    reservation: &Reservation,
) -> Result<Option<ReadyStream>, GuestError> {
    let Request {
        app,
        plugin,
        runtime,
        revision,
    } = request;
    if !declarations(plugin).any(|(name, resources)| {
        name == HOST_PERMISSION
            && (resources.is_empty() || resources.iter().any(|item| item == "*"))
    }) {
        return Err(denied());
    }
    let modes = host.read_values(&host.file(plugin, "permissions"))?;
    let mode = modes
        .get(HOST_PERMISSION)
        .and_then(Value::as_str)
        .unwrap_or("ask");
    if mode == "deny" {
        return Err(denied());
    }

    let window = app
        .get_webview_window("main")
        .ok_or_else(|| failure(-32014, "Host streams require the focused main window"))?;
    let binding = params["hostBindingToken"].as_str();
    let (target, host_id) = if let Some(token) = binding {
        reservation.bind(token)?;
        let id = host.bound_stream_host(plugin, token, &endpoint.name)?;
        (json!({"resourceId":id, "revision":"durable"}), id)
    } else {
        let target = host.vault_hosts.target(plugin, runtime, params)?;
        let id = field(&target, "resourceId")?.to_owned();
        (target, id)
    };
    let active = || {
        host.assert_extension(app, plugin, revision)?;
        if !window.is_visible().unwrap_or(false)
            || !window.is_focused().unwrap_or(false)
            || app.get_webview_window(runtime).is_none()
            || reservation.stop.is_cancelled()
        {
            return Err(
                "Host stream authorization was revoked or the main window lost focus".into(),
            );
        }
        if let Some(token) = binding {
            if host.bound_stream_host(plugin, token, &endpoint.name)? != host_id {
                return Err("SSH tunnel binding changed during review".into());
            }
        } else if host.vault_hosts.target(plugin, runtime, params)? != target {
            return Err("Saved SSH host changed during review".into());
        }
        Ok(())
    };
    let mut normalized = params.clone();
    normalized["kind"] = json!("network.stream.connectViaHost");
    normalized["endpoint"] = json!(endpoint.name);
    let mut event = json!({
        "request":normalized, "permissionMode":mode, "vaultTarget":target,
        "phase":if binding.is_some() { "commit" } else { "request" }
    });
    if binding.is_some() {
        event["durableHostId"] = json!(host_id);
        event["autoCommit"] = json!(true);
    }
    let Some(approved) = host
        .interactions
        .review_host_stream(&window, plugin, event, active)
        .await?
    else {
        return Ok(None);
    };
    let super::super::interactions::HostStreamCommit {
        options,
        output,
        mut completed,
    } = approved.commit;

    let dial = async {
        let (socket, tunnel) = open_plugin_tunnel(
            window.clone(),
            options,
            output,
            &host_id,
            &endpoint.host,
            endpoint.port,
        )
        .await
        .map_err(|_| {
            failure(
                -32014,
                "The selected SSH server or destination could not be connected",
            )
        })?;
        let socket = if endpoint.tls {
            let handshake = tls::connect(socket, endpoint, &Value::Null)
                .await
                .map_err(|message| failure(-32007, message))?;
            Socket::Tls(Box::new(handshake.socket))
        } else {
            Socket::Plain(socket)
        };
        Ok::<_, GuestError>((socket, tunnel))
    };
    let (socket, tunnel) = tokio::select! {
        biased;
        _ = completed.closed() => return Err(failure(-32001, "Host stream review was cancelled")),
        result = timeout(Duration::from_secs(120), dial) => {
            result.map_err(|_| failure(-32004, "Host stream connection timed out"))??
        }
    };
    active()?;
    let binding = if let Some(token) = binding {
        Some(token.to_owned())
    } else if approved.remember {
        let token = host.bind_stream_host(plugin, &host_id, &endpoint.name, revision)?;
        reservation.bind(&token)?;
        Some(token)
    } else {
        None
    };
    Ok(Some(ReadyStream {
        socket,
        hosted: Some(ReadyHost {
            binding,
            tunnel,
            completed,
        }),
    }))
}
