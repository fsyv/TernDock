use std::collections::HashSet;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};
use tokio::time::timeout;

use crate::archive::{Kind, deadline, detect};
use crate::ssh::exec::{self, quote_path, validate_path};

use super::{SftpSessions, filename_encoding, path_bytes};

const ARCHIVE_OK: &str = "NETCATTY_ARCHIVE_RESULT:OK";
const ARCHIVE_EXISTS: &str = "NETCATTY_ARCHIVE_RESULT:EEXIST";

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Format {
    #[serde(rename = "tar.gz")]
    TarGzip,
    Zip,
}

impl Format {
    fn name(self) -> &'static str {
        match self {
            Self::TarGzip => "tar.gz",
            Self::Zip => "zip",
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateOptions {
    directory: String,
    paths: Vec<String>,
    archive_name: String,
    format: Format,
    #[serde(default)]
    overwrite: bool,
}

fn normalize_source(path: &str, name: &str) -> Result<String, String> {
    validate_path(path)?;
    if path.starts_with('/') || path.contains('\\') || path.split('/').any(|part| part == "..") {
        return Err("Archive source must stay inside the current directory".into());
    }
    let normalized = path
        .split('/')
        .filter(|part| !matches!(*part, "" | "."))
        .collect::<Vec<_>>()
        .join("/");
    if normalized.is_empty() {
        return Err("Cannot archive the current directory itself".into());
    }
    if normalized == name || descends_from(&normalized, name) {
        return Err("Archive output cannot be one of the selected sources".into());
    }
    Ok(normalized)
}

fn descends_from(path: &str, parent: &str) -> bool {
    path.strip_prefix(parent)
        .is_some_and(|rest| rest.starts_with('/'))
}

fn create_command(options: &CreateOptions, gb18030: bool) -> Result<String, String> {
    validate_path(&options.directory)?;
    validate_path(&options.archive_name)?;
    if !options.directory.starts_with('/') || options.directory.contains('\\') {
        return Err("Archive directory must be an absolute POSIX path".into());
    }
    let name = &options.archive_name;
    if matches!(name.as_str(), "." | "..") || name.contains(['/', '\\']) {
        return Err("Archive name must be a file name without a directory".into());
    }
    let format = options.format.name();
    let suffix = format!(".{format}");
    if name.len() <= suffix.len() || !name.to_ascii_lowercase().ends_with(&suffix) {
        return Err(format!("Archive name must end with {suffix}"));
    }
    if !(1..=1000).contains(&options.paths.len()) {
        return Err("Choose between 1 and 1000 items to archive".into());
    }
    let mut distinct = HashSet::new();
    let mut selected = Vec::new();
    for path in &options.paths {
        let normalized = normalize_source(path, name)?;
        if distinct.insert(normalized.clone()) {
            selected.push(normalized);
        }
    }
    let roots: Vec<_> = selected
        .iter()
        .filter(|path| !selected.iter().any(|parent| descends_from(path, parent)))
        .collect();
    let sources: Vec<_> = roots
        .iter()
        .map(|path| quote_path(&format!("./{path}"), gb18030))
        .collect();
    let mut lines = vec![
        "set -e".to_owned(),
        "umask 077".to_owned(),
        format!("cd {}", quote_path(&options.directory, gb18030)),
        format!("name={}", quote_path(name, gb18030)),
        r#"out="./$name""#.into(),
        "check_target() {".into(),
        r#"  if [ -L "$out" ] || { [ -e "$out" ] && [ ! -f "$out" ]; }; then"#.into(),
        "    echo 'Archive target must be a regular file, not a directory or symbolic link' >&2"
            .into(),
        "    exit 1".into(),
        "  fi".into(),
    ];
    lines.extend(sources.iter().map(|source| format!(
        r#"  if [ -e "$out" ] && [ "$out" -ef {source} ]; then echo 'Archive output refers to a selected source' >&2; exit 1; fi"#
    )));
    if !options.overwrite {
        lines.extend([
            r#"  if [ -e "$out" ]; then"#.into(),
            format!("    printf '%s\n' '{ARCHIVE_EXISTS}'"),
            "    exit 0".into(),
            "  fi".into(),
        ]);
    }
    lines.extend(["}".into(), "check_target".into()]);
    let mut parents = HashSet::new();
    for path in roots {
        for (at, _) in path.match_indices('/') {
            let parent = format!("./{}", &path[..at]);
            if parents.insert(parent.clone()) {
                let quoted = quote_path(&parent, gb18030);
                lines.push(format!("if [ -L {quoted} ]; then echo 'Archive source traverses a symbolic link' >&2; exit 1; fi"));
            }
        }
    }
    lines.extend(sources.iter().map(|source| format!(
        "if [ ! -e {source} ] && [ ! -L {source} ]; then echo 'Archive source no longer exists' >&2; exit 1; fi"
    )));
    let program = match options.format {
        Format::Zip => "zip",
        Format::TarGzip => "tar",
    };
    lines.extend([
        format!("command -v {program} >/dev/null 2>&1 || {{ echo '{program} is not installed on the remote host' >&2; exit 127; }}"),
        r#"stage=$(mktemp -d "./.netcatty-archive.XXXXXXXXXX")"#.into(),
        r#"trap 'rm -rf -- "$stage"' EXIT"#.into(),
        "trap 'exit 1' HUP INT TERM".into(),
        format!(r#"{} "$stage/$name" -- {} >/dev/null"#,
            match options.format { Format::TarGzip => "tar -czf", Format::Zip => "zip -q -r -y -nw -MM" },
            sources.join(" "),
        ),
        "check_target".into(),
    ]);
    if options.overwrite {
        lines.push(r#"mv -f -- "$stage/$name" ."#.into());
    } else {
        lines.extend([
            r#"if ! ln -- "$stage/$name" .; then"#.into(),
            r#"  if [ -f "$out" ] && [ ! -L "$out" ]; then"#.into(),
            format!("    printf '%s\n' '{ARCHIVE_EXISTS}'"),
            "    exit 0".into(),
            "  fi".into(),
            "  echo 'Could not publish archive without replacing an existing target' >&2".into(),
            "  exit 1".into(),
            "fi".into(),
        ]);
    }
    lines.push(format!("printf '%s\n' '{ARCHIVE_OK}'"));
    let command = lines.join("\n");
    if command.len() > 256 * 1024 {
        return Err("Archive selection is too large".into());
    }
    Ok(command)
}

#[tauri::command]
pub async fn create_sftp_archive(
    window: WebviewWindow,
    sftp_id: String,
    options: CreateOptions,
    encoding: Option<String>,
) -> Result<Value, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    let connection = window
        .state::<SftpSessions>()
        .get(window.label(), &sftp_id)?;
    if connection.ssh.single_channel {
        return Err("Remote archive operations require a separate SSH command channel".into());
    }
    let gb18030 = filename_encoding(encoding.as_deref())?.use_gb18030(&connection.gb18030);
    let command = create_command(&options, gb18030)?;
    let output = exec::run(&connection.ssh, command, Duration::from_secs(30 * 60), true).await?;
    match output.lines().last().map(str::trim) {
        Some(ARCHIVE_OK) => Ok(json!({ "success": true })),
        Some(ARCHIVE_EXISTS) => Ok(
            json!({ "success": false, "code": "EEXIST", "error": "An archive with this name already exists" }),
        ),
        _ => Err("Remote host did not confirm that the archive was created".into()),
    }
}

fn extract_command(path: &str, gb18030: bool) -> Result<String, String> {
    validate_path(path)?;
    if path.contains('\\') {
        return Err("Archive path must be a POSIX path".into());
    }
    let (parent, name) = path.rsplit_once('/').map_or((".", path), |(parent, name)| {
        (if parent.is_empty() { "/" } else { parent }, name)
    });
    let (kind, stem) = detect(name).ok_or("Unsupported archive type")?;
    let argument = if path.starts_with('/') {
        path.to_owned()
    } else {
        format!("./{path}")
    };
    let input = quote_path(&argument, gb18030);
    let directory = quote_path(parent, gb18030);
    let flag = match kind {
        Kind::Tar => "-xf",
        Kind::TarGzip => "-xzf",
        Kind::TarBzip2 => "-xjf",
        Kind::TarXz => "-xJf",
        Kind::TarZstd => "--zstd -xf",
        Kind::Zip => {
            return Ok(format!(
                "if command -v unzip >/dev/null 2>&1; then\n  unzip -qo {input} -d {directory} >/dev/null\nelif tar -tf {input} >/dev/null 2>&1; then\n  tar -xf {input} -C {directory}\nelse\n  echo 'unzip is not installed on the remote host' >&2\n  exit 127\nfi"
            ));
        }
        Kind::Gzip | Kind::Bzip2 | Kind::Xz => {
            let decoder = match kind {
                Kind::Gzip => "gzip",
                Kind::Bzip2 => "bzip2",
                _ => "xz",
            };
            let output = match parent {
                "/" => format!("/{stem}"),
                "." => format!("./{stem}"),
                _ => format!("{parent}/{stem}"),
            };
            if matches!(stem, "." | "..") {
                return Err("Invalid extraction destination".into());
            }
            let output = quote_path(&output, gb18030);
            return Ok(format!(
                r#"set -e
out={output}
archive={input}
stage=$(mktemp "${{out}}.netcatty-extract.XXXXXXXXXX")
trap 'rm -f -- "$stage"' EXIT
trap 'exit 1' HUP INT TERM
{decoder} -dc -- "$archive" > "$stage"
if [ -d "$out" ]; then
  echo 'extraction target is a directory' >&2
  exit 1
fi
mv -f -- "$stage" "$out"
trap - EXIT"#
            ));
        }
    };
    Ok(format!("tar {flag} {input} -C {directory}"))
}

#[tauri::command]
pub async fn extract_sftp_archive(
    window: WebviewWindow,
    sftp_id: String,
    path: String,
    encoding: Option<String>,
) -> Result<Value, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    let connection = window
        .state::<SftpSessions>()
        .get(window.label(), &sftp_id)?;
    if connection.ssh.single_channel {
        return Err("Remote archive operations require a separate SSH command channel".into());
    }
    let gb18030 = filename_encoding(encoding.as_deref())?.use_gb18030(&connection.gb18030);
    let command = extract_command(&path, gb18030)?;
    let size = timeout(Duration::from_secs(8), async {
        if let Some(sftp) = &connection.sftp {
            sftp.metadata(path_bytes(&path, gb18030))
                .await
                .ok()
                .and_then(|info| info.size)
        } else {
            super::scp::stat(&connection.ssh, &path, gb18030, true)
                .await
                .ok()
                .flatten()
                .and_then(|info| info.size)
        }
    })
    .await
    .ok()
    .flatten()
    .unwrap_or_default();
    exec::run(&connection.ssh, command, deadline(size), false).await?;
    Ok(json!({ "success": true }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_paths_and_quotes_archive_names_and_selected_files() {
        assert!(normalize_source("../outside", "output.zip").is_err());
        assert!(normalize_source("output.zip/content", "output.zip").is_err());
        assert!(extract_command("/tmp/payload\n.tar", false).is_err());
        let options = CreateOptions {
            directory: "/tmp/a'b".into(),
            paths: vec!["./-space here".into(), "dir".into(), "dir/nested".into()],
            archive_name: "name.zip".into(),
            format: Format::Zip,
            overwrite: false,
        };
        let command = create_command(&options, false).unwrap();
        assert!(command.contains("cd '/tmp/a'\\''b'"));
        assert!(
            command.contains(r#"zip -q -r -y -nw -MM "$stage/$name" -- './-space here' './dir'"#)
        );
        assert!(!command.contains("./dir/nested"));
    }
}
