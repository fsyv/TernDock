use std::fs;
use std::io;
use std::path::{Path, PathBuf};
#[cfg(not(windows))]
use std::process::{Command, Stdio};

fn basename(input: &str) -> &str {
    let input = if cfg!(windows)
        && matches!(input.as_bytes(), [drive, b':', ..] if drive.is_ascii_alphabetic())
    {
        &input[2..]
    } else {
        input
    };
    match input
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
    {
        Some(name) if !matches!(name, "" | "." | "..") => name,
        _ => "download",
    }
}

pub(super) fn safe_name(input: &str) -> String {
    let name: String = basename(input)
        .chars()
        .map(|ch| {
            if ch.is_control()
                || (cfg!(windows) && matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
            {
                '_'
            } else {
                ch
            }
        })
        .collect();
    let name = if cfg!(windows) {
        name.trim_end_matches([' ', '.'])
    } else {
        &name
    };
    if cfg!(windows) {
        let device = name
            .split('.')
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase();
        if matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || ["COM", "LPT"].iter().any(|prefix| {
                device.strip_prefix(prefix).is_some_and(|digit| {
                    matches!(
                        digit,
                        "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                    )
                })
            })
        {
            return bounded(&format!("_{name}"), 255).to_owned();
        }
    }
    bounded(if name.is_empty() { "download" } else { name }, 255).to_owned()
}

fn bounded(input: &str, bytes: usize) -> &str {
    if input.len() <= bytes {
        return input;
    }
    let end = input.floor_char_boundary(bytes);
    &input[..end]
}

pub(super) fn filename(path: &Path) -> String {
    path.file_name().map_or_else(
        || "download".into(),
        |name| name.to_string_lossy().into_owned(),
    )
}

#[cfg(target_os = "linux")]
pub(super) fn is_attachment(header: &str) -> bool {
    header
        .split(';')
        .next()
        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("attachment"))
}

#[cfg(windows)]
pub(super) fn content_filename(header: &str) -> Option<String> {
    let mut quoted = false;
    let mut escaped = false;
    let parameters = header.split(|ch| {
        if escaped {
            escaped = false;
            return false;
        }
        match ch {
            '"' => quoted = !quoted,
            '\\' if quoted => escaped = true,
            ';' if !quoted => return true,
            _ => {}
        }
        false
    });
    let mut filename = None;
    for parameter in parameters.skip(1) {
        let Some((key, value)) = parameter.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        if key.eq_ignore_ascii_case("filename*") {
            let mut value = value.splitn(3, '\'');
            let charset = value.next().unwrap_or_default();
            let _language = value.next();
            if charset.eq_ignore_ascii_case("utf-8")
                && let Some(value) = value.next()
                && let Ok(decoded) = percent_encoding::percent_decode_str(value).decode_utf8()
                && !decoded.is_empty()
            {
                return Some(decoded.into_owned());
            }
        } else if filename.is_none() && key.eq_ignore_ascii_case("filename") && !value.is_empty() {
            filename = Some(
                match value
                    .strip_prefix('"')
                    .and_then(|value| value.strip_suffix('"'))
                {
                    Some(value) => {
                        let mut input = value.chars();
                        let mut result = String::new();
                        while let Some(ch) = input.next() {
                            result.push(if ch == '\\' {
                                input.next().unwrap_or(ch)
                            } else {
                                ch
                            });
                        }
                        result
                    }
                    None => value.to_owned(),
                },
            );
        }
    }
    filename.filter(|value| !value.is_empty())
}

fn candidate(name: &str, suffix: usize) -> String {
    if suffix == 0 {
        return name.to_owned();
    }
    let stem = Path::new(name)
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or(name);
    let extension = &name[stem.len()..];
    let count = format!(" ({suffix})");
    let extension = bounded(extension, 255 - count.len());
    let stem = bounded(stem, 255 - count.len() - extension.len());
    format!("{stem}{count}{extension}")
}

pub(super) fn available_name(
    root: &Path,
    name: &str,
    reserved: impl Fn(&Path) -> bool,
) -> io::Result<PathBuf> {
    for suffix in 0.. {
        let path = root.join(candidate(name, suffix));
        if reserved(&path) {
            continue;
        }
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(path),
            Err(error) => return Err(error),
            Ok(_) => continue,
        }
    }
    unreachable!("download destination names are sequential")
}

pub(super) fn publish(
    staged: &Path,
    preferred: &Path,
    reserved: impl Fn(&Path) -> bool,
) -> io::Result<(PathBuf, u64)> {
    let metadata = staged.symlink_metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::other("Invalid staged browser download"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(staged, fs::Permissions::from_mode(0o600))?;
    }
    let root = preferred
        .parent()
        .ok_or_else(|| io::Error::other("Missing download directory"))?;
    let name = filename(staged);
    let mut path = preferred.to_path_buf();
    let mut pending = tempfile::TempPath::try_from_path(staged)?;
    loop {
        match pending.persist_noclobber(&path) {
            Ok(()) => return Ok((path, metadata.len())),
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                pending = error.path;
                path = available_name(root, &name, &reserved)?;
            }
            Err(error) => return Err(error.error),
        }
    }
}

pub(super) fn save_as(source: &Path, destination: &Path) -> io::Result<()> {
    let mut input = fs::File::open(source)?;
    let parent = destination
        .parent()
        .ok_or_else(|| io::Error::other("Missing destination directory"))?;
    let mut output = tempfile::NamedTempFile::new_in(parent)?;
    io::copy(&mut input, &mut output)?;
    output.as_file().sync_all()?;
    output.persist(destination).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(not(windows))]
fn reveal_command(path: &Path) -> io::Result<Command> {
    #[cfg(target_os = "macos")]
    let mut app = {
        let mut app = Command::new("/usr/bin/open");
        app.arg("-R").arg(path);
        app
    };
    #[cfg(not(any(windows, target_os = "macos")))]
    let mut app = {
        let mut app = Command::new("gdbus");
        let url =
            url::Url::from_file_path(path).map_err(|()| io::Error::other("Invalid file path"))?;
        let url = url.as_str().replace('\\', "\\\\").replace('\'', "\\'");
        app.args([
            "call",
            "--session",
            "--dest",
            "org.freedesktop.FileManager1",
            "--object-path",
            "/org/freedesktop/FileManager1",
            "--method",
            "org.freedesktop.FileManager1.ShowItems",
        ])
        .arg(format!("['{url}']"))
        .arg("");
        app
    };
    Ok(app)
}

pub(super) fn reveal(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    let revealed = netcatty_windows_webview::desktop::reveal_file(path).is_ok();
    #[cfg(not(windows))]
    let revealed = reveal_command(path)?
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if revealed {
        return Ok(());
    }
    crate::open_file::open_default(
        path.parent()
            .ok_or_else(|| io::Error::other("Missing download directory"))?,
    )
}
