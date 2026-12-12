//! The desktop-only stdio profile is discoverable even if Codex starts first.
//! Only the local tool descriptions are available offline. Every live request
//! still goes through the application's lock, scope, privacy and approval gates.
use super::{discover, forward, rpc_error};
use crate::external_mcp::{catalog::TOOLS, server::initialize};
use serde_json::{Value, json};
use std::path::Path;
use uuid::Uuid;

const ENVIRONMENT: &str = "get_environment";
const READ: &str = "remote_desktop_read_screen";
const ACT: &str = "remote_desktop_act";

#[derive(Default)]
pub(super) struct Desktop {
    // Consume on dispatch, including timeout or denied approval. Never replay
    // input after an ambiguous response or a reconnect under the same tab ID.
    observed: Option<(String, Uuid)>,
}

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
                "List connected TernDock RDP, VNC and Sunshine sessions only. Match the requested host, then read its screen by sessionId. No local desktop or shell access."
            );
            info["inputSchema"] =
                json!({"type":"object","properties":{},"additionalProperties":false});
        } else {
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
    fn prepare(&mut self, request: &mut Value) -> Result<(), String> {
        let name = request["params"]["name"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let args = &mut request["params"]["arguments"];
        let observed = self.observed.take();
        match name.as_str() {
            ENVIRONMENT => *args = json!({"desktopOnly":true}),
            READ | ACT => {
                let id = args["sessionId"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.trim() == *s)
                    .ok_or("Specify the exact sessionId returned by get_environment.")?;
                if name == ACT {
                    let (_, connection) = observed.filter(|(session, _)| session == id).ok_or(
                        "Use remote_desktop_read_screen on this session before sending input.",
                    )?;
                    args["connectionId"] = json!(connection);
                }
            }
            _ => return Err("This TernDock connection only supports remote desktops.".into()),
        }
        Ok(())
    }

    fn observe(&mut self, request: &Value, reply: &Value) -> Result<(), String> {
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
            return Ok(());
        }
        let frame = meta.get("capture").unwrap_or(&meta);
        if result["content"][1]["type"] == "image" {
            let expected = &request["params"]["arguments"]["sessionId"];
            if frame["sessionId"] != *expected || meta["sessionId"] != *expected {
                return Err("The remote session changed. Inspect the new screen.".into());
            }
            if let Some(connection) = frame["connectionId"]
                .as_str()
                .and_then(|id| Uuid::parse_str(id).ok())
            {
                self.observed = Some((expected.as_str().unwrap().to_owned(), connection));
            }
        }
        Ok(())
    }

    pub(super) async fn dispatch(
        &mut self,
        path: &Path,
        client: &reqwest::Client,
        mut request: Value,
    ) -> Result<Value, String> {
        let id = request["id"].clone();
        if request["jsonrpc"] != "2.0" || !(id.is_string() || id.is_number()) {
            return Ok(rpc_error(Value::Null, -32600, "Invalid Request"));
        }
        let result = match request["method"].as_str() {
            Some("initialize") => {
                self.observed = None;
                let mut info = initialize(
                    &request["params"],
                    &crate::desktop_context().package_info().version.to_string(),
                );
                info["instructions"] = json!(
                    "Use TernDock for the user's remote test machine. Start with get_environment. Inspect the requested session with remote_desktop_read_screen before remote_desktop_act. Check the resulting image. Never replay uncertain input. Do not switch focus to the local desktop."
                );
                info
            }
            Some("ping") => json!({}),
            Some("tools/list") => tools(),
            Some("tools/call") => {
                self.prepare(&mut request)?;
                let discovery = discover(path)?;
                let payload =
                    serde_json::to_vec(&request).map_err(|_| "Invalid desktop request")?;
                let reply = forward(client,&discovery,payload).await
                    .map_err(|err| format!("{err} Check TernDock and inspect the remote screen before continuing. Do not replay input."))?
                    .ok_or("Missing desktop response")?;
                self.observe(&request, &reply)?;
                return Ok(reply);
            }
            _ => return Ok(rpc_error(id, -32601, "Method not found")),
        };
        Ok(json!({"jsonrpc":"2.0","id":id,"result":result}))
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
    fn desktop_requires_an_observed_frame_on_the_same_transport() {
        let mut desktop = Desktop::default();
        let connection = Uuid::new_v4();
        let m = json!({"sessionId":"a","connectionId":connection});
        let frame =
            json!({"result":{"content":[{"type":"text","text":m.to_string()},{"type":"image"}]}});
        assert!(desktop.prepare(&mut call(ACT, "a")).is_err());
        desktop.observe(&call(READ, "a"), &frame).unwrap();
        assert!(desktop.prepare(&mut call(ACT, "b")).is_err());
        desktop.observe(&call(READ, "a"), &frame).unwrap();
        let mut action = call(ACT, "a");
        desktop.prepare(&mut action).unwrap();
        assert_eq!(
            action["params"]["arguments"]["connectionId"],
            json!(connection)
        );
        assert!(desktop.prepare(&mut action).is_err());
        assert!(desktop.observe(&call(READ, "b"), &frame).is_err());
    }
}
