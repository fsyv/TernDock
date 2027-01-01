//! The desktop-only stdio profile is discoverable even if Codex starts first.
//! Only the local tool descriptions are available offline. Every live request
//! still goes through the application's lock, scope, privacy and approval gates.
use super::{Discovery, discover, forward, read_line, rpc_error, write_reply};
use crate::external_mcp::{catalog::TOOLS, server::initialize};
use futures_util::{StreamExt, stream::FuturesUnordered};
use ring::digest::{SHA256, digest};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{self, BufReader},
    path::Path,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const ENVIRONMENT: &str = "get_environment";
const READ: &str = "remote_desktop_read_screen";
const ACT: &str = "remote_desktop_act";
const TEXT_FOCUS: &str = "A full desktop can switch windows between actions. Verify the focused field before typing. Send text without a trailing newline. If Enter or a click can submit or execute it, inspect the resulting window, field and text first, then submit in a separate call. Stop if focus changes or the image is stale.";

const FRAME_LIFETIME: Duration = Duration::from_secs(120);
const MAX_IN_FLIGHT: usize = 8;
const NEED_FRAME: &str = "Use remote_desktop_read_screen on this session before sending input.";
const CHANGED: &str =
    "Connection changed. Inspect the new screen before continuing. Do not replay input.";

struct Frame {
    connection: Uuid,
    capture_id: Option<String>,
    received: Instant,
    issued: u64,
}

#[derive(Default)]
struct Desktop {
    // No images, credentials or user input are retained. A frame can authorize
    // one batch on its exact connection, not another tab on the same host.
    observed: HashMap<String, Frame>,
    endpoint: Option<EndpointId>,
}

type EndpointId = (u16, [u8; 32]);

fn tools() -> Value {
    let mut tools = Vec::new();
    for tool in TOOLS.iter() {
        let name = tool.info["name"].as_str().unwrap_or_default();
        if !matches!(name, ENVIRONMENT | READ | ACT) {
            continue;
        }
        let mut info = tool.info.clone();
        if name == ENVIRONMENT {
            info["description"] = json!(
                "List connected TernDock RDP, VNC, Sunshine and authorized desktop extension sessions. Match the requested host and view.kind (desktop, display, application or window), then read by sessionId. Authorized streams may include recent view.stats. No local desktop or shell access."
            );
            info["inputSchema"] =
                json!({"type":"object","properties":{},"additionalProperties":false});
        } else {
            if let Some(description) = info["description"].as_str() {
                info["description"] = json!(format!("{description} For remote apps, use that window's own sessionId and frame coordinates."));
            }
            let schema = &mut info["inputSchema"];
            schema["properties"]["sessionId"]["description"] =
                json!("Exact connected sessionId from get_environment.");
            schema["required"] = if name == READ {
                json!(["sessionId"])
            } else {
                json!(["sessionId", "actions"])
            };
        }
        tools.push(info);
    }
    json!({"tools":tools})
}

impl Desktop {
    fn endpoint(&mut self, path: &Path) -> Result<Discovery, String> {
        let result = discover(path);
        let identity = result.as_ref().ok().map(|endpoint| {
            let mut hash = [0; 32];
            hash.copy_from_slice(digest(&SHA256, endpoint.token.as_bytes()).as_ref());
            (endpoint.port, hash)
        });
        if self.endpoint != identity {
            self.endpoint = identity;
            self.observed.clear();
        }
        result
    }

    fn prepare(&mut self, request: &mut Value) -> Result<(), String> {
        let params = request["params"]
            .as_object_mut()
            .ok_or("Missing desktop request parameters")?;
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match name {
            ENVIRONMENT => {
                params.insert("arguments".into(), json!({"desktopOnly":true}));
            }
            READ | ACT => {
                let input = name == ACT;
                let args = params
                    .get_mut("arguments")
                    .ok_or("Missing desktop arguments")?;
                let id = args["sessionId"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.trim() == *s && s.len() <= 256)
                    .ok_or("Specify the exact sessionId returned by get_environment.")?;
                // Consume on dispatch, including timeout, cancellation, or denied
                // approval. A failed refresh cannot leave an older frame usable.
                let frame = self.observed.remove(id);
                if input {
                    let frame = frame
                        .filter(|frame| frame.received.elapsed() < FRAME_LIFETIME)
                        .ok_or(NEED_FRAME)?;
                    args["connectionId"] = json!(frame.connection);
                    // Caller-supplied IDs must not override the last displayed
                    // capture, including when talking to an older host.
                    if let Some(capture_id) = frame.capture_id {
                        args["observedCaptureId"] = json!(capture_id);
                    } else if let Some(values) = args.as_object_mut() {
                        values.remove("observedCaptureId");
                    }
                }
            }
            _ => return Err("This TernDock connection only supports remote desktops.".into()),
        }
        Ok(())
    }

    fn observe(&mut self, issued: u64, request: &Value, reply: &Value) -> Result<(), String> {
        let Some(result) = reply.get("result") else {
            return Ok(());
        };
        if result["isError"] == true {
            return Ok(());
        }
        let meta: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap_or(""))
            .map_err(
                |_| "Invalid desktop response. Inspect the remote screen before continuing.",
            )?;
        if request["params"]["name"] == ENVIRONMENT {
            if meta["environment"] != "terndock-desktop" {
                return Err("Restart TernDock with the matching desktop MCP version.".into());
            }
            if let Some(hosts) = meta["hosts"].as_array() {
                // A host-list request can finish after a newer read or action.
                // Its snapshot must not invalidate a newer connection's frame.
                self.observed.retain(|id, frame| {
                    frame.received.elapsed() < FRAME_LIFETIME
                        && (frame.issued > issued
                            || hosts
                                .iter()
                                .any(|h| h["sessionId"] == *id && h["connected"] == true))
                });
            }
            return Ok(());
        }
        let args = &request["params"]["arguments"];
        let id = args["sessionId"].as_str().ok_or(NEED_FRAME)?;
        let action = request["params"]["name"] == ACT;
        if meta["sessionId"] != id {
            return Err(CHANGED.into());
        }
        let image = &result["content"][1];
        if action && image.is_null() {
            // Successful input with captureAfter=false or a failed capture
            // still has a valid receipt. Do not turn it into a retry.
            return Ok(());
        }
        let frame = if action { &meta["capture"] } else { &meta };
        if frame["sessionId"] != id || (action && frame["connectionId"] != args["connectionId"]) {
            return Err(CHANGED.into());
        }
        let connection = frame["connectionId"]
            .as_str()
            .and_then(|s| Uuid::parse_str(s).ok())
            .filter(|uuid| !uuid.is_nil())
            .ok_or(CHANGED)?;
        let capture_id = frame
            .get("captureId")
            .map(|value| {
                value
                    .as_str()
                    .filter(|id| !id.trim().is_empty() && id.len() <= 256)
                    .map(str::to_owned)
                    .ok_or(CHANGED)
            })
            .transpose()?;
        if image["type"] != "image"
            || image["data"].as_str().is_none_or(str::is_empty)
            || meta["ok"] != true
            || frame["ok"] != true
        {
            return Err("No confirmed frame. Read the screen again. Do not replay input.".into());
        }
        // A successful action may return the pre-input frame when a hidden
        // stream is throttled. Keep its receipt and image for diagnosis but
        // require another read before that session accepts further input.
        if !meta["captureWarning"].is_null() || !frame["captureWarning"].is_null() {
            return Ok(());
        }
        if self.observed.len() >= crate::external_mcp::MAX_SCOPE_SESSIONS {
            self.observed
                .retain(|_, f| f.received.elapsed() < FRAME_LIFETIME);
            if self.observed.len() >= crate::external_mcp::MAX_SCOPE_SESSIONS {
                self.observed.clear();
            }
        }
        self.observed.insert(
            id.into(),
            Frame {
                connection,
                capture_id,
                received: Instant::now(),
                issued,
            },
        );
        Ok(())
    }
}

struct Pending {
    issued: u64,
    request: Value,
    cancel: CancellationToken,
    endpoint: Option<EndpointId>,
}

async fn send(
    client: &reqwest::Client,
    endpoint: Discovery,
    payload: Vec<u8>,
    id: Value,
    cancel: CancellationToken,
) -> (Value, Result<Value, String>) {
    let reply = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err("Cancelled".into()),
        response = forward(client,&endpoint,payload) => response
            .map_err(|err| format!("{err} Inspect the screen before continuing. Do not replay input."))
            .and_then(|r| r.ok_or_else(|| "Missing desktop response. Do not replay input.".into())),
    };
    (id, reply)
}

pub(super) async fn serve(path: &Path, client: &reqwest::Client) -> Result<(), String> {
    // std::io::Stdin is blocking on Windows. Keep reading cancellations even
    // while another host is waiting on a slow frame or a manual approval.
    let (tx, mut rx) = tokio::sync::mpsc::channel(2);
    std::thread::Builder::new()
        .name("desktop-mcp-stdin".into())
        .spawn(move || {
            let mut input = BufReader::new(io::stdin().lock());
            while let Some(line) = read_line(&mut input).transpose() {
                if tx.blocking_send(line).is_err() {
                    break;
                }
            }
        })
        .map_err(|_| "Could not start MCP input.")?;
    let mut desktop = Desktop::default();
    let mut output = io::stdout().lock();
    let mut calls = FuturesUnordered::new();
    let mut pending: HashMap<Value, Pending> = HashMap::new();
    // JSON-RPC ids are caller-chosen strings or numbers, not a request order.
    let mut issued = 0_u64;
    loop {
        let line = tokio::select! {
            line = rx.recv() => match line {Some(line)=>line?,None=>return Ok(())},
            Some(completed) = calls.next(), if !calls.is_empty() => {
                let (id, reply): (Value, Result<Value, String>) = completed;
                let Some(job) = pending.remove(&id) else { continue; };
                if job.cancel.is_cancelled() { continue; }
                let result = reply.and_then(|reply: Value| {
                    desktop.endpoint(path)?;
                    if job.endpoint != desktop.endpoint { return Err(CHANGED.into()); }
                    if reply["id"] != id || reply["jsonrpc"] != "2.0" { return Err(CHANGED.into()); }
                    desktop.observe(job.issued, &job.request, &reply)?;
                    Ok(reply)
                });
                write_reply(&mut output, &result.unwrap_or_else(|e|rpc_error(id,-32000,&e)))?;
                continue;
            }
        };
        let mut request = serde_json::from_slice::<Value>(&line).unwrap_or_default();
        if request.is_object() && request.get("id").is_none() {
            if request["jsonrpc"] == "2.0"
                && request["method"] == "notifications/cancelled"
                && let Some(job) = pending.get(&request["params"]["requestId"])
            {
                job.cancel.cancel();
            }
            continue;
        }
        let id = request["id"].clone();
        if request["jsonrpc"] != "2.0"
            || !(id.is_string() || id.is_number())
            || pending.contains_key(&id)
        {
            write_reply(
                &mut output,
                &rpc_error(Value::Null, -32600, "Invalid Request"),
            )?;
            continue;
        }
        let result = match request["method"].as_str() {
            Some("initialize") => {
                calls.clear();
                pending.clear();
                desktop = Desktop::default();
                let mut info = initialize(
                    &request["params"],
                    &crate::desktop_context().package_info().version.to_string(),
                );
                info["instructions"] = json!(
                    format!("Use TernDock for the user's remote test machine. Start with get_environment. Inspect the requested session with remote_desktop_read_screen before remote_desktop_act. Check the resulting image. {TEXT_FOCUS} Sessions are independent. Wait for each batch on the same session. After a timeout, cancellation or reconnect, read the screen again. Never replay uncertain input. Do not switch focus to the local desktop.")
                );
                info
            }
            Some("ping") => json!({}),
            Some("tools/list") => tools(),
            Some("tools/call") => {
                let session = &request["params"]["arguments"]["sessionId"];
                if pending.len() >= MAX_IN_FLIGHT
                    || (session.is_string()
                        && pending
                            .values()
                            .any(|p| &p.request["params"]["arguments"]["sessionId"] == session))
                {
                    write_reply(
                        &mut output,
                        &rpc_error(
                            id,
                            -32000,
                            "Desktop busy. No input sent. Wait for the pending request, then read the screen.",
                        ),
                    )?;
                    continue;
                }
                let before = desktop.endpoint;
                let endpoint = desktop.prepare(&mut request).and_then(|()| {
                    let endpoint = desktop.endpoint(path)?;
                    if request["params"]["name"] == ACT && before != desktop.endpoint {
                        return Err(CHANGED.into());
                    }
                    Ok(endpoint)
                });
                let endpoint = match endpoint {
                    Ok(e) => e,
                    Err(error) => {
                        write_reply(&mut output, &rpc_error(id, -32000, &error))?;
                        continue;
                    }
                };
                let payload =
                    serde_json::to_vec(&request).map_err(|_| "Invalid desktop request")?;
                if let Some(args) = request["params"]["arguments"].as_object_mut() {
                    args.remove("actions");
                }
                let cancel = CancellationToken::new();
                calls.push(send(client, endpoint, payload, id.clone(), cancel.clone()));
                issued += 1;
                pending.insert(
                    id,
                    Pending {
                        issued,
                        request,
                        cancel,
                        endpoint: desktop.endpoint,
                    },
                );
                continue;
            }
            _ => {
                write_reply(&mut output, &rpc_error(id, -32601, "Method not found"))?;
                continue;
            }
        };
        write_reply(
            &mut output,
            &json!({"jsonrpc":"2.0","id":id,"result":result}),
        )?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn call(name: &str, session: &str) -> Value {
        json!({"params":{"name":name,"arguments":{"sessionId":session,"connectionId":"forged"}}})
    }
    #[test]
    fn desktop_only_never_exposes_terminal_or_vault() {
        let tools = tools();
        assert_eq!(tools["tools"].as_array().unwrap().len(), 3);
        let mut desktop = Desktop::default();
        for name in [
            "terminal_execute",
            "vault_hosts_list",
            "host_open",
            "session_close",
        ] {
            assert!(desktop.prepare(&mut call(name, "a")).is_err());
        }
        let mut request = call(ENVIRONMENT, "a");
        desktop.prepare(&mut request).unwrap();
        assert_eq!(request["params"]["arguments"], json!({"desktopOnly":true}));
        assert!(desktop.prepare(&mut call(READ, "")).is_err());
    }
    #[test]
    fn desktop_action_describes_verifying_text_before_submission() {
        let catalog = tools();
        let action = catalog["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == ACT)
            .unwrap();
        let description = action["description"].as_str().unwrap();
        assert!(description.contains("submit in a separate call"));
        assert!(!description.contains("type text, and press Enter"));
    }
    #[test]
    fn desktop_requires_an_observed_frame_on_the_same_transport() {
        let mut desktop = Desktop::default();
        let connection = Uuid::new_v4();
        let m = json!({"ok":true,"sessionId":"a","connectionId":connection,"captureId":"frame-a"});
        let frame = json!({"result":{"content":[{"type":"text","text":m.to_string()},{"type":"image","data":"AA=="}]}});
        assert!(desktop.prepare(&mut call(ACT, "a")).is_err());
        desktop.observe(1, &call(READ, "a"), &frame).unwrap();
        assert!(desktop.prepare(&mut call(ACT, "b")).is_err());
        desktop.observe(2, &call(READ, "a"), &frame).unwrap();
        let mut action = call(ACT, "a");
        action["params"]["arguments"]["observedCaptureId"] = json!("forged");
        desktop.prepare(&mut action).unwrap();
        assert_eq!(
            action["params"]["arguments"]["observedCaptureId"],
            "frame-a"
        );
        assert_eq!(
            action["params"]["arguments"]["connectionId"],
            json!(connection)
        );
        assert!(desktop.prepare(&mut action).is_err());
        assert!(desktop.observe(3, &call(READ, "b"), &frame).is_err());
    }

    #[test]
    fn stale_missing_and_failed_frames_never_authorize_input() {
        let mut desktop = Desktop::default();
        for session in ["expired", "disconnected", "live", "failed", "newer"] {
            desktop.observed.insert(
                session.to_owned(),
                Frame {
                    connection: Uuid::new_v4(),
                    capture_id: None,
                    received: Instant::now(),
                    issued: if session == "newer" { 3 } else { 1 },
                },
            );
        }
        desktop.observed.get_mut("expired").unwrap().received -= FRAME_LIFETIME;
        assert!(desktop.prepare(&mut call(ACT, "expired")).is_err());
        desktop.prepare(&mut call(READ, "failed")).unwrap();
        desktop
            .observe(
                4,
                &call(READ, "failed"),
                &json!({"result":{"isError":true}}),
            )
            .unwrap();
        assert!(desktop.prepare(&mut call(ACT, "failed")).is_err());
        let environment = json!({"environment":"terndock-desktop",
            "hosts":[{"sessionId":"live","connected":true}]});
        desktop
            .observe(
                2,
                &call(ENVIRONMENT, ""),
                &json!({"result":{"content":[{"text":environment.to_string()}]}}),
            )
            .unwrap();
        assert!(desktop.prepare(&mut call(ACT, "disconnected")).is_err());
        desktop.prepare(&mut call(ACT, "live")).unwrap();
        desktop.prepare(&mut call(ACT, "newer")).unwrap();
    }

    #[test]
    fn uncertain_capture_preserves_the_receipt_but_requires_another_read() {
        let mut desktop = Desktop::default();
        let connection = Uuid::new_v4();
        let frame = json!({"ok":true,"sessionId":"a","connectionId":connection,"captureId":"a-1"});
        let reply = |meta: &Value| json!({"result":{"content":[
            {"type":"text","text":meta.to_string()}, {"type":"image","data":"AA=="}
        ]}});
        let read = call(READ, "a");
        let mut action = call(ACT, "a");
        desktop.observe(1, &read, &reply(&frame)).unwrap();
        desktop.prepare(&mut action).unwrap();
        let mut receipt = json!({"ok":true, "sessionId":"a","capture":frame,
            "captureWarning":"The only new frame may predate the input."});
        desktop.observe(2, &action, &reply(&receipt)).unwrap();
        assert_eq!(desktop.prepare(&mut call(ACT, "a")).unwrap_err(), NEED_FRAME);

        desktop.observe(3, &read, &reply(&frame)).unwrap();
        desktop.prepare(&mut action).unwrap();
        receipt.as_object_mut().unwrap().remove("captureWarning");
        desktop.observe(4, &action, &reply(&receipt)).unwrap();
        assert!(desktop.prepare(&mut call(ACT, "a")).is_ok());
    }

    #[test]
    fn action_capture_must_be_a_valid_image_on_the_same_connection() {
        let mut desktop = Desktop::default();
        let original = Uuid::new_v4();
        let mut action = call(ACT, "a");
        action["params"]["arguments"]["connectionId"] = json!(original);
        for (connection, data) in [(Uuid::new_v4(), "AA=="), (original, "")] {
            let meta = json!({"ok":true, "sessionId":"a","capture":{
                "ok":true, "sessionId":"a","connectionId":connection}});
            let result = json!({"result":{"content":[{"type":"text","text":meta.to_string()},
                {"type":"image","data":data}]}});
            assert!(desktop.observe(1, &action, &result).is_err());
            assert!(desktop.prepare(&mut call(ACT, "a")).is_err());
        }
    }
}
