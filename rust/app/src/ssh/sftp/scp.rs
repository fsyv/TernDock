mod shell;
pub(super) mod wire;

use std::sync::atomic::Ordering;

use serde_json::{Value, json};

use super::{FilenameEncoding, Operation, READ_LIMIT, SftpConnection, path_bytes, path_text};
use crate::ssh::{Transport, exec};

pub(super) use shell::{UploadStage, realpath, stat};

pub(super) async fn probe(transport: &Transport) -> Result<(), String> {
    if transport.single_channel {
        return Err("This server does not support multiple SSH channels for SCP".into());
    }
    shell::home(transport).await?;
    shell::run(
        transport,
        "command -v scp >/dev/null 2>&1 || which scp >/dev/null 2>&1".into(),
    )
    .await?;
    Ok(())
}

pub(super) async fn remove_file(
    transport: &Transport,
    path: &str,
    gb18030: bool,
) -> Result<(), String> {
    let name = shell::quoted(path, gb18030)?;
    exec::run(
        transport,
        format!("rm -f -- {name}"),
        std::time::Duration::from_secs(5),
        false,
    )
    .await
    .map(drop)
}

fn parent(path: &str) -> &str {
    match path.rsplit_once('/') {
        Some(("", _)) => "/",
        Some((parent, _)) => parent,
        None => ".",
    }
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or_default()
}

fn valid_basename(name: &str) -> bool {
    !name.is_empty() && !matches!(name, "." | "..") && !name.contains(['/', '\0', '\r', '\n'])
}

fn encoded_basename(path: &str, gb18030: bool) -> Result<Vec<u8>, String> {
    exec::validate_path(path)?;
    let name = basename(path);
    if !valid_basename(name) {
        return Err("SCP needs a file name".into());
    }
    let name = path_bytes(name, gb18030);
    if name.as_bytes().contains(&b'/') || name.as_bytes().len() > 4096 {
        return Err("Invalid SCP file name".into());
    }
    Ok(name.as_bytes().to_vec())
}

fn decode(raw: &[u8], gb18030: bool) -> String {
    path_text(&raw.to_vec().into(), gb18030)
}

pub(super) async fn operate(
    connection: &SftpConnection,
    operation: Operation,
    encoding: &FilenameEncoding,
) -> Result<Value, String> {
    let ssh = &connection.ssh;
    let gb18030 = encoding.use_gb18030(&connection.gb18030);
    let quoted = |path: &str| shell::quoted(path, gb18030);
    match operation {
        Operation::Home => {
            let home = shell::home(ssh).await;
            Ok(match home {
                Ok(raw) => {
                    let detected = matches!(encoding, FilenameEncoding::Auto)
                        && std::str::from_utf8(&raw).is_err();
                    if detected {
                        connection.gb18030.store(true, Ordering::Release);
                    }
                    json!({ "success": true, "homeDir": decode(&raw, gb18030 || detected) })
                }
                Err(error) => json!({ "success": false, "error": error }),
            })
        }
        Operation::List { path } => shell::list(connection, &path, encoding)
            .await
            .map(Value::Array),
        Operation::Realpath { path } => shell::realpath(ssh, &path, gb18030)
            .await
            .map(|path| json!(path)),
        Operation::Stat { path, follow } => match stat(ssh, &path, gb18030, follow).await? {
            Some(attrs) => Ok(attrs.value(basename(&path), false)),
            None if !follow => Ok(Value::Null),
            None => Err("No such file".into()),
        },
        Operation::Read { path, binary } => {
            let mut result = Vec::new();
            wire::download(
                ssh,
                &path,
                gb18030,
                &mut result,
                Some(READ_LIMIT),
                |_, _| {},
                std::future::pending(),
            )
            .await?;
            Ok(if binary {
                json!(result)
            } else {
                json!(String::from_utf8_lossy(&result))
            })
        }
        Operation::WriteText { path, content } => {
            write(
                ssh,
                &path,
                gb18030,
                content.replace("\r\n", "\n").as_bytes(),
            )
            .await?;
            Ok(json!(true))
        }
        Operation::CreateEmpty { path } => {
            let name = quoted(&path)?;
            shell::run(ssh, format!("set -C && test ! -L {name} && : > {name}")).await?;
            Ok(json!(true))
        }
        Operation::WriteBinary { path, content } => {
            write(ssh, &path, gb18030, &content).await?;
            Ok(json!(true))
        }
        Operation::Mkdir { path } => {
            shell::run(ssh, format!("mkdir -p -- {}", quoted(&path)?)).await?;
            Ok(json!(true))
        }
        Operation::Delete {
            path,
            expected_type,
        } => {
            let info = stat(ssh, &path, gb18030, false)
                .await?
                .ok_or("No such file")?;
            if expected_type
                .as_deref()
                .is_some_and(|expected| expected != info.kind)
            {
                return Err("Remote path type changed".into());
            }
            let argument = quoted(&path)?;
            let command = if info.kind == "directory" {
                if !valid_basename(basename(path.trim_end_matches('/'))) {
                    return Err("Invalid directory removal path".into());
                }
                format!("[ ! -L {argument} ] && [ -d {argument} ] && rm -rf -- {argument}")
            } else {
                format!("rm -f -- {argument}")
            };
            shell::run(ssh, command).await?;
            Ok(json!(true))
        }
        Operation::Rename { old_path, new_path } => {
            let old = quoted(&old_path)?;
            let new = quoted(&new_path)?;
            shell::run(ssh, format!("mv -- {old} {new}")).await?;
            Ok(json!(true))
        }
        Operation::Chmod { path, mode } => {
            let mode = u32::from_str_radix(mode.trim(), 8).map_err(crate::ssh::message)?;
            if mode > 0o7777 {
                return Err("Invalid SCP permissions".into());
            }
            shell::run(ssh, format!("chmod {mode:04o} -- {}", quoted(&path)?)).await?;
            Ok(json!(true))
        }
    }
}

async fn write(ssh: &Transport, path: &str, gb18030: bool, mut bytes: &[u8]) -> Result<(), String> {
    let size = bytes.len() as u64;
    let stage = UploadStage::reserve(ssh, path, gb18030, false).await?;
    let result = async {
        wire::upload(
            ssh,
            &stage.path,
            gb18030,
            &mut bytes,
            (size, 0o600),
            |_, _| {},
            std::future::pending(),
        )
        .await?;
        stage.install(size, 0o644).await
    }
    .await;
    if result.is_err() {
        stage.cleanup().await;
    }
    result
}
