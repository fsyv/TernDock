//! Local metadata only. Never enqueue caller-controlled strings, tool payloads,
//! screenshots, session identifiers, or returned/error text.
use std::{
    io::{self, Write},
    path::PathBuf,
    sync::mpsc::{SyncSender, sync_channel},
    time::Instant,
};

use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt};
use cap_std::{
    ambient_authority,
    fs::{Dir, Metadata, MetadataExt, OpenOptions, OpenOptionsExt},
};
use serde_json::{Value, json};

use super::{PermissionMode, catalog::TOOLS, timestamp};

const CURRENT: &str = "activity.jsonl";
const PREVIOUS: &str = "activity.previous.jsonl";
const MAX_BYTES: u64 = 256 * 1024;

pub(super) struct Audit(SyncSender<Value>);

impl Audit {
    pub(super) fn new(mut discovery: PathBuf) -> Self {
        discovery.pop();
        let directory = discovery;
        let (sender, receiver) = sync_channel::<Value>(128);
        // Slow or unavailable storage must never stall protocol I/O or
        // change whether an action is allowed, refused or retried.
        let _ = std::thread::Builder::new()
            .name("mcp-activity".into())
            .spawn(move || {
                while let Ok(event) = receiver.recv() {
                    if let Ok(dir) = Dir::open_ambient_dir(&directory, ambient_authority()) {
                        let _ = append(&dir, &format!("{event}\n"));
                    }
                }
            });
        Self(sender)
    }

    pub(super) fn begin(&self, message: &Value, mode: PermissionMode) -> Option<Call<'_>> {
        if message["method"] != "tools/call" {
            return None;
        }
        let name = &message["params"]["name"];
        let tool = TOOLS
            .iter()
            .find(|entry| entry.info["name"] == *name)
            .and_then(|entry| entry.info["name"].as_str())
            .unwrap_or("unknown");
        Some(Call {
            audit: self,
            tool,
            mode,
            start: Instant::now(),
        })
    }
}

pub(super) struct Call<'a> {
    audit: &'a Audit,
    tool: &'static str,
    mode: PermissionMode,
    start: Instant,
}

impl Call<'_> {
    pub(super) fn finish(self, response: Option<&Value>) {
        let status = match response {
            None => "noResponse",
            Some(reply) if reply.get("error").is_some() => "rpcError",
            Some(reply) if reply["result"]["isError"] == true => "toolError",
            Some(_) => "returned",
        };
        let _ = self.audit.0.try_send(json!({
            "at":timestamp(),"tool":self.tool,"mode":self.mode,
            "status":status,"durationMs":self.start.elapsed().as_millis() as u64,
        }));
    }
}

fn append(dir: &Dir, line: &str) -> io::Result<()> {
    let owner = dir.dir_metadata()?.uid();
    let check = |meta: &Metadata| {
        if meta.is_file()
            && meta.mode() & 0o777 == 0o600
            && meta.nlink() == 1
            && meta.uid() == owner
        {
            Ok(())
        } else {
            Err(io::Error::other("Invalid MCP activity file"))
        }
    };
    let size = |name: &str| match dir.symlink_metadata(name) {
        Ok(meta) => check(&meta).map(|()| meta.len()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(error),
    };
    if size(CURRENT)?.saturating_add(line.len() as u64) > MAX_BYTES {
        size(PREVIOUS)?;
        dir.rename(CURRENT, dir, PREVIOUS)?;
    }
    let mut options = OpenOptions::new();
    options
        .create(true)
        .append(true)
        .mode(0o600)
        .follow(FollowSymlinks::No);
    let mut file = dir.open_with(CURRENT, &options)?;
    check(&file.metadata()?)?;
    file.write_all(line.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_mcp_audit_keeps_only_bounded_catalog_metadata() {
        let (sender, receiver) = sync_channel(2);
        let audit = Audit(sender);
        assert!(
            audit
                .begin(&json!({"method":"initialize"}), PermissionMode::Confirm)
                .is_none()
        );
        for name in [
            "terminal_read_context",
            "sensitive-unknown",
            "terminal_execute",
        ] {
            let message = json!({"method":"tools/call","params":{"name":name,
                "arguments":{"sessionId":"sensitive-id","command":"sensitive-input"}}});
            audit
                .begin(&message, PermissionMode::Observer)
                .unwrap()
                .finish(Some(&json!({"error":{"message":"sensitive-error"}})));
        }
        let events: Vec<_> = receiver.try_iter().collect();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["tool"], "terminal_read_context");
        assert_eq!(events[1]["tool"], "unknown");
        assert_eq!(events[0]["mode"], "observer");
        assert_eq!(events[0]["status"], "rpcError");
        assert!(!json!(events).to_string().contains("sensitive"));
    }

    #[test]
    fn macos_mcp_audit_rotates_private_files_and_rejects_links() {
        let root = tempfile::tempdir().unwrap();
        let dir = Dir::open_ambient_dir(root.path(), ambient_authority()).unwrap();
        append(&dir, &"a".repeat(MAX_BYTES as usize)).unwrap();
        append(&dir, "b\n").unwrap();
        assert_eq!(dir.metadata(PREVIOUS).unwrap().len(), MAX_BYTES);
        assert_eq!(dir.metadata(CURRENT).unwrap().mode() & 0o777, 0o600);
        assert_eq!(dir.read_to_string(CURRENT).unwrap(), "b\n");
        dir.remove_file(CURRENT).unwrap();
        dir.hard_link(PREVIOUS, &dir, CURRENT).unwrap();
        assert!(append(&dir, "c\n").is_err());
        dir.remove_file(CURRENT).unwrap();
        std::os::unix::fs::symlink(PREVIOUS, root.path().join(CURRENT)).unwrap();
        assert!(append(&dir, "c\n").is_err());
        assert_eq!(dir.metadata(PREVIOUS).unwrap().len(), MAX_BYTES);
    }
}
