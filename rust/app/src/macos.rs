//! Native macOS shell setup and lookups for the running PTY.
#[cfg(target_os = "macos")]
use std::{env, ffi::OsString, path::Path, process::Stdio, time::Duration};

#[cfg(target_os = "macos")]
const UTF8_LOCALE: &str = "en_US.UTF-8";

/// LaunchServices supplies a minimal PATH. Keep inherited entries first and
/// append installed Homebrew directories, without sourcing user shell scripts.
#[cfg(target_os = "macos")]
pub(crate) fn shell_path(inherited: Option<&std::ffi::OsStr>) -> OsString {
    let inherited = inherited
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/usr/bin:/bin:/usr/sbin:/sbin".as_ref());
    let mut paths: Vec<_> = env::split_paths(inherited).collect();
    let mut prefixes = ["/opt/homebrew", "/usr/local"];
    if cfg!(target_arch = "x86_64") {
        prefixes.reverse();
    }
    for prefix in prefixes {
        for name in ["bin", "sbin"] {
            let dir = Path::new(prefix).join(name);
            if !paths.contains(&dir) && dir.is_dir() {
                paths.push(dir);
            }
        }
    }
    env::join_paths(paths).unwrap_or_else(|_| inherited.to_owned())
}

/// Apply defaults to a child only, before per-session overrides. A shell
/// started by Finder with no locale counts the bytes of Chinese input.
#[cfg(target_os = "macos")]
pub(crate) fn local_shell_defaults(command: &mut portable_pty::CommandBuilder) {
    command.env("PATH", shell_path(command.get_env("PATH")));
    if ["LC_ALL", "LC_CTYPE", "LANG"]
        .iter()
        .all(|key| command.get_env(key).is_none_or(|value| value.is_empty()))
    {
        command.env("LANG", UTF8_LOCALE);
    }
}

/// Finder starts applications without the interactive shell's PATH.
/// Respect an explicit PATH first, then prefer the native Homebrew install.
pub(crate) fn ffmpeg(
    apple_silicon: bool,
    find: impl FnMut(&str) -> Option<std::path::PathBuf>,
) -> Option<std::path::PathBuf> {
    let mut candidates = [
        "ffmpeg",
        "/opt/homebrew/bin/ffmpeg",
        "/usr/local/bin/ffmpeg",
    ];
    if !apple_silicon {
        candidates.swap(1, 2);
    }
    candidates.into_iter().find_map(find)
}

#[cfg(target_os = "macos")]
async fn output(program: &str, args: &[&str], limit: u64, seconds: u64) -> Option<Vec<u8>> {
    use tokio::{io::AsyncReadExt, process::Command, time::timeout};

    let mut child = Command::new(program)
        .args(args)
        // In the C locale lsof escapes non-ASCII bytes, even with -F0.
        .env("LC_ALL", UTF8_LOCALE)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    timeout(Duration::from_secs(seconds), async move {
        let mut bytes = Vec::new();
        child
            .stdout
            .take()?
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .await
            .ok()?;
        if bytes.len() as u64 > limit || !child.wait().await.ok()?.success() {
            return None;
        }
        Some(bytes)
    })
    .await
    .ok()?
}

#[cfg(target_os = "macos")]
pub(crate) async fn local_identity() -> (String, String) {
    let (user, host) = tokio::join!(
        output("/usr/bin/id", &["-un"], 4096, 2),
        output("/bin/hostname", &[], 4096, 2),
    );
    let text = |bytes: Option<Vec<u8>>, fallback: &str| {
        bytes
            .and_then(|value| String::from_utf8(value).ok())
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| std::env::var(fallback).unwrap_or_default())
    };
    (text(user, "USER"), text(host, "HOSTNAME"))
}

#[cfg(target_os = "macos")]
pub(crate) async fn cwd(pid: u32) -> Option<String> {
    // macOS has no /proc/<pid>/cwd. Query the live shell so a shell builtin
    // such as cd is reflected without running any commands in the user's PTY.
    let bytes = output(
        "/usr/sbin/lsof",
        &["-nP", "-a", "-p", &pid.to_string(), "-d", "cwd", "-F0ftn"],
        64 * 1024,
        2,
    )
    .await?;
    let escaped = parse_cwd(&bytes, pid)?;
    // lsof doubles literal backslashes. Never mistake escaped control
    // characters (for example "\\n") for ordinary path components.
    let mut path = String::with_capacity(escaped.len());
    let mut chars = escaped.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' && chars.next() != Some('\\') {
            return None;
        }
        path.push(ch);
    }
    Some(path)
}

fn parse_cwd(bytes: &[u8], pid: u32) -> Option<&str> {
    // NUL-delimited records prevent filenames from being parsed as fields.
    let mut fields = std::str::from_utf8(bytes).ok()?.split('\0');
    let actual = fields.next()?.strip_prefix('p')?.parse::<u32>().ok()?;
    if actual != pid || fields.next()?.trim_start_matches('\n') != "fcwd" {
        return None;
    }
    let mut is_directory = false;
    let mut path = None;
    for field in fields {
        if field.starts_with('\n') || field.starts_with('f') {
            break;
        }
        if let Some(kind) = field.strip_prefix('t') {
            is_directory = matches!(kind, "DIR" | "VDIR");
        }
        if let Some(name) = field.strip_prefix('n') {
            path = Some(name);
        }
    }
    path.filter(|path| {
        is_directory
            && path.starts_with('/')
            && !path.chars().any(char::is_control)
            && !path.ends_with(" (deleted)")
            && !path.ends_with(" (readlink: Permission denied)")
    })
}

#[cfg(target_os = "macos")]
pub(crate) async fn children(pid: u32) -> Vec<(u32, String)> {
    // Request only executable names. Arguments can contain sensitive data
    // and are unnecessary for the confirmation dialog.
    let bytes = output(
        "/bin/ps",
        &["-A", "-o", "pid=", "-o", "ppid=", "-o", "comm="],
        4 * 1024 * 1024,
        3,
    )
    .await
    .unwrap_or_default();
    parse_children(&String::from_utf8_lossy(&bytes), pid)
}

fn parse_children(text: &str, parent: u32) -> Vec<(u32, String)> {
    text.lines()
        .filter_map(|line| {
            let (pid, rest) = line.trim_start().split_once(char::is_whitespace)?;
            let (ppid, executable) = rest.trim_start().split_once(char::is_whitespace)?;
            if ppid.parse::<u32>().ok()? != parent {
                return None;
            }
            let child = pid.parse::<u32>().ok()?;
            let command = executable.trim().rsplit('/').next()?;
            (child != 0 && !command.is_empty()).then(|| (child, command.to_owned()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_ffmpeg_respects_path_then_native_homebrew_then_alternate_prefix() {
        use std::path::PathBuf;
        for (arm, preferred, alternate) in [
            (true, "/opt/homebrew/bin/ffmpeg", "/usr/local/bin/ffmpeg"),
            (false, "/usr/local/bin/ffmpeg", "/opt/homebrew/bin/ffmpeg"),
        ] {
            let executable = |name: &str| match name {
                "ffmpeg" => Some(PathBuf::from("/custom/bin/ffmpeg")),
                _ => Some(PathBuf::from(name)),
            };
            assert_eq!(ffmpeg(arm, executable), Some("/custom/bin/ffmpeg".into()));
            assert_eq!(
                ffmpeg(arm, |name| name.starts_with('/').then(|| name.into())),
                Some(preferred.into())
            );
            assert_eq!(
                ffmpeg(arm, |name| (name == alternate).then(|| name.into())),
                Some(alternate.into())
            );
            assert_eq!(ffmpeg(arm, |_| None), None);
        }
    }

    #[test]
    fn macos_lsof_preserves_unicode_spaces_and_directory_type() {
        let bytes = "p321\0\nfcwd\0tDIR\0n/Users/开发/My Project \0\n";
        assert_eq!(
            parse_cwd(bytes.as_bytes(), 321),
            Some("/Users/开发/My Project ")
        );
        assert_eq!(parse_cwd(bytes.as_bytes(), 322), None);
        assert_eq!(parse_cwd(b"p321\0\nfcwd\0tVDIR\0n/\0\n", 321), Some("/"));
    }

    #[test]
    fn macos_lsof_rejects_inaccessible_missing_and_non_directory_entries() {
        for output in [
            "p7\0\nfcwd\0tREG\0n/file\0\n",
            "p7\0\nftxt\0tDIR\0n/unrelated\0\n",
            "p7\0\nfcwd\0tDIR\0nrelative\0\n",
            "p7\0\nfcwd\0tDIR\0n/dir\nn/other\0\n",
            "p7\0\nfcwd\0tDIR\0n/secret (readlink: Permission denied)\0\n",
            "p7\0\nfcwd\0tDIR\0n/old (deleted)\0\n",
        ] {
            assert_eq!(parse_cwd(output.as_bytes(), 7), None);
        }
    }

    #[test]
    fn macos_ps_returns_only_direct_children_and_keeps_spaces_in_names() {
        let text =
            "   13    1 /bin/zsh\n  17  13 /opt/My App\n 21 17 git\n24\t13\tsleep\n99 13 \nbad row";
        assert_eq!(
            parse_children(text, 13),
            vec![(17, "My App".into()), (24, "sleep".into())]
        );
        assert!(parse_children(text, 88).is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_finder_defaults_preserve_custom_path_and_locale() {
        let mut command = portable_pty::CommandBuilder::new("/bin/zsh");
        command.env_clear();
        local_shell_defaults(&mut command);
        assert_eq!(command.get_env("LANG"), Some(UTF8_LOCALE.as_ref()));
        let path = command.get_env("PATH").unwrap();
        assert!(env::split_paths(path).any(|entry| entry == Path::new("/usr/bin")));
        if Path::new("/opt/homebrew/bin").is_dir() {
            assert!(env::split_paths(path).any(|entry| entry == Path::new("/opt/homebrew/bin")));
        }
        command.env("PATH", "/custom/bin:/opt/homebrew/bin");
        command.env("LANG", "zh_CN.UTF-8");
        local_shell_defaults(&mut command);
        assert_eq!(command.get_env("LANG"), Some("zh_CN.UTF-8".as_ref()));
        let paths: Vec<_> = env::split_paths(command.get_env("PATH").unwrap()).collect();
        assert_eq!(paths[0], Path::new("/custom/bin"));
        assert_eq!(
            paths
                .iter()
                .filter(|dir| *dir == Path::new("/opt/homebrew/bin"))
                .count(),
            1
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_login_zsh_uses_utf8_and_resized_pty() {
        use portable_pty::{CommandBuilder, PtySize, native_pty_system};
        use std::io::{BufRead, BufReader, Write};

        let dimensions = |rows, cols| PtySize {
            rows,
            cols,
            ..Default::default()
        };
        let pty = native_pty_system().openpty(dimensions(24, 80)).unwrap();
        let mut command = CommandBuilder::new("/bin/zsh");
        command.env_clear();
        local_shell_defaults(&mut command);
        // -f avoids loading user shell configuration. Keep the slave alive
        // until output has been consumed, as macOS discards unread PTY data.
        command.args([
            "-flc",
            r#"[[ -o login ]] && read -r -t 5 text && echo "length=${#text}" && stty size && read -r -t 5 ack"#,
        ]);
        let reader = BufReader::new(pty.master.try_clone_reader().unwrap());
        let mut writer = pty.master.take_writer().unwrap();
        let mut child = pty.slave.spawn_command(command).unwrap();
        drop(pty.slave);
        pty.master.resize(dimensions(42, 104)).unwrap();
        writeln!(writer, "中文").unwrap();
        let mut lines = Vec::new();
        for line in reader.lines() {
            lines.push(line.unwrap());
            if lines.last().is_some_and(|line| line == "42 104") {
                writeln!(writer, "ok").unwrap();
                break;
            }
        }
        assert!(child.wait().unwrap().success());
        assert!(lines.iter().any(|line| line == "length=2"), "{lines:?}");
        assert!(lines.iter().any(|line| line == "42 104"), "{lines:?}");
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn macos_native_probes_use_the_spawned_shell() {
        let directory = tempfile::Builder::new()
            .prefix("TernDock 目录 \\ ")
            .tempdir()
            .unwrap();
        let mut shell = tokio::process::Command::new("/bin/sh")
            .args(["-c", "/bin/cat; :"])
            .stdin(Stdio::piped())
            .current_dir(directory.path())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pid = shell.id().unwrap();
        let reported = cwd(pid).await;
        let running = children(pid).await;
        drop(shell.stdin.take());
        let _ = tokio::time::timeout(Duration::from_secs(2), shell.wait()).await;
        assert_eq!(
            std::fs::canonicalize(reported.expect("could not read macOS PTY cwd")).unwrap(),
            directory.path().canonicalize().unwrap()
        );
        assert!(running.iter().any(|(_, name)| name == "cat"));
    }
}
