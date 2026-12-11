use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tauri::{Manager, WebviewWindow};
use uuid::Uuid;

use super::{SshSessions, Transport, exec};

const SIGNATURE: &str = "%d:%i:%s:%y:%z:%a";
const LIMIT: Duration = Duration::from_secs(5);

const PROBE: &str = r#"
receiver=$(ps -e -o pid= -o ppid= -o tty= -o stat= -o comm= 2>/dev/null | awk -v root="$PPID" '
  { parent[$1]=$2; tty[$1]=$3; state[$1]=$4; command[$1]=$5 }
  function under(p, depth) {
    for (depth=0; p!="" && depth<64; depth++) {
      if (p==root) return 1
      p=parent[p]
    }
    return 0
  }
  END {
    for (p in parent) {
      if (tty[p]!="?" && index(state[p],"+") && command[p] ~ /^(rz|lrz|rzsz|zz)$/ && under(p)) {
        if (receiver!="") exit 0
        receiver=p
      }
    }
    if (receiver!="") print receiver
  }')
[ -n "$receiver" ] || exit 0
dir=$(readlink "/proc/$receiver/cwd" 2>/dev/null) || exit 0
cd -- "$dir" || exit 0
signature=$1
shift
printf 'DIR\t%s\n' "$dir"
for name in "$@"; do
  [ -e "$name" ] || [ -L "$name" ] || continue
  value=$(stat -c "$signature" -- "$name" 2>/dev/null) || continue
  printf 'EXIST\t%s\t%s\n' "$name" "$value"
done
"#;

const PUBLISH: &str = r#"
set -eu
cd -- "$1"
incoming=$2 destination=$3 signature=$4 expected=$5 mode=$6 length=$7
[ -f "$incoming" ] && [ ! -L "$incoming" ]
[ "$(stat -c %s -- "$incoming")" = "$length" ]
[ -f "$destination" ] || [ -L "$destination" ]
[ "$(stat -c "$signature" -- "$destination")" = "$expected" ]
chmod "$mode" -- "$incoming"
mv -fT -- "$incoming" "$destination"
stat -c "$signature" -- "$destination"
"#;

const CLEANUP: &str = r#"
cd -- "$1" || exit 0
[ -f "$2" ] && [ ! -L "$2" ] || exit 0
rm -f -- "$2"
"#;

fn shell_command(script: &str, arguments: &[&str]) -> String {
    let script = exec::quote_path(script, false);
    let arguments = arguments
        .iter()
        .map(|value| exec::quote_path(value, false))
        .collect::<Vec<_>>()
        .join(" ");
    format!("exec sh -c {script} sh {arguments}")
}

#[derive(Clone)]
pub(crate) struct Conflict(Arc<Destination>);

struct Destination {
    transport: Arc<Transport>,
    directory: String,
    name: String,
    signature: Mutex<String>,
}

pub(crate) async fn find_conflicts(
    window: &WebviewWindow,
    session_id: &str,
    filenames: &[&str],
) -> HashMap<String, Conflict> {
    let transport = window
        .state::<SshSessions>()
        .get(window.label(), session_id)
        .filter(|session| session.output.protocol() == "start_ssh")
        .and_then(|session| session.transport.get().cloned());
    let Some(transport) = transport.filter(|transport| !transport.single_channel) else {
        return HashMap::new();
    };
    let mut args = Vec::with_capacity(filenames.len() + 1);
    args.push(SIGNATURE);
    args.extend_from_slice(filenames);
    let result = exec::run(&transport, shell_command(PROBE, &args), LIMIT, true).await;
    let Ok(result) = result else {
        return HashMap::new();
    };
    let Some(directory) = result.lines().find_map(|line| line.strip_prefix("DIR\t")) else {
        return HashMap::new();
    };
    if !directory.starts_with('/') || directory.chars().any(char::is_control) {
        return HashMap::new();
    }
    result
        .lines()
        .filter_map(|line| {
            let (name, signature) = line.strip_prefix("EXIST\t")?.split_once('\t')?;
            if !filenames.contains(&name)
                || file_mode(signature).is_none()
                || signature.chars().any(char::is_control)
            {
                return None;
            }
            Some((
                name.to_owned(),
                Conflict(Arc::new(Destination {
                    transport: Arc::clone(&transport),
                    directory: directory.to_owned(),
                    name: name.to_owned(),
                    signature: Mutex::new(signature.to_owned()),
                })),
            ))
        })
        .collect()
}

fn file_mode(signature: &str) -> Option<&str> {
    let (_, mode) = signature.rsplit_once(':')?;
    ((3..=4).contains(&mode.len()) && mode.bytes().all(|digit| matches!(digit, b'0'..=b'7')))
        .then_some(mode)
}

pub(crate) struct Replacement {
    destination: Arc<Destination>,
    incoming: Option<String>,
}

impl Conflict {
    pub(crate) fn replacement(&self) -> Replacement {
        Replacement {
            destination: Arc::clone(&self.0),
            incoming: Some(format!("netcatty-zmodem-{}.part", Uuid::new_v4().simple())),
        }
    }
}

impl Replacement {
    pub(crate) fn name(&self) -> Option<&str> {
        self.incoming.as_deref()
    }

    pub(crate) async fn publish(mut self, size: u32) -> Result<(), String> {
        let incoming = self
            .incoming
            .as_deref()
            .ok_or("ZMODEM replacement is unavailable")?;
        let destination = &self.destination;
        let signature = destination
            .signature
            .lock()
            .map_err(|error| error.to_string())?
            .clone();
        let mode = file_mode(&signature).ok_or("The existing file's mode is unavailable")?;
        let command = shell_command(
            PUBLISH,
            &[
                &destination.directory,
                incoming,
                &destination.name,
                SIGNATURE,
                &signature,
                mode,
                &size.to_string(),
            ],
        );
        let result = exec::run(&destination.transport, command, LIMIT, true)
            .await
            .map_err(|error| format!("Could not replace {}: {error}", destination.name))?;
        self.incoming = None;
        let signature = result.trim_end_matches(['\r', '\n']);
        if file_mode(signature).is_none() || signature.chars().any(char::is_control) {
            return Err(format!(
                "Could not verify the replacement for {}",
                destination.name
            ));
        }
        *destination
            .signature
            .lock()
            .map_err(|error| error.to_string())? = signature.into();
        Ok(())
    }
}

impl Drop for Replacement {
    fn drop(&mut self) {
        if let Some(incoming) = self.incoming.take() {
            let target = Arc::clone(&self.destination);
            tauri::async_runtime::spawn(async move {
                let command = shell_command(CLEANUP, &[&target.directory, &incoming]);
                let _ = exec::run(&target.transport, command, LIMIT, false).await;
            });
        }
    }
}
