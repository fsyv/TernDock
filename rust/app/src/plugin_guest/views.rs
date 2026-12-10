use std::{
    collections::HashMap,
    io::Cursor,
    sync::{Arc, Mutex, OnceLock},
    time::Instant,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use ring::digest;
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager};
use uuid::Uuid;

use super::{Guest, InstalledPlugin, Plugins, array, field};
use crate::app_lock::AppLock;

const UPDATE_EVENT: &str = "netcatty:plugins:host-ui-update";
const CLOSED_EVENT: &str = "netcatty:plugins:view-closed";
const MAX_BYTES: usize = 24 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Views(Mutex<HashMap<String, Instance>>);

struct Instance {
    guest_id: Uuid,
    owner: String,
    plugin: String,
    digest: String,
    view: String,
    context: Value,
    guest: Option<Arc<Guest>>,
    sequence: u64,
    update_start: Instant,
    updates: u32,
    css: Option<String>,
    resources: HashMap<String, String>,
    resource_bytes: usize,
}

impl Views {
    pub(super) fn close_where(
        &self,
        app: &AppHandle,
        predicate: impl Fn(&str, &str) -> bool,
        reason: &str,
    ) {
        let mut instances = self.0.lock().unwrap();
        let ids: Vec<_> = instances
            .iter()
            .filter_map(|(id, instance)| {
                predicate(&instance.owner, &instance.plugin).then_some(id.clone())
            })
            .collect();
        let closing: Vec<_> = ids
            .into_iter()
            .filter_map(|id| instances.remove(&id).map(|instance| (id, instance)))
            .collect();
        drop(instances);
        for (id, instance) in closing {
            notify_close(app, &id, instance, reason);
        }
    }

    fn close(
        &self,
        app: &AppHandle,
        id: &str,
        owner: Option<&str>,
        reason: &str,
    ) -> Result<(), String> {
        let mut instances = self.0.lock().unwrap();
        if let Some(instance) = instances.get(id)
            && owner.is_some_and(|label| label != instance.owner)
        {
            return Err("Plugin view belongs to another window".into());
        }
        let removed = instances.remove(id);
        drop(instances);
        if let Some(instance) = removed {
            notify_close(app, id, instance, reason);
        }
        Ok(())
    }

    fn close_generation(&self, app: &AppHandle, id: &str, generation: Uuid, reason: &str) {
        let mut instances = self.0.lock().unwrap();
        let removed = if instances
            .get(id)
            .is_some_and(|instance| instance.guest_id == generation)
        {
            instances.remove(id)
        } else {
            None
        };
        drop(instances);
        if let Some(instance) = removed {
            notify_close(app, id, instance, reason);
        }
    }
}

impl Plugins {
    pub(super) async fn view_handler(
        &self,
        app: &AppHandle,
        owner: &str,
        op: &str,
        request: &Value,
    ) -> Result<Value, String> {
        match op {
            "viewOpen" => self.open_view(app, owner, request).await,
            "viewPrewarm" => {
                let view = field(request, "viewId")?;
                let Some((plugin, _)) = find_view(self, view)? else {
                    return Ok(Value::Bool(true));
                };
                let eagerly = array(&plugin.manifest["activationEvents"])
                    .iter()
                    .any(|event| {
                        event == "onStartupFinished"
                            || event
                                .as_str()
                                .is_some_and(|event| event.strip_prefix("onView:") == Some(view))
                    });
                let asks = array(&self.permission_snapshot(&plugin)?["policies"])
                    .iter()
                    .any(|mode| mode["mode"] == "ask");
                if eagerly && !asks {
                    let id = plugin.id;
                    let app = app.clone();
                    tauri::async_runtime::spawn(async move {
                        let host = app.state::<Plugins>();
                        let _mutation = host.mutation.lock().await;
                        if let Ok(Some(plugin)) = host.store.get(&id) {
                            let _ = host.ensure(&app, plugin).await;
                        }
                    });
                }
                Ok(Value::Bool(true))
            }
            "viewClose" => {
                self.views.close(
                    app,
                    field(request, "instanceId")?,
                    Some(owner),
                    "renderer-requested",
                )?;
                Ok(Value::Null)
            }
            "viewEvent" => self.view_event(owner, request),
            _ => self.view_resource(app, owner, request),
        }
    }

    async fn open_view(
        &self,
        app: &AppHandle,
        owner: &str,
        request: &Value,
    ) -> Result<Value, String> {
        if !contract()?.open.is_valid(request) {
            return Err("Invalid plugin view request".into());
        }
        let view_id = field(request, "viewId")?;
        let id = field(request, "instanceId")?;
        let generation = Uuid::new_v4();
        let (plugin, view) = find_view(self, view_id)?.ok_or("Plugin view is unavailable")?;
        if !crate::plugin_context::evaluate(&view["when"], &self.context(&request["context"])) {
            return Err("Plugin view is disabled in this context".into());
        }
        let scope = digest::digest(&digest::SHA256, field(request, "scopeId")?.as_bytes());
        let state_scope: String = scope
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        {
            let mut instances = self.views.0.lock().unwrap();
            if instances.contains_key(id) {
                return Err("Plugin view already exists".into());
            }
            if instances.len() >= 128
                || instances
                    .values()
                    .filter(|instance| instance.owner == owner)
                    .count()
                    >= 32
            {
                return Err("Plugin view limit exceeded".into());
            }
            instances.insert(
                id.into(),
                Instance {
                    guest_id: generation,
                    owner: owner.into(),
                    plugin: plugin.id.clone(),
                    digest: plugin.archive_sha256.clone(),
                    view: view_id.into(),
                    context: request["context"].clone(),
                    guest: None,
                    sequence: 0,
                    update_start: Instant::now(),
                    updates: 0,
                    css: None,
                    resources: HashMap::new(),
                    resource_bytes: 0,
                },
            );
        }
        let open = async {
            self.authorize(app,owner,&plugin,"views","Open a plugin view",None).await?;
            let _mutation = self.mutation.lock().await;
            let current = self.store.get(&plugin.id)?.filter(|record| record.enabled && record.archive_sha256 == plugin.archive_sha256)
                .ok_or("Plugin view changed during activation")?;
            let guest = self.ensure(app,current).await?;
            app.state::<AppLock>().require_unlocked()?;
            let mut view_table = self.views.0.lock().unwrap();
            let instance = view_table.get_mut(id).filter(|instance| instance.guest_id == generation).ok_or("Plugin view opening was cancelled")?;
            instance.guest = Some(guest.clone());
            guest.notify("plugin.view.message",json!({"viewId":view_id,"message":{
                "kind":"host-ui.open","instanceId":generation,"stateScope":state_scope,"supportsOptionalCss":true}}))?;
            Ok(json!({"instanceId":id}))
        }.await;
        if open.is_err() {
            self.views
                .close_generation(app, id, generation, "open-failed");
        }
        open
    }

    fn view_event(&self, owner: &str, request: &Value) -> Result<Value, String> {
        let id = field(request, "instanceId")?;
        let event = &request["event"];
        if !contract()?.event.is_valid(event)
            || event
                .get("detail")
                .is_some_and(|detail| detail.to_string().len() > 256 * 1024)
        {
            return Err("Invalid plugin view event".into());
        }
        let views = self.views.0.lock().unwrap();
        let instance = views
            .get(id)
            .filter(|instance| instance.owner == owner)
            .ok_or("Plugin view owner is unavailable")?;
        let _ = current(self, instance)?;
        instance.guest.as_ref().ok_or("Plugin view is still opening")?.notify("plugin.view.message", json!({
            "viewId":instance.view,"message":{"kind":"host-ui.event","instanceId":instance.guest_id,"event":event}}))?;
        Ok(Value::Null)
    }

    fn view_resource(
        &self,
        app: &AppHandle,
        owner: &str,
        request: &Value,
    ) -> Result<Value, String> {
        let id = field(request, "instanceId")?;
        let resource = field(request, "resource")?;
        if resource.len() > 256
            || !resource.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-' | b'/')
            })
        {
            return Err("Invalid plugin image path".into());
        }
        let (plugin, generation) = {
            let views = self.views.0.lock().unwrap();
            let instance = views
                .get(id)
                .filter(|instance| instance.owner == owner)
                .ok_or("Plugin view owner is unavailable")?;
            let plugin = current(self, instance)?;
            if let Some(url) = instance.resources.get(resource) {
                return Ok(json!({"url":url}));
            }
            if instance.resources.len() >= 256 {
                return Err("Plugin image limit exceeded".into());
            }
            (plugin, instance.guest_id)
        };
        let package = self.store.open_active(&plugin.id)?;
        let data = package.read_file(resource, 512 * 1024)?;
        let url = decode_image(&data, resource, 2048)?;
        app.state::<AppLock>().require_unlocked()?;
        let mut views = self.views.0.lock().unwrap();
        let instance = views
            .get_mut(id)
            .filter(|instance| instance.guest_id == generation)
            .ok_or("Plugin view closed")?;
        if let Some(url) = instance.resources.get(resource) {
            return Ok(json!({"url":url}));
        }
        let _ = current(self, instance)?;
        if instance.resources.len() >= 256 || instance.resource_bytes + url.len() > MAX_BYTES {
            return Err("Plugin image limit exceeded".into());
        }
        instance.resource_bytes += url.len();
        instance.resources.insert(resource.into(), url.clone());
        Ok(json!({"url":url}))
    }

    pub(super) fn update_view(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        runtime: &str,
        params: &Value,
    ) -> Result<Value, String> {
        let view = field(params, "viewId")?;
        let message = &params["message"];
        let generation =
            Uuid::parse_str(field(message, "instanceId")?).map_err(|error| error.to_string())?;
        if message["kind"] != "host-ui.update" || !contract()?.message.is_valid(message) {
            return Ok(Value::Null);
        }
        let mut views = self.views.0.lock().unwrap();
        let Some((id, instance)) = views.iter_mut().find(|(_, instance)| {
            instance.guest_id == generation
                && instance.plugin == plugin.id
                && instance.digest == plugin.archive_sha256
                && instance.view == view
                && instance
                    .guest
                    .as_ref()
                    .is_some_and(|guest| guest.identity() == runtime)
        }) else {
            return Ok(Value::Null);
        };
        let sequence = message["sequence"].as_u64().unwrap_or_default();
        if instance.update_start.elapsed().as_secs_f64() >= 1.0 {
            instance.update_start = Instant::now();
            instance.updates = 0;
        }
        instance.updates += 1;
        if sequence != instance.sequence + 1
            || instance.updates > 120
            || current(self, instance).is_err()
        {
            let id = id.clone();
            drop(views);
            self.views
                .close_generation(app, &id, generation, "invalid-update");
            return Err("Invalid plugin view update sequence or rate".into());
        }
        let unchanged = instance
            .css
            .as_deref()
            .is_some_and(|last| message["css"].as_str().is_none_or(|css| css == last));
        let mut outgoing = message.clone();
        outgoing["instanceId"] = json!(id);
        outgoing["viewId"] = json!(view);
        if unchanged {
            outgoing["css"] = json!("");
            outgoing["cssUnchanged"] = json!(true);
        } else {
            instance.css = Some(message["css"].as_str().unwrap_or_default().to_owned());
        }
        instance.sequence = sequence;
        app.emit_to(&instance.owner, UPDATE_EVENT, outgoing)
            .map_err(|error| error.to_string())?;
        Ok(Value::Null)
    }
}

impl Plugins {
    pub(super) fn package_icon(
        &self,
        request: &Value,
        contribution: bool,
    ) -> Result<Value, String> {
        let id = field(request, "pluginId")?;
        let Some(plugin) = self.store.get(id)? else {
            return Ok(Value::Null);
        };
        let icon = if contribution {
            &request["icon"]
        } else {
            &plugin.manifest["icon"]
        };
        if icon["kind"] != "package" {
            return Ok(Value::Null);
        }
        if contribution
            && (!plugin.enabled || !array_contained(&plugin.manifest["contributes"], icon))
        {
            return Err("Plugin icon does not belong to an enabled contribution".into());
        }
        let archive = self.store.open_active(id)?;
        let light = field(icon, "light")?;
        let mut result =
            json!({"light":decode_image(&archive.read_file(light,512 * 1024)?,light,256)?});
        if let Some(dark) = icon["dark"].as_str() {
            result["dark"] = json!(decode_image(
                &archive.read_file(dark, 512 * 1024)?,
                dark,
                256
            )?);
        }
        Ok(result)
    }
}

fn array_contained(root: &Value, icon: &Value) -> bool {
    root.as_object().is_some_and(|items| {
        items.values().any(|items| {
            array(items)
                .iter()
                .any(|entry| entry.get("icon") == Some(icon))
        })
    })
}

fn find_view(host: &Plugins, id: &str) -> Result<Option<(InstalledPlugin, Value)>, String> {
    for plugin in host
        .store
        .list()?
        .into_iter()
        .filter(|plugin| plugin.enabled)
    {
        let view = array(&plugin.manifest["contributes"]["views"])
            .iter()
            .find(|view| view["id"] == id)
            .cloned();
        if let Some(view) = view {
            return Ok(Some((plugin, view)));
        }
    }
    Ok(None)
}

fn current(host: &Plugins, instance: &Instance) -> Result<InstalledPlugin, String> {
    host.store
        .get(&instance.plugin)?
        .filter(|record| {
            record.enabled
                && record.archive_sha256 == instance.digest
                && array(&record.manifest["contributes"]["views"])
                    .iter()
                    .any(|view| {
                        view["id"] == instance.view
                            && crate::plugin_context::evaluate(
                                &view["when"],
                                &host.context(&instance.context),
                            )
                    })
        })
        .ok_or_else(|| "Plugin view changed during the request".into())
}

fn notify_close(app: &AppHandle, id: &str, instance: Instance, reason: &str) {
    let _ = app.emit_to(
        &instance.owner,
        CLOSED_EVENT,
        json!({"instanceId":id,"pluginId":instance.plugin,"viewId":instance.view,"reason":reason}),
    );
    if let Some(guest) = instance.guest {
        let _ = guest.notify("plugin.view.message",json!({"viewId":instance.view,"message":{"kind":"host-ui.close","instanceId":instance.guest_id}}));
    }
}

fn decode_image(bytes: &[u8], path: &str, edge: u32) -> Result<String, String> {
    let png = if path.to_ascii_lowercase().ends_with(".svg") {
        svg_image(bytes, edge)?
    } else {
        raster_image(bytes, edge)?
    };
    if png.len() > 4 * 1024 * 1024 {
        return Err("Plugin image exceeds size limit".into());
    }
    Ok(format!("data:image/png;base64,{}", STANDARD.encode(png)))
}

fn raster_image(bytes: &[u8], edge: u32) -> Result<Vec<u8>, String> {
    let error = |error: std::io::Error| error.to_string();
    let mut input = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(error)?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(2048);
    limits.max_image_height = Some(2048);
    limits.max_alloc = Some(24 * 1024 * 1024);
    input.limits(limits);
    let mut raster = input.decode().map_err(|error| error.to_string())?;
    if raster.width().max(raster.height()) > edge {
        raster = raster.thumbnail(edge, edge);
    }
    let mut png = Cursor::new(Vec::new());
    raster
        .write_to(&mut png, image::ImageFormat::Png)
        .map_err(|error| error.to_string())?;
    Ok(png.into_inner())
}

fn svg_image(bytes: &[u8], edge: u32) -> Result<Vec<u8>, String> {
    use resvg::{
        tiny_skia::{Pixmap, Transform},
        usvg::{ImageHrefResolver, Options, Resolvers, Tree},
    };
    static REFERENCES: OnceLock<regex::Regex> = OnceLock::new();
    let svg = std::str::from_utf8(bytes).map_err(|error| error.to_string())?;
    if REFERENCES
        .get_or_init(|| {
            regex::Regex::new(
                r"(?i)<!doctype|<\?xml-stylesheet|\b(?:href|src)\s*=|@import|url\s*\(",
            )
            .unwrap()
        })
        .is_match(svg)
    {
        return Err("Plugin SVG references are unavailable".into());
    }
    let tree = Tree::from_data(
        bytes,
        &Options::default(),
        &Resolvers {
            image_href: ImageHrefResolver {
                resolve_data: Box::new(|_, _, _, _| None),
                resolve_string: Box::new(|_, _, _| None),
            },
        },
    )
    .map_err(|error| error.to_string())?;
    let size = tree.size();
    let scale = (edge as f32 / size.width().max(size.height())).min(1.0);
    let width = (size.width() * scale).ceil().max(1.0) as u32;
    let height = (size.height() * scale).ceil().max(1.0) as u32;
    let mut image = Pixmap::new(width, height).ok_or("Invalid plugin SVG dimensions")?;
    resvg::render(
        &tree,
        Transform::from_scale(scale, scale),
        &mut image.as_mut(),
    );
    image.encode_png().map_err(|error| error.to_string())
}

struct Contract {
    message: jsonschema::Validator,
    open: jsonschema::Validator,
    event: jsonschema::Validator,
}
fn contract() -> Result<&'static Contract, String> {
    static DEFS: OnceLock<Result<Contract, String>> = OnceLock::new();
    DEFS.get_or_init(|| {
        let schema: Value = serde_json::from_str(include_str!(
            "../../../../packages/plugin-contract/schema/plugin-contract.schema.json"
        ))
        .map_err(|error| error.to_string())?;
        let build = |name: &str| -> Result<jsonschema::Validator, String> {
            jsonschema::validator_for(
                &json!({"$ref":format!("#/$defs/{name}"),"$defs":schema["$defs"]}),
            )
            .map_err(|error| error.to_string())
        };
        Ok(Contract {
            message: build("HostDrawnViewMessage")?,
            open: build("HostDrawnViewOpenRequest")?,
            event: build("HostDrawnViewEvent")?,
        })
    })
    .as_ref()
    .map_err(Clone::clone)
}
