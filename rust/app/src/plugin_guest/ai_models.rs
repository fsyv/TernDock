use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use tauri::{AppHandle, Manager};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{InstalledPlugin, Plugins, array, extensions::validate, field};

#[derive(Default)]
pub(super) struct Models(Mutex<State>);

#[derive(Default)]
struct State {
    chats: HashMap<String, Chat>,
    openings: HashMap<Uuid, (String, String)>,
    turns: HashMap<String, Arc<Turn>>,
    starts: HashSet<String>,
    quota: HashMap<String, (Instant, usize, usize)>,
}

#[derive(Clone)]
struct Chat {
    plugin: String,
    runtime: String,
    model: String,
    expiry: Instant,
}

struct Turn {
    chat: String,
    model_turn: String,
    references: Vec<Value>,
    read: tokio::sync::Mutex<(usize, usize)>,
    end: CancellationToken,
}

struct Opening<'a>(&'a Models, Uuid);

impl Drop for Opening<'_> {
    fn drop(&mut self) {
        self.0.0.lock().unwrap().openings.remove(&self.1);
    }
}

struct Starting<'a>(&'a Models, String);

impl Drop for Starting<'_> {
    fn drop(&mut self) {
        self.0.0.lock().unwrap().starts.remove(&self.1);
    }
}

impl Models {
    pub(super) fn release(&self, plugin: Option<&str>) -> Vec<String> {
        let mut state = self.0.lock().unwrap();
        let mut runtimes = HashSet::new();
        state.openings.retain(|_, (owner, runtime)| {
            if plugin.is_some_and(|plugin| plugin != owner) {
                return true;
            }
            runtimes.insert(runtime.clone());
            false
        });
        let mut closed = HashSet::new();
        state.chats.retain(|id, chat| {
            if plugin.is_some_and(|plugin| plugin != chat.plugin) {
                return true;
            }
            runtimes.insert(chat.runtime.clone());
            closed.insert(id.clone());
            false
        });
        state.turns.retain(|_, turn| {
            if !closed.contains(&turn.chat) {
                return true;
            }
            turn.end.cancel();
            false
        });
        runtimes.into_iter().collect()
    }

    fn get_chat(&self, id: &str, plugin: &InstalledPlugin, runtime: &str) -> Result<Chat, String> {
        self.0
            .lock()
            .unwrap()
            .chats
            .get(id)
            .filter(|chat| {
                chat.plugin == plugin.id && chat.runtime == runtime && chat.expiry > Instant::now()
            })
            .cloned()
            .ok_or("Plugin model conversation is unavailable".into())
    }

    fn end(&self, id: &str) -> Option<Arc<Turn>> {
        let turn = self.0.lock().unwrap().turns.remove(id)?;
        turn.end.cancel();
        Some(turn)
    }
}

impl Plugins {
    pub(super) async fn model_operation(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        runtime: &str,
        method: &str,
        params: &Value,
    ) -> Result<Value, String> {
        if !["required", "optional"].iter().any(|key| {
            array(&plugin.manifest["features"][*key])
                .iter()
                .any(|value| value == "ai.model-invocation")
        }) {
            return Err("Plugin model invocation feature was not negotiated".into());
        }
        let (request_schema, result_schema) = match method {
            "ai.openChat" => ("PluginAIEmptyParams", "PluginAIChatResult"),
            "ai.startTurn" => ("PluginAIStartTurnParams", "PluginAITurnResult"),
            "ai.readTurn" => ("PluginAITurnRef", "PluginAIStreamEvent"),
            "ai.stopTurn" => ("PluginAITurnRef", "PluginAIBooleanResult"),
            "ai.closeChat" => ("PluginAIChatRef", "PluginAIBooleanResult"),
            _ => return Err("Unknown plugin model operation".into()),
        };
        validate(request_schema, params)?;
        let revision = self.permissions.revision(plugin);
        self.assert_ai_active(app, plugin, runtime, &revision)?;
        let reply = match method {
            "ai.openChat" => self.open_model(app, plugin, runtime, &revision).await?,
            "ai.startTurn" => {
                self.start_model(app, plugin, runtime, &revision, params)
                    .await?
            }
            "ai.readTurn" | "ai.stopTurn" => {
                let id = field(params, "turnHandle")?;
                let turn = self.models.0.lock().unwrap().turns.get(id).cloned();
                let Some(turn) = turn else {
                    return if method == "ai.stopTurn" {
                        Ok(json!({"ok":false}))
                    } else {
                        Err("Plugin model turn is unavailable".into())
                    };
                };
                let chat = self.models.get_chat(&turn.chat, plugin, runtime)?;
                if method == "ai.stopTurn" {
                    self.stop_model_turn(app, runtime, id).await;
                    json!({"ok":true})
                } else {
                    let mut stats = turn
                        .read
                        .try_lock()
                        .map_err(|_| "A model read is already pending")?;
                    let result = tokio::select! {
                        biased;
                        _ = turn.end.cancelled() => Err("Plugin model turn ended".into()),
                        result = self.read_model(app, plugin, runtime, &revision, &chat, &turn, &mut stats) => result,
                    };
                    if result.is_err() || result.as_ref().is_ok_and(|value| value["kind"] == "end")
                    {
                        self.stop_model_turn(app, runtime, id).await;
                    }
                    result?
                }
            }
            "ai.closeChat" => {
                let id = field(params, "chatHandle")?;
                self.models.get_chat(id, plugin, runtime)?;
                self.close_model(app, id).await;
                json!({"ok":true})
            }
            _ => unreachable!(),
        };
        self.assert_ai_active(app, plugin, runtime, &revision)?;
        validate(result_schema, &reply)?;
        Ok(reply)
    }

    async fn open_model(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        runtime: &str,
        revision: &str,
    ) -> Result<Value, String> {
        if !super::permissions::declarations(plugin)
            .any(|(permission, _)| permission == "ai.invoke")
        {
            return Err("Plugin did not declare AI invocation permission".into());
        }
        let open_id = Uuid::new_v4();
        {
            let mut state = self.models.0.lock().unwrap();
            let count = state
                .chats
                .values()
                .filter(|chat| chat.runtime == runtime)
                .count()
                + state
                    .openings
                    .values()
                    .filter(|(_, label)| label == runtime)
                    .count();
            if count >= 2 || state.chats.len() + state.openings.len() >= 32 {
                return Err("Plugin model conversation limit reached".into());
            }
            state
                .openings
                .insert(open_id, (plugin.id.clone(), runtime.into()));
        }
        let _opening = Opening(&self.models, open_id);
        let model = self
            .ai_context
            .link
            .request(app, runtime, "model.select", json!({}))
            .await?;
        self.assert_ai_active(app, plugin, runtime, revision)?;
        let id = Uuid::new_v4().to_string();
        let handle = field(&model, "hostHandle")?;
        {
            let mut state = self.models.0.lock().unwrap();
            if state.openings.remove(&open_id).is_none() {
                return Err("Model selection was revoked".into());
            }
            state.chats.insert(
                id.clone(),
                Chat {
                    plugin: plugin.id.clone(),
                    runtime: runtime.into(),
                    model: handle.into(),
                    expiry: Instant::now() + Duration::from_secs(300),
                },
            );
        }
        let background_app = app.clone();
        let chat = id.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_secs(300)).await;
            if let Some(host) = background_app.try_state::<Plugins>() {
                host.close_model(&background_app, &chat).await;
            }
        });
        Ok(
            json!({"chatHandle":id,"model":model["label"],"expiresAt":chrono::Utc::now().timestamp_millis()+300_000}),
        )
    }

    async fn start_model(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        runtime: &str,
        revision: &str,
        params: &Value,
    ) -> Result<Value, String> {
        let id = field(params, "chatHandle")?;
        let chat = self.models.get_chat(id, plugin, runtime)?;
        {
            let mut state = self.models.0.lock().unwrap();
            if state.turns.values().any(|turn| turn.chat == id) || !state.starts.insert(id.into()) {
                return Err("A turn is already active".into());
            }
        }
        let _starting = Starting(&self.models, id.into());
        let prompt = field(params, "prompt")?;
        if prompt.trim().is_empty() || prompt.contains('\0') || prompt.len() > 16_384 {
            return Err("Invalid model input".into());
        }
        self.authorize(
            app,
            "main",
            plugin,
            "ai.invoke",
            "Use the model selected in TernDock without tools",
            None,
        )
        .await?;
        let references = array(&params["contexts"]);
        let mut contexts = Vec::new();
        let mut bytes = prompt.len();
        for reference in references {
            let selected = self
                .read_selected(app, plugin, runtime, reference, revision)
                .await?;
            let text = field(&selected, "text")?;
            bytes += text.len();
            if bytes > 16_384 {
                return Err("Model input byte budget exceeded".into());
            }
            contexts.push(text.to_owned());
        }
        let reserve = bytes + 3072;
        {
            let mut state = self.models.0.lock().unwrap();
            let now = Instant::now();
            state
                .quota
                .retain(|_, (begin, _, _)| begin.elapsed() < Duration::from_secs(60));
            if !state.quota.contains_key(&plugin.id) && state.quota.len() >= 128 {
                return Err("Model budget capacity reached".into());
            }
            let rate = state.quota.entry(plugin.id.clone()).or_insert((now, 0, 0));
            if rate.1 >= 8 || rate.2 + reserve > 65_536 {
                return Err("Model request or token budget reached".into());
            }
            rate.1 += 1;
            rate.2 += reserve;
        }
        self.assert_ai_active(app, plugin, runtime, revision)?;
        self.models.get_chat(id, plugin, runtime)?;
        let output = self.ai_context.link.request(app, runtime, "model.start", json!({"hostHandle":chat.model,"prompt":prompt,"contexts":contexts,"maxOutputTokens":2048,"maxChunkBytes":4096})).await?;
        let model_turn = field(&output, "hostHandle")?;
        let turn_id = Uuid::new_v4().to_string();
        let turn = Arc::new(Turn {
            chat: id.into(),
            model_turn: model_turn.into(),
            references: references.to_vec(),
            read: tokio::sync::Mutex::new((0, 0)),
            end: CancellationToken::new(),
        });
        let active = self
            .assert_ai_active(app, plugin, runtime, revision)
            .is_ok()
            && {
                let mut state = self.models.0.lock().unwrap();
                state.chats.contains_key(id)
                    && state.turns.insert(turn_id.clone(), turn.clone()).is_none()
            };
        if !active {
            let _ = self
                .ai_context
                .link
                .request(app, runtime, "model.stop", json!({"hostHandle":model_turn}))
                .await;
            return Err("Model conversation was revoked".into());
        }
        let background_app = app.clone();
        let handle = turn_id.clone();
        let owner = runtime.to_owned();
        tauri::async_runtime::spawn(async move {
            tokio::select! {
                _ = turn.end.cancelled() => {},
                _ = tokio::time::sleep(Duration::from_secs(60)) => {
                    if let Some(host) = background_app.try_state::<Plugins>() { host.stop_model_turn(&background_app, &owner, &handle).await; }
                }
            }
        });
        Ok(json!({"turnHandle":turn_id,"maxOutputTokens":2048,"reservedTokens":reserve}))
    }

    #[allow(clippy::too_many_arguments)]
    async fn read_model(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        runtime: &str,
        revision: &str,
        chat: &Chat,
        turn: &Turn,
        counts: &mut (usize, usize),
    ) -> Result<Value, String> {
        if counts.0 >= 8192 {
            return Err("Model event budget exceeded".into());
        }
        let model = self
            .ai_context
            .link
            .request(
                app,
                runtime,
                "model.current",
                json!({"hostHandle":chat.model}),
            )
            .await?;
        if model["current"] != true {
            return Err("Selected model changed".into());
        }
        self.assert_context_refs(app, plugin, runtime, &turn.references)
            .await?;
        let next = self
            .ai_context
            .link
            .request(
                app,
                runtime,
                "model.next",
                json!({"hostHandle":turn.model_turn}),
            )
            .await?;
        self.assert_ai_active(app, plugin, runtime, revision)?;
        self.assert_context_refs(app, plugin, runtime, &turn.references)
            .await?;
        let mut event = if next["done"] == true {
            json!({"kind":"end"})
        } else {
            next["event"].clone()
        };
        match event["kind"].as_str() {
            Some("text") => {
                let bytes = field(&event, "text")?.len();
                if bytes > 4096 || counts.1 + bytes > 32_768 {
                    return Err("Model output byte budget exceeded".into());
                }
                counts.1 += bytes;
            }
            Some("usage") => {
                if event["outputTokens"].as_u64().unwrap_or(0) > 2048 {
                    return Err("Model output token budget exceeded".into());
                }
            }
            Some("end") => {}
            _ => return Err("Unsupported model event".into()),
        }
        event["sequence"] = json!(counts.0);
        counts.0 += 1;
        Ok(event)
    }

    async fn stop_model_turn(&self, app: &AppHandle, runtime: &str, id: &str) {
        if let Some(turn) = self.models.end(id) {
            let _ = tokio::time::timeout(
                Duration::from_secs(2),
                self.ai_context.link.request(
                    app,
                    runtime,
                    "model.stop",
                    json!({"hostHandle":turn.model_turn}),
                ),
            )
            .await;
        }
    }

    async fn close_model(&self, app: &AppHandle, id: &str) {
        let (chat, turns) = {
            let mut state = self.models.0.lock().unwrap();
            let Some(chat) = state.chats.remove(id) else {
                return;
            };
            let turns: Vec<_> = state
                .turns
                .iter()
                .filter_map(|(key, turn)| (turn.chat == id).then_some(key.clone()))
                .collect();
            (chat, turns)
        };
        for turn in turns {
            self.stop_model_turn(app, &chat.runtime, &turn).await;
        }
        let _ = tokio::time::timeout(
            Duration::from_secs(2),
            self.ai_context.link.request(
                app,
                &chat.runtime,
                "model.release",
                json!({"hostHandle":chat.model}),
            ),
        )
        .await;
    }
}
