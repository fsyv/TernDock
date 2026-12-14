use std::collections::{BTreeMap, HashSet};
#[cfg(windows)]
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
#[cfg(windows)]
use std::fs::File;
#[cfg(windows)]
use std::io::Read;
use std::path::{Path, PathBuf};

#[cfg(windows)]
const CONFIG_LIMIT: u64 = 1024 * 1024;
#[cfg(windows)]
pub(super) const CLAUDE_CATALOG_ENV: &[&str] = &[
    "CLAUDE_CONFIG_DIR",
    "CLAUDE_CODE_EXECUTABLE",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_MODEL",
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
];
#[cfg(windows)]
const CODEBUDDY_CATALOG_ENV: &[&str] = &[
    "CODEBUDDY_CODE_PATH",
    "CODEBUDDY_API_KEY",
    "CODEBUDDY_AUTH_TOKEN",
    "CODEBUDDY_INTERNET_ENVIRONMENT",
    "CODEBUDDY_BASE_URL",
    "CODEBUDDY_MODEL",
    "CODEBUDDY_BIG_SLOW_MODEL",
    "CODEBUDDY_SMALL_FAST_MODEL",
];
#[cfg(windows)]
const WINDOWS_SUFFIXES: &[&str] = &[".exe", ".cmd", ".bat", ".com"];

#[derive(Clone)]
pub(crate) struct Environment {
    vars: BTreeMap<String, OsString>,
    directories: Vec<PathBuf>,
}

impl Environment {
    pub fn read() -> Self {
        let mut vars: BTreeMap<_, _> = std::env::vars_os()
            .filter_map(|(key, value)| {
                let key = key.into_string().ok()?;
                (!dangerous_key(&key)).then(|| (env_key(&key), value))
            })
            .collect();
        let directories = paths(&vars);
        if let Ok(path) = std::env::join_paths(&directories) {
            vars.insert(env_key("PATH"), path);
        }
        Self { vars, directories }
    }

    pub fn values(&self) -> &BTreeMap<String, OsString> {
        &self.vars
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.vars
            .get(&env_key(key))
            .and_then(|value| value.to_str())
    }

    #[cfg(windows)]
    pub fn has_value(&self, key: &str) -> bool {
        self.get(key).is_some_and(|value| !value.trim().is_empty())
    }

    pub fn home(&self) -> Option<PathBuf> {
        ["HOME", "USERPROFILE"]
            .iter()
            .find_map(|key| {
                self.vars
                    .get(&env_key(key))
                    .filter(|value| !value.is_empty())
                    .map(PathBuf::from)
            })
            .or_else(dirs::home_dir)
    }

    pub fn config_directory(&self, name: &str, default: &str) -> Option<PathBuf> {
        self.get(name)
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .or_else(|| self.home().map(|home| home.join(default)))
    }

    #[cfg(windows)]
    pub fn with_status_homes(&self, options: Option<&HashMap<String, String>>) -> Self {
        let mut child = self.clone();
        for (key, value) in options.into_iter().flatten() {
            let name = key.to_ascii_uppercase();
            if matches!(name.as_str(), "CODEX_HOME" | "HOME" | "USERPROFILE")
                && !value.contains('\0')
            {
                child.vars.insert(env_key(key), value.into());
            }
        }
        child
    }

    #[cfg(windows)]
    pub fn for_catalog(&self, options: Option<&HashMap<String, String>>, backend: &str) -> Self {
        let mut child = self.with_status_homes(options);
        if backend == "cursor" {
            child.vars.remove(&env_key("CURSOR_API_KEY"));
        }
        let allowed = catalog_env_keys(backend);
        for (key, value) in options.into_iter().flatten() {
            let key = key.to_ascii_uppercase();
            if allowed.contains(&key.as_str()) && !value.contains('\0') {
                child.vars.insert(env_key(&key), value.into());
            }
        }
        child
    }

    #[cfg(windows)]
    pub(super) fn claude_catalog_child(&self) -> Self {
        let mut child = self.clone();
        child.vars.remove(&env_key("CLAUDE_CODE_EXECUTABLE"));
        child.vars.insert(env_key("CLAUDE_CODE_ENTRYPOINT"), "sdk-ts".into());
        child
    }

    #[cfg(windows)]
    pub(super) fn codebuddy_catalog_child(&self) -> Self {
        let mut child = self.clone();
        child.vars.remove(&env_key("CODEBUDDY_CODE_PATH"));
        for (name, value) in [
            ("CODEBUDDY_CODE_ENTRYPOINT", "sdk-ts"),
            ("DISABLE_AUTOUPDATER", "1"),
            ("CODEBUDDY_DISABLE_AUTO_MEMORY", "1"),
        ] {
            child.vars.insert(env_key(name), value.into());
        }
        child
    }

    #[cfg(windows)]
    pub(super) fn with_codebuddy_thinking_budget(mut self, budget: Option<u64>) -> Self {
        if let Some(budget) = budget {
            self.vars.insert(env_key("MAX_THINKING_TOKENS"), budget.to_string().into());
        }
        self
    }

    #[cfg(windows)]
    pub fn status_key(
        &self,
        options: Option<&HashMap<String, String>>,
        key: &str,
    ) -> Option<String> {
        options
            .and_then(|overrides| overrides.get(key))
            .cloned()
            .or_else(|| self.get(key).map(str::to_owned))
    }

    pub fn resolve(&self, command: &str) -> Option<PathBuf> {
        if command.is_empty()
            || !command
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        {
            return None;
        }
        #[cfg(windows)]
        let extensions = self
            .get("PATHEXT")
            .unwrap_or(".COM;.EXE;.BAT;.CMD")
            .split(';')
            .filter(|suffix| {
                WINDOWS_SUFFIXES
                    .iter()
                    .any(|supported| supported.eq_ignore_ascii_case(suffix))
            })
            .collect::<Vec<_>>();
        for directory in &self.directories {
            #[cfg(windows)]
            for extension in &extensions {
                let candidate = directory.join(format!("{command}{extension}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
            #[cfg(not(windows))]
            {
                let candidate = directory.join(command);
                if executable(&candidate) {
                    return Some(candidate);
                }
            }
        }
        None
    }
}

#[cfg(windows)]
pub(super) fn catalog_env_keys(backend: &str) -> &'static [&'static str] {
    match backend {
        "claude" => CLAUDE_CATALOG_ENV,
        "codebuddy" => CODEBUDDY_CATALOG_ENV,
        "codex" => &["OPENAI_API_KEY", "OPENAI_BASE_URL"],
        "grok" => &["GROK_CONFIG_DIR", "XAI_API_KEY"],
        "mimo" => &[
            "MIMOCODE_BIN", "MIMOCODE_BIN_PATH", "MIMOCODE_HOME", "MIMOCODE_CONFIG",
            "MIMOCODE_CONFIG_DIR", "MIMOCODE_DISABLE_PROJECT_CONFIG",
            "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME",
        ],
        "opencode" => &[
            "OPENCODE_BIN", "OPENCODE_CONFIG", "OPENCODE_CONFIG_CONTENT", "OPENCODE_CONFIG_DIR",
            "OPENCODE_DISABLE_PROJECT_CONFIG", "OPENCODE_DISABLE_MODELS_FETCH",
            "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME",
        ],
        "copilot" => &[
            "COPILOT_CLI_PATH", "COPILOT_HOME", "COPILOT_DISABLE_KEYTAR", "COPILOT_TELEMETRY_DISABLED",
            "COPILOT_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN", "GH_CONFIG_DIR",
        ],
        _ => &[],
    }
}

#[cfg(windows)]
pub(super) fn explicit_path(input: &str) -> Option<PathBuf> {
    let path = Path::new(input);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    #[cfg(windows)]
    if path.extension().is_none() {
        for extension in WINDOWS_SUFFIXES {
            let candidate = path.with_extension(extension.trim_start_matches('.'));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    executable(&path).then_some(path)
}

#[cfg(windows)]
fn executable(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|extension| {
                WINDOWS_SUFFIXES
                    .iter()
                    .any(|suffix| suffix[1..].eq_ignore_ascii_case(extension))
            })
}

#[cfg(not(windows))]
fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

fn env_key(key: &str) -> String {
    if cfg!(windows) {
        key.to_ascii_uppercase()
    } else {
        key.into()
    }
}

fn dangerous_key(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper.starts_with("BASH_FUNC_")
        || matches!(
            upper.as_str(),
            "LD_PRELOAD"
                | "LD_LIBRARY_PATH"
                | "DYLD_INSERT_LIBRARIES"
                | "DYLD_LIBRARY_PATH"
                | "DYLD_FRAMEWORK_PATH"
                | "NODE_OPTIONS"
                | "ELECTRON_RUN_AS_NODE"
                | "PYTHONPATH"
                | "RUBYLIB"
                | "PERL5LIB"
                | "BASH_ENV"
                | "ENV"
                | "CDPATH"
                | "PROMPT_COMMAND"
        )
}

fn paths(vars: &BTreeMap<String, OsString>) -> Vec<PathBuf> {
    let inherited = vars
        .get(&env_key("PATH"))
        .map(OsString::as_os_str)
        .unwrap_or_else(|| OsStr::new(""));
    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |candidate: PathBuf| {
        if !candidate.is_absolute() {
            return;
        }
        let value = candidate.as_os_str().to_string_lossy();
        let key = if cfg!(windows) {
            value.trim_end_matches(['/', '\\']).to_lowercase()
        } else {
            value.into_owned()
        };
        if seen.insert(key) {
            paths.push(candidate);
        }
    };
    #[cfg(windows)]
    for path in registry_paths(vars) {
        add(path);
    }
    for path in std::env::split_paths(inherited) {
        add(path);
    }
    // Finder launches apps with a minimal PATH and does not run shell profiles.
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = vars.get("HOME") {
            add(Path::new(home).join(".local/bin"));
            add(Path::new(home).join(".npm-global/bin"));
        }
        for directory in ["/opt/homebrew/bin", "/usr/local/bin", "/Applications/Codex.app/Contents/Resources"] {
            add(PathBuf::from(directory));
        }
    }
    #[cfg(windows)]
    for (key, suffix) in [
        ("APPDATA", "npm"),
        ("LOCALAPPDATA", "pnpm"),
        ("LOCALAPPDATA", "Yarn/bin"),
    ] {
        if let Some(base) = vars.get(key) {
            let directory = Path::new(base).join(suffix);
            if directory.is_dir() {
                add(directory);
            }
        }
    }
    paths
}

#[cfg(windows)]
fn registry_paths(vars: &BTreeMap<String, OsString>) -> Vec<PathBuf> {
    use winreg::{
        RegKey,
        enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ},
    };
    let keys = [
        (
            HKEY_LOCAL_MACHINE,
            r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
        ),
        (HKEY_CURRENT_USER, "Environment"),
    ];
    let mut dirs = Vec::new();
    for (hive, subkey) in keys {
        let root = RegKey::predef(hive);
        let Ok(path) = root
            .open_subkey_with_flags(subkey, KEY_READ)
            .and_then(|key| key.get_value::<String, _>("Path"))
        else {
            continue;
        };
        let expanded = expand_refs(&path, vars);
        dirs.extend(
            expanded
                .split(';')
                .map(|part| PathBuf::from(part.trim().trim_matches('"'))),
        );
    }
    dirs
}

#[cfg(windows)]
fn expand_refs(path: &str, vars: &BTreeMap<String, OsString>) -> String {
    static REF: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"%([^%]+)%").unwrap());
    REF.replace_all(path, |found: &regex::Captures<'_>| {
        vars.get(&found[1].to_ascii_uppercase())
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_else(|| found[0].to_owned())
    })
    .into_owned()
}

#[cfg(windows)]
pub(super) fn read_bounded(path: &Path) -> Option<Vec<u8>> {
    let file = File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > CONFIG_LIMIT {
        return None;
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(CONFIG_LIMIT + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= CONFIG_LIMIT).then_some(bytes)
}

#[cfg(all(test, windows))]
#[test]
fn copilot_uses_external_installations_and_respects_custom_paths() {
    use super::copilot_catalog::{launch, selected_path};

    let dir = tempfile::tempdir().unwrap();
    let mut env = Environment {
        vars: BTreeMap::new(),
        directories: vec![dir.path().to_owned()],
    };
    assert!(launch(&env, None).is_none());
    let custom = dir.path().join("custom cli.exe");
    env.vars.insert(env_key("COPILOT_CLI_PATH"), custom.clone().into());
    assert!(selected_path(&env).is_none());
    std::fs::write(&custom, b"").unwrap();
    assert_eq!(launch(&env, None), Some((custom.clone(), None)));

    let on_path = dir.path().join("copilot.EXE");
    std::fs::write(&on_path, b"").unwrap();
    assert_eq!(selected_path(&env), Some(on_path.clone()));
    assert_eq!(launch(&env, None), Some((on_path, None)));
    assert_eq!(launch(&env, custom.to_str()), Some((custom.clone(), None)));
    std::fs::remove_file(&custom).unwrap();
    assert!(launch(&env, custom.to_str()).is_none());
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn macos_mcp_resolves_user_and_homebrew_paths_without_empty_or_relative_entries() {
        let vars = BTreeMap::from([
            ("PATH".to_owned(), OsString::from(":/usr/bin:.:/usr/local/bin:relative")),
            ("HOME".to_owned(), OsString::from("/Users/Example User")),
        ]);
        let dirs = paths(&vars);
        assert_eq!(dirs.first().unwrap(), Path::new("/usr/bin"));
        assert_eq!(dirs.iter().filter(|p| *p == Path::new("/usr/local/bin")).count(), 1);
        assert!(dirs.contains(&PathBuf::from("/Users/Example User/.local/bin")));
        assert!(dirs.contains(&PathBuf::from("/opt/homebrew/bin")));
        assert!(dirs.iter().all(|p| p.is_absolute()));
    }
}
