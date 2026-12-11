use std::{
    fs,
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    time::{Duration, Instant, UNIX_EPOCH},
};

use rquickjs::{CatchResultExt, Context, Function, Promise, Runtime, function::Func};
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};

const MAX_SKILL_BYTES: usize = 24 * 1024;

#[tauri::command]
pub async fn ai_skills(window: WebviewWindow, operation: String, payload: Value) -> Value {
    let allowed =
        window.label() == "main" || (window.label() == "settings" && operation != "context");
    if !allowed
        || window
            .state::<crate::app_lock::AppLock>()
            .require_unlocked()
            .is_err()
    {
        return json!({"ok": false, "error": "Unauthorized IPC sender"});
    }
    let result = tauri::async_runtime::spawn_blocking(move || -> Result<Value, String> {
        let Some(asset) = window
            .app_handle()
            .asset_resolver()
            .get("rust-host/ai-skills.js".into())
        else {
            return Err("User Skills runtime is unavailable".into());
        };
        let profile = window
            .path()
            .app_data_dir()
            .map_err(|error| error.to_string())?;
        let root = profile.join("Skills");
        let payload = payload.to_string();
        if payload.len() > 4 * 1024 * 1024 {
            return Err("User Skills input is too large".into());
        }
        let result = request(asset.bytes, &profile, &root, &operation, payload)?;
        window
            .state::<crate::app_lock::AppLock>()
            .require_unlocked()?;
        if operation == "open" {
            crate::open_file::open_default(&root).map_err(|error| error.to_string())?;
        }
        Ok(result)
    })
    .await;
    match result {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => json!({"ok": false, "error": error}),
        Err(error) => json!({"ok": false, "error": error.to_string()}),
    }
}

fn request(
    script: Vec<u8>,
    profile: &Path,
    root: &Path,
    operation: &str,
    payload: String,
) -> Result<Value, String> {
    let runtime = Runtime::new().map_err(|error| error.to_string())?;
    runtime.set_memory_limit(64 * 1024 * 1024);
    runtime.set_max_stack_size(512 * 1024);
    let start = Instant::now();
    runtime.set_interrupt_handler(Some(Box::new(move || {
        start.elapsed() >= Duration::from_secs(5)
    })));
    let context = Context::full(&runtime).map_err(|error| error.to_string())?;
    let reply = context.with(|ctx| {
        let globals = ctx.globals();
        globals
            .set(
                "__skillsJoin",
                Func::from(|parts: String| {
                    serde_json::from_str::<Vec<String>>(&parts)
                        .unwrap_or_default()
                        .into_iter()
                        .collect::<PathBuf>()
                        .to_string_lossy()
                        .into_owned()
                }),
            )
            .catch(&ctx)
            .map_err(|error| error.to_string())?;
        let root = root.to_path_buf();
        globals
            .set(
                "__skillsFs",
                Func::from(move |op: String, path: String, content: String| {
                    match operate(&root, &op, Path::new(&path), &content) {
                        Ok(value) => json!({"ok": true, "value": value}),
                        Err(error) => {
                            let code = match error.kind() {
                                io::ErrorKind::NotFound => "ENOENT",
                                io::ErrorKind::PermissionDenied => "EACCES",
                                _ => "EIO",
                            };
                            json!({"ok": false, "error": error.to_string(), "code": code})
                        }
                    }
                    .to_string()
                }),
            )
            .catch(&ctx)
            .map_err(|error| error.to_string())?;
        ctx.eval::<(), _>(script)
            .catch(&ctx)
            .map_err(|error| error.to_string())?;
        let run: Function = globals
            .get("NetcattySkills")
            .catch(&ctx)
            .map_err(|error| error.to_string())?;
        let promise: Promise = run
            .call((profile.to_string_lossy().as_ref(), operation, payload))
            .catch(&ctx)
            .map_err(|error| error.to_string())?;
        promise
            .finish::<String>()
            .catch(&ctx)
            .map_err(|error| error.to_string())
    })?;
    serde_json::from_str(&reply).map_err(|error| error.to_string())
}

fn operate(root: &Path, operation: &str, path: &Path, content: &str) -> io::Result<Value> {
    let denied = || {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Path is outside the User Skills directory",
        )
    };
    let relative = path.strip_prefix(root).map_err(|_| denied())?;
    if relative
        .components()
        .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(denied());
    }
    if operation == "mkdir" && relative.as_os_str().is_empty() {
        fs::create_dir_all(root)?;
    }
    if crate::temp_dirs::linked(&fs::symlink_metadata(root)?) {
        return Err(denied());
    }
    match (operation, relative.as_os_str().is_empty()) {
        ("mkdir", true) => Ok(Value::Null),
        ("readdir", true) => {
            let mut files = Vec::new();
            for entry in fs::read_dir(root)? {
                let entry = entry?;
                if entry.file_name().to_str().is_none() {
                    continue;
                }
                let mut details = describe(&fs::symlink_metadata(entry.path())?);
                details["name"] = json!(entry.file_name().to_string_lossy());
                files.push(details);
            }
            files.sort_by(|left, right| left["name"].as_str().cmp(&right["name"].as_str()));
            Ok(json!(files))
        }
        ("writeFile", false) if relative == Path::new("README.txt") => {
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
            {
                Ok(mut file) => file.write_all(content.as_bytes())?,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
            Ok(Value::Null)
        }
        ("access" | "lstat" | "readFile", false) => {
            if relative.components().count() != 2
                || relative.file_name().is_none_or(|name| name != "SKILL.md")
                || path
                    .parent()
                    .and_then(|parent| fs::symlink_metadata(parent).ok())
                    .is_none_or(|data| !data.is_dir() || crate::temp_dirs::linked(&data))
            {
                return Err(denied());
            }
            let metadata = fs::symlink_metadata(path)?;
            match operation {
                "access" => Ok(Value::Null),
                "lstat" => Ok(describe(&metadata)),
                _ => {
                    if !metadata.is_file() || crate::temp_dirs::linked(&metadata) {
                        return Err(denied());
                    }
                    let mut bytes = Vec::new();
                    fs::File::open(path)?
                        .take(MAX_SKILL_BYTES as u64 + 1)
                        .read_to_end(&mut bytes)?;
                    if bytes.len() > MAX_SKILL_BYTES {
                        return Err(io::Error::other("SKILL.md is too large."));
                    }
                    Ok(json!(String::from_utf8_lossy(&bytes)))
                }
            }
        }
        _ => Err(denied()),
    }
}

fn describe(metadata: &fs::Metadata) -> Value {
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_millis() as u64);
    json!({"file": metadata.is_file(), "directory": metadata.is_dir(), "link": crate::temp_dirs::linked(metadata),
        "size": metadata.len(), "mtimeMs": modified})
}
