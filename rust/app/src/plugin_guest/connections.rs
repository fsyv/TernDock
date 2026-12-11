use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, EventTarget, Manager, WebviewWindow, ipc::Channel};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    InstalledPlugin, Plugins,
    extensions::validate,
    field,
    runtime::Guest,
    streams::{Reader, Streams, WINDOW, Writer},
};
use crate::terminal::{self, TerminalEvent, flow::OutputFlow};

type Key = (String, String);
type Sessions = HashMap<Key, Arc<Connection>>;

#[derive(Default)]
pub(super) struct Connections {
    sessions: Mutex<Sessions>,
    starting: Mutex<HashSet<Key>>,
}

struct Startup<'a> {
    starting: &'a Mutex<HashSet<Key>>,
    key: Key,
}

impl Drop for Startup<'_> {
    fn drop(&mut self) {
        self.starting.lock().unwrap().remove(&self.key);
    }
}

struct Connection {
    provider: String,
    plugin: InstalledPlugin,
    revision: String,
    connection_id: String,
    guest: Arc<Guest>,
    writer: Writer,
    flow: Arc<OutputFlow>,
    closing: CancellationToken,
    epoch: Option<u64>,
}

impl Connections {
    fn reserve(&self, owner: &str, id: &str) -> Result<Startup<'_>, String> {
        let key = (owner.into(), id.into());
        let mut starting = self.starting.lock().unwrap();
        if self.sessions.lock().unwrap().contains_key(&key) || !starting.insert(key.clone()) {
            return Err("Plugin terminal session already exists".into());
        }
        Ok(Startup {
            starting: &self.starting,
            key,
        })
    }

    pub(super) fn close(&self, window: Option<&str>, plugin: Option<&str>) {
        let mut sessions = self.sessions.lock().unwrap();
        sessions.retain(|(owner, _), session| {
            if window.is_some_and(|window| owner != window)
                || plugin.is_some_and(|id| id != session.plugin.id)
            {
                return true;
            }
            session.closing.cancel();
            false
        });
    }

    fn get(&self, owner: &str, id: &str) -> Option<Arc<Connection>> {
        self.sessions
            .lock()
            .unwrap()
            .get(&(owner.into(), id.into()))
            .cloned()
            .filter(|session| !session.closing.is_cancelled())
    }
}

pub(crate) fn output_flow(app: &AppHandle, owner: &str, id: &str) -> Option<Arc<OutputFlow>> {
    app.try_state::<Plugins>()?
        .connections
        .get(owner, id)
        .map(|session| session.flow.clone())
}

#[tauri::command]
pub async fn start_plugin_connection(
    window: WebviewWindow,
    options: Value,
    output: Channel<TerminalEvent>,
) -> Result<Value, String> {
    let host = window
        .try_state::<Plugins>()
        .ok_or("Plugin host is unavailable")?;
    let request_id = field(&options, "requestId")?;
    let request = host.extensions.register(window.label(), request_id)?;
    tokio::select! {
        biased;
        _ = request.token.cancelled() => Err("Plugin connection request was cancelled".into()),
        result = start(&host, &window, &options, output) => result,
    }
}

async fn start(
    host: &Plugins,
    window: &WebviewWindow,
    options: &Value,
    output: Channel<TerminalEvent>,
) -> Result<Value, String> {
    use crate::app_lock::AppLock;
    let app = window.app_handle();
    app.state::<AppLock>().require_unlocked()?;
    let provider_id = field(options, "providerId")?;
    let id = field(options, "sessionId")?;
    if id.len() > 128 || id.contains('\0') {
        return Err("Plugin connection session ID is invalid".into());
    }
    let startup = host.connections.reserve(window.label(), id)?;
    let dimensions = |name: &str| {
        options[name]
            .as_u64()
            .filter(|value| (1..=16_384).contains(value))
            .ok_or("Plugin connection dimensions are invalid")
    };
    let columns = dimensions("columns")?;
    let rows = dimensions("rows")?;
    let deadline = options["deadlineMs"].as_u64().unwrap_or(30_000);
    if !(1..=300_000).contains(&deadline) {
        return Err("Extension Provider deadline is invalid".into());
    }
    let (plugin, definition) = host.extension_provider("connection", provider_id)?;
    let revision = host.permissions.revision(&plugin);
    let config = options
        .get("configuration")
        .cloned()
        .unwrap_or_else(|| json!({}));
    if let Some(schema) = definition.get("configurationSchema") {
        jsonschema::draft202012::options()
            .offline()
            .build(schema)
            .map_err(super::error)?
            .validate(&config)
            .map_err(|error| {
                format!("Provider configuration failed host schema validation: {error}")
            })?;
    }
    let credential = if options["authenticationProviderId"].as_str().is_some() {
        host.authenticate(window, options, &plugin.id).await?
    } else {
        options["credential"].clone()
    };
    host.authorize_resource(
        app,
        window.label(),
        &plugin,
        ("provider.connection", provider_id),
        "Open a plugin terminal connection",
        None,
    )
    .await?;
    let guest = {
        let _guard = host.mutation.lock().await;
        host.assert_extension(app, &plugin, &revision)?;
        host.ensure(app, plugin.clone()).await?
    };
    let operation = format!("connection:{}", Uuid::new_v4());
    let input_id = format!("{operation}:input");
    let mut reader = Streams::expect(guest.peer(), format!("{operation}:output"))?;
    let mut payload = json!({"operationId": operation, "configuration": config,
        "columns": columns, "rows": rows, "inputStreamId": input_id, "outputStreamId": format!("{operation}:output"),
        "windowBytes": WINDOW});
    if !credential.is_null() {
        payload["credential"] = credential;
    }
    if let Some(id) = options.get("authenticationProviderId") {
        payload["authenticationProviderId"] = id.clone();
    }
    let activate = call_provider(&guest, "connection", provider_id, "open", payload, deadline);
    tokio::pin!(activate);
    let early = {
        let receive = tokio::time::timeout(Duration::from_millis(deadline), reader.opened());
        tokio::pin!(receive);
        tokio::select! {
        received = &mut receive => { received.map_err(|_| "Plugin connection output did not open")??; None },
        result = &mut activate => { let response = result?; receive.await.map_err(|_| "Plugin connection output did not open")??; Some(response) },
        }
    };
    let writer = Streams::open(guest.peer(), input_id)?;
    let flow = OutputFlow::new(window.label(), output, "start_plugin_connection");
    let closing = CancellationToken::new();
    let pump = Pump {
        flow: flow.clone(),
        closing: closing.clone(),
        task: None,
    };
    let mut pump = pump.start(reader);
    let opened = match early {
        Some(value) => value,
        None => activate.await?,
    };
    if pump.task.as_ref().is_some_and(|task| task.is_finished()) {
        return Err("Plugin connection output closed during startup".into());
    }
    validate("ConnectionOpenResult", &opened)?;
    host.assert_extension(app, &plugin, &revision)?;
    let connection_id = field(&opened, "connectionId")?.to_owned();
    let session = Arc::new(Connection {
        provider: provider_id.into(),
        plugin,
        revision,
        connection_id,
        guest: guest.clone(),
        writer,
        flow,
        closing,
        epoch: options["bootEpoch"].as_u64(),
    });
    let key = startup.key.clone();
    host.connections
        .sessions
        .lock()
        .unwrap()
        .insert(key.clone(), session.clone());
    let app = app.clone();
    let task = pump.task.take().expect("plugin terminal output task");
    tauri::async_runtime::spawn(async move {
        let reason = if task.await.is_ok_and(|result| result.is_ok()) {
            "completed"
        } else {
            "error"
        };
        session.closing.cancel();
        session.flow.finish_local_output();
        let host = app.state::<Plugins>();
        let mut sessions = host.connections.sessions.lock().unwrap();
        if sessions
            .get(&key)
            .is_some_and(|current| Arc::ptr_eq(current, &session))
        {
            sessions.remove(&key);
        }
        drop(sessions);
        let _ = session.flow.event(TerminalEvent::Exit {
            session_id: key.1.clone(),
            exit_code: None,
            reason,
        });
        let _ = app.emit_to(
            EventTarget::webview_window(&key.0),
            "netcatty:plugins:connection-closed",
            json!({"sessionId": key.1, "reason": reason}),
        );
    });
    Ok(
        json!({"sessionId": id, "providerId": provider_id, "status": opened["status"],
        "diagnostics": opened.get("diagnostics").cloned().unwrap_or_else(|| json!([]))}),
    )
}

struct Pump {
    flow: Arc<OutputFlow>,
    closing: CancellationToken,
    task: Option<tokio::task::JoinHandle<Result<(), String>>>,
}

impl Pump {
    fn start(mut self, mut reader: Reader) -> Self {
        let flow = self.flow.clone();
        let closing = self.closing.clone();
        self.task = Some(tokio::spawn(async move {
            let mut bytes = Vec::new();
            loop {
                let next = tokio::select! {
                    biased;
                    _ = closing.cancelled() => return Ok(()),
                    next = reader.read() => next?,
                };
                let eof = next.is_none();
                if let Some(next) = next {
                    bytes.extend(next);
                }
                let decoded = terminal::decode(&mut bytes, eof);
                let mut pending = (!decoded.is_empty()).then_some(decoded);
                while pending.is_some() {
                    let changed = flow.changed();
                    tokio::pin!(changed);
                    flow.send_pending(&mut pending)?;
                    if pending.is_some() {
                        tokio::select! { _ = closing.cancelled() => return Ok(()), _ = changed => {} }
                    }
                }
                if eof {
                    return Ok(());
                }
            }
        }));
        self
    }
}

impl Drop for Pump {
    fn drop(&mut self) {
        if self.task.is_some() {
            self.closing.cancel();
        }
    }
}

pub(super) async fn call_provider(
    guest: &Guest,
    kind: &str,
    provider: &str,
    operation: &str,
    payload: Value,
    deadline: u64,
) -> Result<Value, String> {
    let id = format!("provider-{}", Uuid::new_v4());
    let mut request = json!({"providerId": provider, "operation": operation, "requestId": id, "deadlineMs": deadline, "payload": payload});
    validate("ProviderRequest", &request)?;
    if serde_json::to_vec(&request).map_err(super::error)?.len() > 128 * 1024 {
        return Err("Plugin connection request is too large".into());
    }
    request["kind"] = json!(kind);
    let reply = guest.provide(request, deadline).await?;
    validate("ProviderResult", &reply)?;
    if reply["requestId"] != id {
        return Err("Plugin connection request ID did not match".into());
    }
    if reply["status"] != "ok" {
        return Err(reply["error"]["message"]
            .as_str()
            .unwrap_or("Plugin connection failed")
            .into());
    }
    Ok(reply["result"].clone())
}

#[tauri::command]
pub async fn write_plugin_connection(
    window: WebviewWindow,
    session_id: String,
    bytes: Vec<u8>,
) -> Result<(), String> {
    let host = window
        .try_state::<Plugins>()
        .ok_or("Plugin host is unavailable")?;
    let session = host
        .connections
        .get(window.label(), &session_id)
        .ok_or("Plugin connection session was not found")?;
    host.assert_extension(window.app_handle(), &session.plugin, &session.revision)?;
    tokio::select! {
        biased;
        _ = session.closing.cancelled() => Err("Plugin connection closed".into()),
        result = session.writer.write(&bytes) => result,
    }
}

#[tauri::command]
pub async fn control_plugin_connection(
    window: WebviewWindow,
    session_id: String,
    operation: String,
    payload: Value,
    boot_epoch: Option<u64>,
) -> Result<Value, String> {
    let host = window
        .try_state::<Plugins>()
        .ok_or("Plugin host is unavailable")?;
    let Some(session) = host.connections.get(window.label(), &session_id) else {
        return if operation == "close" {
            Ok(Value::Null)
        } else {
            Err("Plugin connection session was not found".into())
        };
    };
    if operation == "close" && boot_epoch.is_some() && boot_epoch != session.epoch {
        return Ok(Value::Null);
    }
    host.assert_extension(window.app_handle(), &session.plugin, &session.revision)?;
    let mut data = json!({"connectionId": session.connection_id});
    let definition = match operation.as_str() {
        "close" | "reconnect" => "ConnectionControlResult",
        "resize" => {
            for name in ["columns", "rows"] {
                let length = payload[name]
                    .as_u64()
                    .filter(|value| (1..=16_384).contains(value))
                    .ok_or("Plugin connection dimensions are invalid")?;
                data[name] = json!(length);
            }
            "ConnectionControlResult"
        }
        "signal" => {
            let signal = field(&payload, "signal")?;
            if !matches!(signal, "interrupt" | "terminate" | "kill" | "eof" | "break") {
                return Err("Invalid plugin terminal signal".into());
            }
            data["signal"] = json!(signal);
            "ConnectionControlResult"
        }
        "getStatus" => "ConnectionStatusResult",
        _ => return Err("Unknown plugin connection control".into()),
    };
    let result = if operation == "close" {
        session.closing.cancel();
        let _ = session.writer.finish().await;
        call_provider(
            &session.guest,
            "connection",
            &session.provider,
            &operation,
            data,
            5_000,
        )
        .await
    } else {
        tokio::select! {
            biased;
            _ = session.closing.cancelled() => Err("Plugin connection closed".into()),
            result = call_provider(&session.guest, "connection", &session.provider, &operation, data, 30_000) => result,
        }
    }?;
    validate(definition, &result)?;
    Ok(result)
}
