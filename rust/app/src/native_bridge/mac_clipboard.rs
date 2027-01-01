//! Bind a physical paste to the same connection and pasteboard owner.
//! All AppKit calls here run outside session and drop staging locks.
use super::{Packet, Value, json, paste_stamp};
use netcatty_macos_login::pasteboard::{self, Content};
use std::path::PathBuf;
use uuid::Uuid;

pub(crate) const CHANGED: &str = "剪贴板已变化，请重新粘贴。";
const PRIVATE: &str = "剪贴板内容已标记为私密，未发送";
const FILES: &str = "未能读取剪贴板文件，请重新复制或使用文件选择器";
const MANY: &str = "剪贴板文件过多或路径过长，请分批发送";

pub(crate) fn text_revision((revision, kind): (u64, Content)) -> Result<u64, &'static str> {
    match kind {
        Content::Text => Ok(revision),
        Content::Private => Err(PRIVATE),
        _ => Err("剪贴板中没有可键入的文本"),
    }
}

fn check(
    stamp: Option<&Value>,
    connection: Uuid,
    kind: &str,
    (revision, content): (u64, Content),
) -> Result<u64, &'static str> {
    if let Some(stamp) = stamp {
        if stamp != &paste_stamp(connection, kind, revision)
            || !matches!(
                (kind, content),
                ("file", Content::Files) | ("image", Content::Image)
            )
        {
            return Err(CHANGED);
        }
    }
    if content == Content::Private {
        return Err(PRIVATE);
    }
    // A manual image send may also have HTML and plain text representations.
    if kind == "image" && content == Content::Files {
        return Err("请使用「发送剪贴板中的文件」发送 Finder 文件。");
    }
    if kind == "file" && content != Content::Files {
        return Err(FILES);
    }
    Ok(revision)
}

pub(crate) fn bind(cmd: &mut Value, input: &Value, connection: Uuid) -> Result<(), String> {
    let kind = match cmd["action"].as_str() {
        Some("sendClipboardFiles") => "file",
        Some("sendImage") => "image",
        _ => return Ok(()),
    };
    let revision = check(
        input.get("pasteStamp"),
        connection,
        kind,
        pasteboard::content(),
    )?;
    cmd["clipboardRevision"] = json!(revision);
    Ok(())
}

// Use the same local-only path command as a native file picker. Even an
// older adapter must not re-read the clipboard after its IPC queue drains.
pub(crate) fn snapshot_files(cmd: &mut Value) -> Result<(), String> {
    if cmd["action"] != "sendClipboardFiles" {
        return Ok(());
    }
    let expected = cmd["clipboardRevision"].as_u64().ok_or(CHANGED)?;
    let paths = pasteboard::on_main(|| {
        if pasteboard::change_count() != expected {
            return Err(CHANGED);
        }
        let paths = arboard::Clipboard::new().and_then(|mut c| c.get().file_list());
        if pasteboard::change_count() != expected {
            return Err(CHANGED);
        }
        paths.map_err(|_| FILES)
    })?;
    *cmd = file_command(paths)?;
    Ok(())
}

fn file_command(paths: Vec<PathBuf>) -> Result<Value, &'static str> {
    if paths.is_empty()
        || !paths
            .iter()
            .all(|p| p.is_absolute() && p.to_str().is_some())
    {
        return Err(FILES);
    }
    if paths.len() > 2048 {
        return Err(MANY);
    }
    let cmd = json!({"type":"transfer","action":"send","paths":paths});
    Packet::json(&cmd).map_err(|_| MANY)?;
    Ok(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_paste_confirmations_expire_on_recopies_and_reconnects() {
        let connection = Uuid::new_v4();
        for (kind, content) in [("file", Content::Files), ("image", Content::Image)] {
            let stamp = json!(paste_stamp(connection, kind, 7));
            let permit = |id, revision, format| check(Some(&stamp), id, kind, (revision, format));
            assert_eq!(permit(connection, 7, content), Ok(7));
            assert_eq!(permit(connection, 8, content), Err(CHANGED));
            assert_eq!(permit(Uuid::new_v4(), 7, content), Err(CHANGED));
            assert_eq!(permit(connection, 7, Content::Private), Err(CHANGED));
            assert_eq!(check(None, connection, kind, (8, content)), Ok(8));
            assert_eq!(
                check(None, connection, kind, (8, Content::Private)),
                Err(PRIVATE)
            );
        }
        assert!(check(None, connection, "image", (8, Content::Files)).is_err());
        let image = json!(paste_stamp(connection, "image", 7));
        assert_eq!(
            check(Some(&image), connection, "file", (7, Content::Files)),
            Err(CHANGED)
        );
        assert_eq!(
            check(Some(&Value::Null), connection, "file", (7, Content::Files)),
            Err(CHANGED)
        );
    }

    #[test]
    fn macos_clipboard_files_become_bounded_local_selections() {
        let files = vec![PathBuf::from("/a/project"), PathBuf::from("/a/图片.png")];
        let cmd = file_command(files.clone()).unwrap();
        assert_eq!(
            cmd,
            json!({"type":"transfer","action":"send","paths":files})
        );
        assert_eq!(file_command(vec![]), Err(FILES));
        assert_eq!(file_command(vec!["relative".into()]), Err(FILES));
        assert_eq!(file_command(vec!["/a".into(); 2049]), Err(MANY));
        assert_eq!(
            file_command(vec![format!("/{}", "z".repeat(100)).into(); 700]),
            Err(MANY)
        );
    }

    #[test]
    fn macos_typing_does_not_use_a_finder_or_concealed_string() {
        for kind in [
            Content::Files,
            Content::Image,
            Content::Private,
            Content::Other,
        ] {
            assert!(text_revision((3, kind)).is_err());
        }
        assert_eq!(text_revision((3, Content::Text)), Ok(3));
    }
}
