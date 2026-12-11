use std::sync::{LazyLock, atomic::Ordering};
use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{basename, decode, encoded_basename, parent, valid_basename};
use crate::ssh::sftp::{FilenameEncoding, SftpConnection, original_path};
use crate::ssh::{Transport, exec};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const OUTPUT_LIMIT: usize = 16 * 1024 * 1024;

pub(super) fn quoted(path: &str, gb18030: bool) -> Result<String, String> {
    exec::validate_path(path)?;
    Ok(exec::quote_path(path, gb18030))
}

pub(super) async fn run(transport: &Transport, command: String) -> Result<(), String> {
    exec::run(transport, command, COMMAND_TIMEOUT, false)
        .await
        .map(drop)
}

async fn bytes(transport: &Transport, command: String) -> Result<Vec<u8>, String> {
    exec::run_bytes(transport, command, OUTPUT_LIMIT, COMMAND_TIMEOUT).await
}

pub(super) async fn home(transport: &Transport) -> Result<Vec<u8>, String> {
    let command = r#"if command -v base64 >/dev/null 2>&1; then printf "B64:"; printf "%s" "$HOME" | base64 | tr -d "\r\n"; elif command -v openssl >/dev/null 2>&1; then printf "B64:"; printf "%s" "$HOME" | openssl base64 | tr -d "\r\n"; else printf "RAW:%s" "$HOME"; fi"#;
    let result = bytes(transport, command.into()).await?;
    let path = if let Some(base64) = result.strip_prefix(b"B64:") {
        STANDARD.decode(base64).map_err(crate::ssh::message)?
    } else if let Some(raw) = result.strip_prefix(b"RAW:") {
        raw.to_vec()
    } else {
        return Err("Could not determine the SCP home directory".into());
    };
    if path.is_empty() {
        return Err("Could not determine the SCP home directory".into());
    }
    Ok(path)
}

pub(in crate::ssh::sftp) async fn realpath(
    transport: &Transport,
    path: &str,
    gb18030: bool,
) -> Result<String, String> {
    let q = quoted(original_path(path), gb18030)?;
    let command = format!(
        r#"realpath -- {q} 2>/dev/null || readlink -f -- {q} 2>/dev/null || (cd {q} 2>/dev/null && pwd -P) || (cd "$(dirname -- {q})" 2>/dev/null && printf "%s/%s\n" "$(pwd -P 2>/dev/null || pwd)" "$(basename -- {q})")"#
    );
    let result = bytes(transport, command).await?;
    let path = result
        .split(|byte| *byte == b'\n')
        .next()
        .unwrap_or_default();
    if path.is_empty() {
        return Err("Could not resolve remote path".into());
    }
    Ok(decode(path, gb18030))
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Attributes {
    pub(crate) kind: &'static str,
    pub(crate) size: Option<u64>,
    pub(crate) mtime: u64,
    mode: Option<String>,
    inode: Option<u64>,
    owner: Option<String>,
}

impl Attributes {
    pub(super) fn value(&self, name: &str, listing: bool) -> Value {
        let permissions = self.mode.as_deref().and_then(|mode| {
            if listing {
                mode.get(1..10).map(str::to_owned)
            } else {
                numeric_mode(mode).map(|mode| format!("{:o}", mode & 0o777))
            }
        });
        json!({
            "name": name, "type": self.kind, "size": self.size.unwrap_or_default(),
            "lastModified": self.mtime.saturating_mul(1000), "permissions": permissions,
            "owner": self.owner,
        })
    }
}

fn numeric_mode(text: &str) -> Option<u32> {
    let bits = text.as_bytes().get(1..10)?;
    let mut mode = 0;
    for (index, byte) in bits.iter().enumerate() {
        if matches!(byte, b'r' | b'w' | b'x' | b's' | b't') {
            mode |= 1 << (8 - index);
        }
        mode |= match (index, byte) {
            (2, b's' | b'S') => 0o4000,
            (5, b's' | b'S') => 0o2000,
            (8, b't' | b'T') => 0o1000,
            _ => 0,
        };
    }
    Some(mode)
}

fn file_kind(kind: &str) -> Option<&'static str> {
    match kind {
        "d" => Some("directory"),
        "l" => Some("symlink"),
        "f" => Some("file"),
        _ => None,
    }
}

pub(crate) async fn stat(
    transport: &Transport,
    path: &str,
    gb18030: bool,
    follow: bool,
) -> Result<Option<Attributes>, String> {
    let resolved;
    let path = if follow {
        resolved = realpath(transport, path, gb18030).await?;
        &resolved
    } else {
        path
    };
    let q = quoted(path, gb18030)?;
    let command = [
        format!("p={q}"),
        r#"if [ ! -e "$p" ] && [ ! -L "$p" ]; then echo "ENOENT" >&2; exit 2; fi"#.into(),
        r#"if [ -L "$p" ]; then t=l"#.into(),
        r#"elif [ -d "$p" ]; then t=d"#.into(),
        r#"else t=f; fi"#.into(),
        r#"mode=$(ls -ld -- "$p" 2>/dev/null | awk '{print $1}')"#.into(),
        r#"size=$(stat -c %s -- "$p" 2>/dev/null || stat -f %z -- "$p" 2>/dev/null || echo "?")"#.into(),
        r#"mtime=$(date -r "$p" +%s 2>/dev/null || stat -c %Y -- "$p" 2>/dev/null || stat -f %m -- "$p" 2>/dev/null || echo 0)"#.into(),
        r#"abs=$(cd "$(dirname -- "$p")" 2>/dev/null && printf "%s/%s\n" "$(pwd -P 2>/dev/null || pwd)" "$(basename -- "$p")" || printf "%s\n" "$p")"#.into(),
        r#"ino=$(stat -c %i -- "$p" 2>/dev/null || stat -f %i -- "$p" 2>/dev/null || echo)"#.into(),
        r#"printf "%s|%s|%s|%s|%s|%s\n" "$t" "${mode:-?}" "${size:-?}" "${mtime:-0}" "$abs" "${ino}""#.into(),
    ].join("; ");
    let output = match exec::run(transport, command, COMMAND_TIMEOUT, true).await {
        Ok(output) => output,
        Err(error)
            if error.starts_with("Remote command exited with code 2:")
                && error.lines().any(|line| line.trim().ends_with("ENOENT")) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let mut fields = output.trim().splitn(5, '|');
    let kind = fields
        .next()
        .and_then(file_kind)
        .ok_or("Invalid SCP status response")?;
    Ok(Some(Attributes {
        kind,
        mode: fields
            .next()
            .filter(|mode| mode.len() >= 10)
            .map(str::to_owned),
        size: fields.next().and_then(|field| field.parse().ok()),
        mtime: fields
            .next()
            .and_then(|field| field.parse().ok())
            .unwrap_or_default(),
        inode: fields
            .next()
            .and_then(|tail| tail.rsplit_once('|'))
            .and_then(|(_, inode)| inode.parse().ok()),
        owner: None,
    }))
}

fn record(line: &str) -> Option<(Vec<u8>, Attributes)> {
    let mut fields = line.splitn(6, '|');
    let kind = file_kind(fields.next()?)?;
    let mode = fields.next()?.to_owned();
    let size = fields.next()?.parse().ok();
    let mtime = fields.next()?.parse().unwrap_or_default();
    let name = STANDARD
        .decode(fields.next()?)
        .ok()
        .filter(|name| !name.is_empty())?;
    let owner = fields
        .next()
        .map(str::trim)
        .filter(|value| !matches!(*value, "" | "?" | "UNKNOWN"))
        .map(str::to_owned);
    Some((
        name,
        Attributes {
            kind,
            size,
            mtime,
            mode: Some(mode),
            owner,
            inode: None,
        },
    ))
}

fn list_command(q: &str) -> String {
    let script = r#"for f in * .[!.]* ..?*; do
  { [ -e "$f" ] || [ -L "$f" ]; } || continue
  [ "$f" = "." ] && continue
  [ "$f" = ".." ] && continue
  if [ -L "$f" ]; then t=l
  elif [ -d "$f" ]; then t=d
  else t=f; fi
  lsline=$(ls -ld -- "$f" 2>/dev/null)
  mode=$(printf "%s\n" "$lsline" | awk '{print $1}')
  owner=$(printf "%s\n" "$lsline" | awk '{print $3}')
  size=$(stat -c %s -- "$f" 2>/dev/null || stat -f %z -- "$f" 2>/dev/null || echo 0)
  [ -z "$size" ] && size=0
  mtime=$(date -r "$f" +%s 2>/dev/null || stat -c %Y -- "$f" 2>/dev/null || stat -f %m -- "$f" 2>/dev/null || echo 0)
  if command -v base64 >/dev/null 2>&1; then b64=$(printf "%s" "$f" | base64 2>/dev/null | tr -d "\r\n")
  elif command -v openssl >/dev/null 2>&1; then b64=$(printf "%s" "$f" | openssl base64 2>/dev/null | tr -d "\r\n")
  else b64=; fi
  printf "%s|%s|%s|%s|%s|%s\n" "$t" "${mode:-?}" "$size" "$mtime" "$b64" "${owner:-}"
done"#;
    format!("cd {q} || exit 1; {script}")
}

fn ls_entries(output: &str) -> impl Iterator<Item = (String, Attributes)> + '_ {
    static COLUMNS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"^([dlbcps\-][rwxsStT\-]{9})[+.@]?\s+\d+\s+(\S+)\s+\S+\s+(\d+)\s+\S+\s+\S+\s+\S+\s+(.+)$"
    ).unwrap()
    });
    output.lines().filter_map(|line| {
        let info = COLUMNS.captures(line)?;
        let mode = info.get(1)?.as_str();
        let kind = match mode.as_bytes().first()? {
            b'd' => "directory",
            b'l' => "symlink",
            _ => "file",
        };
        let name = info.get(4)?.as_str();
        let name = if kind == "symlink" {
            name.split_once(" -> ").map_or(name, |(name, _)| name)
        } else {
            name
        };
        let name = basename(name.trim_end_matches('/'));
        if !valid_basename(name) {
            return None;
        }
        Some((
            name.to_owned(),
            Attributes {
                kind,
                size: info.get(3)?.as_str().parse().ok(),
                mtime: 0,
                mode: Some(mode.to_owned()),
                owner: info.get(2).map(|value| value.as_str().into()),
                inode: None,
            },
        ))
    })
}

pub(super) async fn list(
    connection: &SftpConnection,
    path: &str,
    encoding: &FilenameEncoding,
) -> Result<Vec<Value>, String> {
    let path = original_path(path);
    let mut gb18030 = encoding.use_gb18030(&connection.gb18030);
    let q = quoted(path, gb18030)?;
    let primary = bytes(&connection.ssh, list_command(&q)).await;
    let names = if let Ok(output) = &primary
        && let Ok(text) = std::str::from_utf8(output)
        && let Some(records) = text
            .lines()
            .filter(|line| !line.is_empty())
            .map(record)
            .collect::<Option<Vec<_>>>()
    {
        if matches!(encoding, FilenameEncoding::Auto) {
            let has_invalid_utf8 = records
                .iter()
                .any(|(raw, _)| std::str::from_utf8(raw).is_err());
            let has_non_ascii = records.iter().any(|(raw, _)| !raw.is_ascii());
            if has_non_ascii {
                gb18030 = has_invalid_utf8;
                connection.gb18030.store(gb18030, Ordering::Release);
            }
        }
        records
            .into_iter()
            .map(|(raw, attrs)| (decode(&raw, gb18030), attrs))
            .collect::<Vec<_>>()
    } else {
        let output = bytes(
            &connection.ssh,
            format!("LC_ALL=C ls -la -- {q} 2>/dev/null || LC_ALL=C ls -la {q}"),
        )
        .await?;
        ls_entries(&decode(&output, gb18030)).collect()
    };
    let mut result = Vec::with_capacity(names.len());
    for (name, attrs) in names {
        if !valid_basename(&name) {
            continue;
        }
        let mut entry = attrs.value(&name, true);
        let link = if attrs.kind == "symlink" {
            let destination = format!("{}/{name}", path.trim_end_matches('/'));
            stat(&connection.ssh, &destination, gb18030, true)
                .await
                .ok()
                .flatten()
                .map(|info| info.kind)
        } else {
            None
        };
        entry["linkTarget"] = json!(link);
        result.push(entry);
    }
    Ok(result)
}

pub(crate) struct UploadStage<'a> {
    ssh: &'a Transport,
    gb18030: bool,
    pub(crate) path: String,
    destination: String,
    link: Option<String>,
    expected: Option<Attributes>,
}

impl<'a> UploadStage<'a> {
    pub(crate) async fn reserve(
        ssh: &'a Transport,
        path: &str,
        gb18030: bool,
        exclusive: bool,
    ) -> Result<Self, String> {
        encoded_basename(path, gb18030)?;
        let before = stat(ssh, path, gb18030, false).await?;
        if exclusive && before.is_some() {
            return Err("The temporary remote file already exists".into());
        }
        let (destination, link, expected) =
            if before.as_ref().is_some_and(|info| info.kind == "symlink") {
                let target = realpath(ssh, path, gb18030).await?;
                let resolved = stat(ssh, &target, gb18030, false).await?;
                if target == path || resolved.is_none() {
                    return Err("The SCP destination has a broken symbolic link".into());
                }
                (target, Some(path.into()), resolved)
            } else {
                (path.into(), None, before)
            };
        if expected.as_ref().is_some_and(|info| info.kind != "file") {
            return Err("The SCP destination is not a regular file".into());
        }
        let directory = parent(&destination);
        let stage = format!(
            "{}/.netcatty-{}.scp-part",
            directory.trim_end_matches('/'),
            Uuid::new_v4()
        );
        let dir = quoted(directory, gb18030)?;
        let q = quoted(&stage, gb18030)?;
        run(
            ssh,
            format!("mkdir -p -- {dir} && (umask 077; set -C; : > {q})"),
        )
        .await?;
        Ok(Self {
            ssh,
            gb18030,
            path: stage,
            destination,
            link,
            expected,
        })
    }

    pub(crate) async fn install(&self, size: u64, default_mode: u32) -> Result<(), String> {
        let actual = stat(self.ssh, &self.path, self.gb18030, false)
            .await?
            .ok_or("SCP staging file is missing")?;
        if actual.kind != "file" || actual.size.is_some_and(|actual| actual != size) {
            return Err("SCP staging file has an unexpected size or type".into());
        }
        let current = stat(self.ssh, &self.destination, self.gb18030, false).await?;
        if current != self.expected {
            return Err("The SCP destination changed during the transfer".into());
        }
        if let Some(link) = &self.link
            && realpath(self.ssh, link, self.gb18030).await? != self.destination
        {
            return Err("The SCP destination link changed during the transfer".into());
        }
        let mode = self
            .expected
            .as_ref()
            .and_then(|info| numeric_mode(info.mode.as_deref()?))
            .unwrap_or(default_mode);
        let stage = quoted(&self.path, self.gb18030)?;
        let target = quoted(&self.destination, self.gb18030)?;
        let command = format!(
            "[ ! -L {target} ] && [ ! -d {target} ] && chmod {mode:04o} -- {stage} && mv -f -- {stage} {target}"
        );
        run(self.ssh, command).await
    }

    pub(crate) async fn preserve_mtime(&self, seconds: u64) {
        let Ok(stage) = quoted(&self.path, self.gb18030) else {
            return;
        };
        let command = format!(
            "touch -d @{seconds} -- {stage} 2>/dev/null || touch -t \"$(date -u -r {seconds} +%Y%m%d%H%M.%S 2>/dev/null || date -u -d @{seconds} +%Y%m%d%H%M.%S 2>/dev/null)\" -- {stage} 2>/dev/null || true"
        );
        let _ = exec::run(self.ssh, command, Duration::from_secs(15), false).await;
    }

    pub(crate) async fn cleanup(&self) {
        let _ = super::remove_file(self.ssh, &self.path, self.gb18030).await;
    }
}
