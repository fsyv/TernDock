use std::collections::HashSet;
use std::net::Ipv6Addr;
use std::path::{Path, PathBuf};

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::Serialize;

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Kind {
    Ssh,
    Telnet,
    Jms,
    TerminalPath,
}

impl Kind {
    fn scheme(self) -> &'static str {
        match self {
            Self::Ssh => "ssh",
            Self::Telnet => "telnet",
            Self::Jms => "jms",
            Self::TerminalPath => "",
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Intent {
    pub(super) kind: Kind,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tab_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    shell: Option<String>,
    #[serde(skip)]
    pub(super) via_command_line: bool,
}

pub(super) fn collect(
    args: &[String],
    cwd: &Path,
    ssh: bool,
    jms: bool,
    secondary: bool,
) -> Vec<Intent> {
    if let Some(scheme) = args.get(1).and_then(|arg| arg.strip_prefix(SHELL_URL_ARG)) {
        // Windows substitutes an external URL for the command's %1. Keep
        // shell activation on the URL-only path, even if malformed input
        // adds extra command-line tokens.
        if let [_, _, url] = args
            && let Some((prefix, _)) = trim(url).split_once("://")
            && prefix.eq_ignore_ascii_case(scheme)
            && let Some(kind) = match scheme {
                "ssh" if ssh => Some(Kind::Ssh),
                "telnet" if ssh => Some(Kind::Telnet),
                "jms" if jms => Some(Kind::Jms),
                _ => None,
            }
        {
            return vec![url_intent(kind, url.clone(), None, false)];
        }
        return Vec::new();
    }
    let secure = parse_secure_crt(args);
    let mut operands = secure
        .as_ref()
        .map(|parsed| parsed.operands.clone())
        .unwrap_or_default();
    // Option values are data even if they happen to start with a URL scheme.
    if secure.is_none() {
        operands.extend(option_operands(args, |arg| PUTTY_VALUES.contains(&arg)));
    }
    operands.extend(option_operands(args, |arg| {
        matches!(arg, OPEN_PATH | OPEN_SHELL)
    }));
    let [mut ssh_urls, mut telnet_urls, mut jms_urls] = [Vec::new(), Vec::new(), Vec::new()];
    for (index, arg) in args.iter().enumerate().skip(1) {
        if operands.contains(&index) {
            continue;
        }
        let Some((prefix, _)) = trim(arg).split_once("://") else {
            continue;
        };
        let (kind, urls) = match prefix.to_ascii_lowercase().as_str() {
            "ssh" => (Kind::Ssh, &mut ssh_urls),
            "telnet" => (Kind::Telnet, &mut telnet_urls),
            "jms" => (Kind::Jms, &mut jms_urls),
            _ => continue,
        };
        urls.push(url_intent(kind, arg.clone(), None, false));
    }
    if ssh_urls.is_empty() && telnet_urls.is_empty() && jms_urls.is_empty() {
        let target = match secure {
            Some(parsed) => parsed.target,
            None => parse_putty(args),
        };
        if let Some(target) = target {
            let mut intents = vec![target];
            if !secondary {
                intents.extend(open_terminal_intents(args, cwd));
            }
            return intents;
        }
    }
    if secondary {
        if !jms_urls.is_empty() {
            return if jms { jms_urls } else { Vec::new() };
        }
        if ssh && !telnet_urls.is_empty() {
            return telnet_urls;
        }
        if ssh && !ssh_urls.is_empty() {
            return ssh_urls;
        }
        return open_terminal_intents(args, cwd);
    }
    if !ssh {
        ssh_urls.clear();
        telnet_urls.clear();
    }
    if !jms {
        jms_urls.clear();
    }
    ssh_urls.extend(telnet_urls);
    ssh_urls.extend(jms_urls);
    ssh_urls.extend(open_terminal_intents(args, cwd));
    ssh_urls
}

const OPEN_PATH: &str = "--open-terminal-path";
const OPEN_SHELL: &str = "--open-terminal-shell";
pub(super) const SHELL_URL_ARG: &str = "--netcatty-shell-url=";
const PUTTY_VALUES: &[&str] = &[
    "-P",
    "-p",
    "-l",
    "-pw",
    "-pwfile",
    "-load",
    "-i",
    "-m",
    "-cmd",
    "-L",
    "-R",
    "-D",
    "-nc",
    "-hostkey",
    "-loghost",
    "-sercfg",
    "-sessionlog",
    "-sshlog",
    "-sshrawlog",
    "-proxycmd",
    "-newtab",
    "-title",
    "-url",
];
const PUTTY_SWITCHES: &[&str] = &[
    "-1",
    "-2",
    "-4",
    "-6",
    "-ipv4",
    "-ipv6",
    "-A",
    "-a",
    "-C",
    "-N",
    "-T",
    "-t",
    "-X",
    "-x",
    "-v",
    "-agent",
    "-pagent",
    "-pageant",
    "-noagent",
    "-nopagent",
    "-nopageant",
    "-share",
    "-noshare",
    "-batch",
    "-nethack",
    "-pgpfp",
    "-cleanup",
    "-help",
    "-no-antispoof",
    "-sanitise-stderr",
    "-sanitise-stdout",
    "-no-sanitise-stderr",
    "-no-sanitise-stdout",
    "-restrict-acl",
    "-restrict_acl",
    "-restrictacl",
];
const CRT_VALUES: &[&str] = &[
    "/l",
    "/p",
    "/password",
    "/auth",
    "/i",
    "/passphrase",
    "/s",
    "/n",
    "/titlebar",
    "/log",
    "/logappend",
    "/firewall",
    "/fwfirewall",
    "/proxy",
];
const CRT_SWITCHES: &[&str] = &["/t", "/new", "/x", "/c", "/v", "/a", "/z"];

#[derive(Clone, Copy)]
struct Host<'a> {
    hostname: &'a str,
    username: Option<&'a str>,
    port: Option<u16>,
}

#[derive(Default)]
struct Options<'a> {
    username: Option<&'a str>,
    password: Option<&'a str>,
    port: Option<u16>,
    tab_name: Option<&'a str>,
}

struct SecureParse {
    operands: HashSet<usize>,
    target: Option<Intent>,
}

fn trim(value: &str) -> &str {
    value.trim_matches(|c| {
        matches!(c, '\t'..='\r' | ' ' | '\u{00a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}'
            | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
    })
}

fn nonempty(value: &str) -> Option<&str> {
    (!value.is_empty()).then_some(value)
}

fn parse_port(value: &str) -> Option<u16> {
    let value = trim(value);
    for (prefix, radix) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        if value
            .get(..2)
            .is_some_and(|candidate| candidate.eq_ignore_ascii_case(prefix))
        {
            let digits = &value[2..];
            return (!digits.starts_with('+'))
                .then(|| u16::from_str_radix(digits, radix).ok())
                .flatten()
                .filter(|port| *port > 0);
        }
    }
    let port = value.parse::<f64>().ok()?;
    ((1.0..=65535.0).contains(&port) && port.fract() == 0.0).then_some(port as u16)
}

fn ipv4_parts(value: &str) -> Option<[&str; 4]> {
    let mut parts = value.split('.');
    let result = [parts.next()?, parts.next()?, parts.next()?, parts.next()?];
    if parts.next().is_some()
        || result.iter().any(|part| {
            !(1..=3).contains(&part.len()) || !part.bytes().all(|byte| byte.is_ascii_digit())
        })
    {
        return None;
    }
    Some(result)
}

fn plausible_ipv6(value: &str) -> bool {
    value.bytes().filter(|byte| *byte == b':').take(2).count() == 2
}

fn display_ip(value: &str) -> bool {
    ipv4_parts(value).is_some_and(|parts| parts.iter().all(|part| part.parse::<u8>().is_ok()))
        || value
            .split_once('%')
            .map_or(value, |(ip, _)| ip)
            .parse::<Ipv6Addr>()
            .is_ok()
}

fn host(value: &str) -> Option<Host<'_>> {
    let value = nonempty(trim(value))?;
    if value.starts_with('-') {
        return None;
    }
    let (username, host) = value
        .rsplit_once('@')
        .map_or((None, value), |(user, host)| {
            (nonempty(trim(user)), trim(host))
        });
    let (hostname, port) = if let Some(bracketed) = host.strip_prefix('[') {
        let (hostname, rest) = bracketed.split_once(']')?;
        let port = if rest.is_empty() {
            None
        } else {
            Some(parse_port(rest.strip_prefix(':')?)?)
        };
        (hostname, port)
    } else if !plausible_ipv6(host) && host.contains(':') {
        let (hostname, port) = host.rsplit_once(':')?;
        (hostname, Some(parse_port(port)?))
    } else {
        (host, None)
    };
    Some(Host {
        hostname: nonempty(trim(hostname))?,
        username,
        port,
    })
}

impl Host<'_> {
    fn score(self) -> u8 {
        1 + u8::from(self.username.is_some()) * 4
            + u8::from(self.port.is_some()) * 2
            + if ipv4_parts(self.hostname).is_some() || plausible_ipv6(self.hostname) {
                3
            } else {
                u8::from(self.hostname.contains('.')) * 2
            }
    }
}

fn electron_entry(index: usize, arg: &str, args: &[String]) -> bool {
    index == 1
        && args.first().is_some_and(|binary| {
            matches!(
                binary
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or_default()
                    .to_ascii_lowercase()
                    .as_str(),
                "electron" | "electron.exe"
            )
        })
        && arg.rsplit_once('.').is_some_and(|(_, ext)| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "js" | "cjs" | "mjs" | "asar"
            )
        })
}

fn noise(index: usize, arg: &str, args: &[String]) -> bool {
    index == 0
        || arg == "."
        || arg.starts_with("--")
        || (!arg.contains('@') && (arg.contains(['/', '\\']) || electron_entry(index, arg, args)))
}

fn option_operands(args: &[String], is_option: impl Fn(&str) -> bool) -> HashSet<usize> {
    let mut operands = HashSet::new();
    let mut index = 1;
    while index < args.len() {
        if is_option(&args[index]) && index + 1 < args.len() {
            index += 1;
            operands.insert(index);
        }
        index += 1;
    }
    operands
}

fn parse_putty(args: &[String]) -> Option<Intent> {
    if !args.iter().any(|arg| {
        matches!(
            arg.as_str(),
            "-ssh" | "-telnet" | "-pw" | "-pwfile" | "-l" | "-P" | "-p"
        )
    }) {
        return None;
    }
    let mut protocol = Kind::Ssh;
    let mut options = Options::default();
    let mut targets = Vec::new();
    let mut tokens = args.iter().enumerate();
    while let Some((index, arg)) = tokens.next() {
        if arg.is_empty() || noise(index, arg, args) || PUTTY_SWITCHES.contains(&arg.as_str()) {
            continue;
        }
        match arg.as_str() {
            "-ssh" => protocol = Kind::Ssh,
            "-telnet" => protocol = Kind::Telnet,
            "-raw" | "-rlogin" | "-serial" | "-ssh-connection" | "-supdup" => return None,
            arg if PUTTY_VALUES.contains(&arg) => {
                let (_, value) = tokens.next()?;
                match arg {
                    "-pwfile" | "-i" | "-hostkey" | "-loghost" => return None,
                    "-P" | "-p" => options.port = Some(parse_port(value)?),
                    "-l" => options.username = Some(nonempty(trim(value))?),
                    "-pw" => options.password = Some(nonempty(value)?),
                    "-newtab" => options.tab_name = Some(nonempty(trim(value))?),
                    _ => {
                        nonempty(trim(value))?;
                    }
                }
            }
            arg if arg.starts_with('-') => return None,
            arg => {
                if trim(arg).bytes().all(|byte| byte.is_ascii_digit())
                    && let Some(port) = parse_port(arg)
                {
                    options.port.get_or_insert(port);
                } else if let Some(target) = host(arg) {
                    targets.push(target);
                }
            }
        }
    }
    let (chosen, target) = targets
        .iter()
        .enumerate()
        .rev()
        .max_by_key(|(_, host)| host.score())?;
    if options.tab_name.is_none() && target.username.is_some() {
        let mut others = targets.iter().enumerate().filter(|(index, host)| {
            *index != chosen && target.hostname != host.hostname && display_ip(host.hostname)
        });
        if let Some((_, other)) = others.next()
            && others.next().is_none()
        {
            options.tab_name = Some(other.hostname);
        }
    }
    if options.tab_name.is_none() {
        options.tab_name = options
            .username
            .or(target.username)
            .filter(|user| user.contains(['@', '#', '/', '|']))
            .and_then(|user| {
                user.split(['@', '#', '/', '|'])
                    .rev()
                    .filter_map(host)
                    .map(|host| host.hostname)
                    .find(|name| *name != target.hostname && display_ip(name))
            });
    }
    Some(connection(protocol, target, options))
}

fn parse_secure_crt(args: &[String]) -> Option<SecureParse> {
    let flags: Vec<_> = args.iter().map(|arg| arg.to_ascii_lowercase()).collect();
    let all_operands = option_operands(args, |arg| {
        CRT_VALUES.contains(&arg.to_ascii_lowercase().as_str()) || PUTTY_VALUES.contains(&arg)
    });
    if !flags.iter().enumerate().skip(1).any(|(index, flag)| {
        !all_operands.contains(&index)
            && matches!(
                flag.as_str(),
                "/ssh" | "/ssh1" | "/ssh2" | "/telnet" | "/password" | "/passphrase"
            )
    }) {
        return None;
    }
    let mut operands = option_operands(args, |arg| {
        CRT_VALUES.contains(&arg.to_ascii_lowercase().as_str())
    });
    let result = parse_secure_target(args, &flags);
    if let Some((target, consumed)) = result {
        operands.extend(consumed);
        Some(SecureParse {
            operands,
            target: Some(target),
        })
    } else {
        Some(SecureParse {
            operands,
            target: None,
        })
    }
}

fn parse_secure_target(args: &[String], flags: &[String]) -> Option<(Intent, Vec<usize>)> {
    let mut protocol = Kind::Ssh;
    let mut target = None;
    let mut options = Options::default();
    let mut consumed = Vec::new();
    let mut tokens = flags.iter().enumerate();
    while let Some((index, flag)) = tokens.next() {
        let arg = &args[index];
        match flag.as_str() {
            "" => continue,
            "/serial" | "/rlogin" | "/tapi" => return None,
            "/ssh" | "/ssh1" | "/ssh2" => protocol = Kind::Ssh,
            "/telnet" => protocol = Kind::Telnet,
            flag if CRT_SWITCHES.contains(&flag) => {}
            flag if CRT_VALUES.contains(&flag) => {
                let (operand, _) = tokens.next()?;
                let value = &args[operand];
                match flag {
                    "/l" => options.username = Some(nonempty(trim(value))?),
                    "/p" => options.port = Some(parse_port(value)?),
                    "/password" => options.password = Some(nonempty(value)?),
                    "/n" => options.tab_name = Some(nonempty(trim(value))?),
                    _ => {
                        nonempty(trim(value))?;
                    }
                }
                consumed.push(operand);
            }
            _ => {
                if index > 0 && arg.starts_with('/') && !electron_entry(index, arg, args) {
                    return None;
                }
                if is_url(arg) {
                    continue;
                }
                if !noise(index, arg, args) {
                    if arg.starts_with('-') {
                        return None;
                    }
                    if let Some(host) = host(arg)
                        && target.replace(host).is_some()
                    {
                        return None;
                    }
                }
            }
        }
        consumed.push(index);
    }
    Some((connection(protocol, &target?, options), consumed))
}

fn is_url(value: &str) -> bool {
    let Some((scheme, _)) = trim(value).split_once("://") else {
        return false;
    };
    let mut letters = scheme.bytes();
    letters
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic())
        && letters.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'.' | b'-'))
}

const URI_PART: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

fn connection(kind: Kind, target: &Host<'_>, options: Options<'_>) -> Intent {
    let mut url = format!("{}://", kind.scheme());
    let username = options.username.or(target.username);
    if let Some(username) = username {
        url.extend(utf8_percent_encode(username, URI_PART));
    }
    if let Some(password) = options.password {
        url.push(':');
        url.extend(utf8_percent_encode(password, URI_PART));
    }
    if username.is_some() || options.password.is_some() {
        url.push('@');
    }
    let bracket = target.hostname.contains(':');
    if bracket {
        url.push('[');
    }
    url.push_str(target.hostname);
    if bracket {
        url.push(']');
    }
    if let Some(port) = options.port.or(target.port) {
        url.push(':');
        url.push_str(&port.to_string());
    }
    url_intent(kind, url, options.tab_name.map(str::to_owned), true)
}

fn url_intent(kind: Kind, url: String, tab_name: Option<String>, via_command_line: bool) -> Intent {
    Intent {
        kind,
        url: Some(url),
        tab_name,
        path: None,
        shell: None,
        via_command_line,
    }
}

fn terminal_arg(value: &str) -> Option<(&str, Option<&str>)> {
    let (key, value) = value
        .split_once('=')
        .map_or((value, None), |(key, value)| (key, Some(value)));
    matches!(key, OPEN_PATH | OPEN_SHELL).then_some((key, value))
}

fn unquote(value: &str) -> &str {
    let value = trim(value);
    for quote in ['"', '\''] {
        if let Some(inner) = value
            .strip_prefix(quote)
            .and_then(|value| value.strip_suffix(quote))
        {
            return trim(inner);
        }
    }
    value
}

fn open_terminal_intents(args: &[String], cwd: &Path) -> Vec<Intent> {
    let mut requests = Vec::new();
    let mut path = None;
    let mut shell = None;
    let mut tokens = args.iter().skip(1).peekable();
    while let Some(arg) = tokens.next() {
        let Some((key, value)) = terminal_arg(arg) else {
            continue;
        };
        let value = value.or_else(|| {
            tokens
                .next_if(|candidate| terminal_arg(candidate).is_none())
                .map(String::as_str)
        });
        if (key == OPEN_PATH && path.is_some()) || (key == OPEN_SHELL && shell.is_some()) {
            requests.push((path.take(), shell.take()));
        }
        if let Some(value) = value.and_then(|value| nonempty(unquote(value))) {
            if key == OPEN_PATH {
                path = Some(value);
            } else if value.encode_utf16().count() <= 4096 && !value.contains('\0') {
                shell = Some(value.to_owned());
            }
        }
    }
    requests.push((path, shell));
    requests
        .into_iter()
        .filter_map(|(path, shell)| {
            let path = match path {
                Some(path) => Some(resolve_terminal_path(path, cwd)?),
                None => None,
            };
            (path.is_some() || shell.is_some()).then_some(Intent {
                kind: Kind::TerminalPath,
                path,
                shell,
                url: None,
                tab_name: None,
                via_command_line: true,
            })
        })
        .collect()
}

fn resolve_terminal_path(value: &str, cwd: &Path) -> Option<PathBuf> {
    let value = if !value.ends_with("..") {
        value.strip_suffix('.').unwrap_or(value)
    } else {
        value
    };
    let value = if value == "~" {
        dirs::home_dir()?
    } else if let Some(relative) = value.strip_prefix("~/") {
        dirs::home_dir()?.join(relative)
    } else {
        cwd.join(value)
    };
    let path = std::path::absolute(value).ok()?;
    let metadata = path.metadata().ok()?;
    if metadata.is_dir() {
        Some(path)
    } else if metadata.is_file() {
        path.parent().map(Path::to_path_buf)
    } else {
        None
    }
}
