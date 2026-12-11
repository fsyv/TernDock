use std::{
    collections::{BTreeMap, HashSet},
    sync::Mutex,
};

use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

use super::{InstalledPlugin, Plugins, array, extensions::validate, field};
use crate::app_lock::AppLock;

const STATE: &str = "netcatty:plugins:ai-sidebar-state-changed";
const COMMAND: &str = "netcatty:plugins:ai-sidebar-command";
const FEATURE: &str = "ai.sidebar-tools";

#[derive(Default)]
pub(super) struct Sidebar(Mutex<State>);

#[derive(Default)]
struct State {
    tools: BTreeMap<(String, String), Vec<Value>>,
    contexts: BTreeMap<(String, String), Value>,
}

impl Sidebar {
    pub(super) fn snapshot(&self) -> Value {
        let state = self.0.lock().unwrap();
        let mut contexts: Vec<_> = state.contexts.values().collect();
        contexts.sort_by(|left, right| left["viewId"].as_str().cmp(&right["viewId"].as_str()));
        let mut tools: Vec<_> = state.tools.values().flatten().collect();
        tools.sort_by(|left, right| {
            left["qualifiedName"]
                .as_str()
                .cmp(&right["qualifiedName"].as_str())
        });
        json!({"contexts":contexts,"tools":tools})
    }

    pub(super) fn clear(&self, app: &AppHandle, plugin: Option<&str>) {
        let changed = {
            let mut state = self.0.lock().unwrap();
            let length = state.contexts.len() + state.tools.len();
            state
                .contexts
                .retain(|(id, _), _| plugin.is_some_and(|plugin| plugin != id));
            state
                .tools
                .retain(|(id, _), _| plugin.is_some_and(|plugin| plugin != id));
            length != state.contexts.len() + state.tools.len()
        };
        if changed {
            let _ = app.emit(STATE, self.snapshot());
        }
    }

    fn tool(&self, plugin: &str, name: &str, view: Option<&str>) -> Option<Value> {
        self.0
            .lock()
            .unwrap()
            .tools
            .iter()
            .filter(|((id, _), _)| id == plugin)
            .flat_map(|(_, bucket)| bucket)
            .find(|tool| {
                tool["name"] == name
                    && tool["viewId"]
                        .as_str()
                        .is_none_or(|scope| Some(scope) == view)
            })
            .cloned()
    }
}

impl Plugins {
    pub(super) async fn sidebar_operation(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        method: &str,
        params: &Value,
    ) -> Result<Value, String> {
        if !["required", "optional"].iter().any(|key| {
            array(&plugin.manifest["features"][*key])
                .iter()
                .any(|name| name == FEATURE)
        }) || !super::permissions::declarations(plugin)
            .any(|(permission, _)| permission == "ai.invoke")
        {
            return Err("Plugin AI sidebar support and permission were not declared".into());
        }
        if self
            .read_values(&self.file(plugin, "permissions"))?
            .get("ai.invoke")
            .is_some_and(|mode| mode == "deny")
        {
            return Err("Plugin AI sidebar permission is disabled".into());
        }
        let name = ["displayName", "name"]
            .into_iter()
            .find_map(|key| plugin.manifest[key].as_str())
            .unwrap_or(&plugin.id);
        let value = match method {
            "ai.registerTools" => {
                validate("PluginAIRegisterToolsParams", params)?;
                let scope = params["viewId"]
                    .as_str()
                    .map(|id| view_id(plugin, Some(id)))
                    .transpose()?
                    .unwrap_or("*");
                let key = (plugin.id.clone(), scope.to_owned());
                let mut next = Vec::new();
                let mut names = HashSet::new();
                let digest = ring::digest::digest(&ring::digest::SHA256, plugin.id.as_bytes());
                let hash: String = digest.as_ref()[..3]
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect();
                for definition in array(&params["tools"]) {
                    let tool_name = field(definition, "name")?;
                    if !names.insert(tool_name) {
                        return Err("Plugin AI tool names must be unique".into());
                    }
                    let description = field(definition, "description")?.trim();
                    if description.is_empty() {
                        return Err("A plugin AI tool description must not be empty".into());
                    }
                    let mut schema = definition["inputSchema"].clone();
                    let object = schema
                        .as_object_mut()
                        .ok_or("Plugin AI tool input must be a JSON object schema")?;
                    if object.get("type").is_some_and(|kind| kind != "object") {
                        return Err("Plugin AI tool input schema must describe an object".into());
                    }
                    object.insert("type".into(), json!("object"));
                    object.entry("properties").or_insert_with(|| json!({}));
                    if serde_json::to_vec(&schema).map_err(super::error)?.len() > 16_384 {
                        return Err("Plugin AI tool schema is too large".into());
                    }
                    let mut tool = json!({"pluginId":plugin.id,"pluginName":name,"name":tool_name,"qualifiedName":format!("plugin_{hash}_{tool_name}"),
                        "description":description,"inputSchema":schema,"risk":if definition["risk"] == "write" { "write" } else { "read" }});
                    if let Some(view) = definition["viewId"].as_str() {
                        tool["viewId"] = json!(view_id(plugin, Some(view))?);
                    } else if scope != "*" {
                        tool["viewId"] = json!(scope);
                    }
                    next.push(tool);
                }
                let mut state = self.sidebar.0.lock().unwrap();
                let other: Vec<_> = state
                    .tools
                    .iter()
                    .filter(|(existing, _)| existing.0 == plugin.id && *existing != &key)
                    .flat_map(|(_, bucket)| bucket)
                    .collect();
                if other.len() + next.len() > 16
                    || other.iter().any(|entry| {
                        entry["name"]
                            .as_str()
                            .is_some_and(|name| names.contains(name))
                    })
                {
                    return Err("Plugin AI tool limit or duplicate tool name".into());
                }
                let count = next.len();
                if count == 0 {
                    state.tools.remove(&key);
                } else {
                    state.tools.insert(key, next);
                }
                json!({"registered":count})
            }
            "ai.setContext" => {
                validate("PluginAISetContextParams", params)?;
                let view = view_id(plugin, Some(field(params, "viewId")?))?;
                let key = (plugin.id.clone(), view.into());
                let mut context = json!({"pluginId":plugin.id,"pluginName":name,"viewId":view,"updatedAt":chrono::Utc::now().timestamp_millis()});
                let mut any = false;
                for key in ["title", "subtitle", "summary"] {
                    if let Some(value) = params[key]
                        .as_str()
                        .map(str::trim)
                        .filter(|text| !text.is_empty())
                    {
                        context[key] = json!(value);
                        any = true;
                    }
                }
                let prompts: Vec<_> = array(&params["suggestedPrompts"])
                    .iter()
                    .filter_map(|item| {
                        let label = item["label"].as_str()?.trim();
                        let prompt = item["prompt"].as_str()?.trim();
                        (!label.is_empty() && !prompt.is_empty())
                            .then(|| json!({"label":label,"prompt":prompt}))
                    })
                    .collect();
                if !prompts.is_empty() {
                    context["suggestedPrompts"] = json!(prompts);
                    any = true;
                }
                let mut state = self.sidebar.0.lock().unwrap();
                if any {
                    state.contexts.insert(key, context);
                } else {
                    state.contexts.remove(&key);
                }
                Value::Null
            }
            "ai.openSidebar" | "ai.closeSidebar" => {
                let opening = method == "ai.openSidebar";
                validate(
                    if opening {
                        "PluginAIOpenSidebarParams"
                    } else {
                        "PluginAICloseSidebarParams"
                    },
                    params,
                )?;
                let view = view_id(plugin, params["viewId"].as_str())?;
                let action = if opening { "open" } else { "close" };
                let mut command = json!({"action":action,"pluginId":plugin.id,"viewId":view,"timestamp":chrono::Utc::now().timestamp_millis()});
                if let Some(prompt) = params["prompt"]
                    .as_str()
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                {
                    if prompt
                        .chars()
                        .any(|ch| ch.is_ascii_control() && !matches!(ch, '\r' | '\n' | '\t'))
                    {
                        return Err("Invalid character in AI prompt".into());
                    }
                    command["prompt"] = json!(prompt);
                }
                app.emit(COMMAND, command).map_err(super::error)?;
                return Ok(Value::Null);
            }
            _ => return Err("Unknown plugin AI sidebar operation".into()),
        };
        let _ = app.emit(STATE, self.sidebar.snapshot());
        Ok(value)
    }

    pub(super) async fn invoke_sidebar_tool(
        &self,
        window: &WebviewWindow,
        request: &Value,
    ) -> Result<Value, String> {
        let app = window.app_handle();
        app.state::<AppLock>().require_unlocked()?;
        let plugin_id = field(request, "pluginId")?;
        let name = field(request, "toolName")?;
        let view = request["viewId"].as_str();
        let args = request.get("args").cloned().unwrap_or_else(|| json!({}));
        if !args.is_object() || serde_json::to_vec(&args).map_err(super::error)?.len() > 262_144 {
            return Err("Plugin AI tool arguments are invalid".into());
        }
        let plugin = self
            .store
            .get(plugin_id)?
            .filter(|plugin| plugin.enabled)
            .ok_or("Plugin is unavailable")?;
        let tool = self
            .sidebar
            .tool(plugin_id, name, view)
            .ok_or("Plugin AI tool is unavailable")?;
        let revision = self.permissions.revision(&plugin);
        self.authorize(
            app,
            window.label(),
            &plugin,
            "ai.invoke",
            "Invoke a contextual tool in the plugin sandbox",
            None,
        )
        .await?;
        self.assert_extension(app, &plugin, &revision)?;
        if !self
            .sidebar
            .tool(plugin_id, name, view)
            .is_some_and(|current| current == tool)
        {
            return Err("Plugin AI tool changed".into());
        }
        jsonschema::draft202012::options()
            .offline()
            .build(&tool["inputSchema"])
            .map_err(super::error)?
            .validate(&args)
            .map_err(|_| "Plugin AI tool arguments violate its input schema")?;
        let guest = self
            .guests
            .lock()
            .unwrap()
            .get(plugin_id)
            .cloned()
            .ok_or("Plugin runtime is unavailable")?;
        let mut input = json!({"toolName":name,"args":args});
        if let Some(view) = view {
            input["viewId"] = json!(view);
        }
        if let Some(chat) = request["chatSessionId"]
            .as_str()
            .filter(|text| !text.is_empty())
        {
            input["chatSessionId"] = json!(chat.chars().take(128).collect::<String>());
        }
        let result = guest.invoke_ai_tool(input).await?;
        self.assert_extension(app, &plugin, &revision)?;
        if serde_json::to_vec(&result).map_err(super::error)?.len() > 524_288 {
            return Err("Plugin AI tool result is too large".into());
        }
        Ok(result)
    }
}

fn view_id<'a>(plugin: &'a InstalledPlugin, explicit: Option<&'a str>) -> Result<&'a str, String> {
    let all = array(&plugin.manifest["contributes"]["views"]);
    for location in ["vault-page", "terminal-sidebar"] {
        if let Some(id) = all
            .iter()
            .filter(|view| view["location"] == location)
            .filter_map(|view| view["id"].as_str())
            .find(|id| {
                id.starts_with(&format!("{}.", plugin.id))
                    && explicit.is_none_or(|explicit| explicit == *id)
            })
        {
            return Ok(id);
        }
    }
    Err("Plugin AI sidebar requires an owned Vault page or terminal sidebar view".into())
}
