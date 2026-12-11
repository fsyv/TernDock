mod parse;

use serde::Deserialize;
use serde_json::{Value, json};

use super::{Output, Target};

#[derive(Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Request {
    List,
    Images,
    Stats {
        ids: Option<Vec<String>>,
    },
    Inspect {
        container_id: String,
    },
    InspectImage {
        image_id: String,
    },
    Manage {
        container_id: String,
        action: ContainerAction,
        new_name: Option<String>,
    },
    ManageImage {
        #[serde(flatten)]
        action: ImageAction,
    },
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContainerAction {
    Start,
    Stop,
    Restart,
    Rm,
    Pause,
    Unpause,
    Kill,
    Rename,
}

#[derive(Deserialize)]
#[serde(
    tag = "action",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum ImageAction {
    Pull {
        image_ref: String,
    },
    Rm {
        image_id: Option<String>,
        force: Option<bool>,
        repository: Option<String>,
        tag: Option<String>,
    },
    Prune {
        all: Option<bool>,
    },
    Tag {
        image_id: String,
        repository: String,
        tag: Option<String>,
    },
}

#[derive(Clone, Copy)]
enum Runtime {
    Docker,
    Podman,
    Nerdctl,
}

impl Runtime {
    fn from_name(name: Option<&str>) -> Self {
        match name {
            Some("podman") => Self::Podman,
            Some("nerdctl") => Self::Nerdctl,
            _ => Self::Docker,
        }
    }

    fn binary(self) -> &'static str {
        match self {
            Self::Docker => "docker",
            Self::Podman => "podman",
            Self::Nerdctl => "nerdctl",
        }
    }

    fn socket_denied(self, output: &Output) -> bool {
        let text = format!("{}\n{}", output.stderr, output.stdout).to_ascii_lowercase();
        let needles: &[&str] = match self {
            Self::Docker => &["docker daemon", "docker.sock"],
            Self::Podman => &["podman.sock", "/run/podman", "podman daemon"],
            Self::Nerdctl => &["containerd.sock", "/run/containerd"],
        };
        text.contains("permission denied") && needles.iter().any(|needle| text.contains(needle))
    }

    fn failure(self, error: String) -> Value {
        let text = error.to_ascii_lowercase();
        if matches!(self, Self::Nerdctl)
            && (text.contains("rootless containerd")
                || text.contains("xdg_runtime_dir")
                || text.contains("cannot connect to the docker daemon")
                || (text.contains("containerd")
                    && [
                        "not running",
                        "connection refused",
                        "no such file",
                        "cannot connect",
                        "failed to connect",
                        "unavailable",
                    ]
                    .iter()
                    .any(|detail| text.contains(detail))))
        {
            return json!({"success": false, "errorCode": "nerdctlUnreachable"});
        }
        json!({"success": false, "error": error})
    }

    async fn execute(
        self,
        target: &Target,
        args: &[String],
        seconds: u64,
    ) -> Result<Output, Value> {
        let binary = self.binary();
        let result = target
            .run_cli(binary, args, seconds, None)
            .await
            .map_err(|error| self.failure(error))?;
        if result.succeeded() {
            return Ok(result);
        }
        if !self.socket_denied(&result) || target.is_windows() {
            return Err(self.failure(result.error(binary)));
        }

        let mut noninteractive = words(["-n", binary]);
        noninteractive.extend_from_slice(args);
        let fallback = target
            .run_cli("sudo", &noninteractive, seconds, None)
            .await
            .map_err(|error| self.failure(error))?;
        if fallback.succeeded() {
            return Ok(fallback);
        }
        let result = if let Some(password) = target.sudo_password() {
            let mut authenticated = words(["-S", "-p", "", binary]);
            authenticated.extend_from_slice(args);
            target
                .run_cli(
                    "sudo",
                    &authenticated,
                    seconds,
                    Some(&format!("{password}\n")),
                )
                .await
                .map_err(|error| self.failure(error))?
        } else {
            fallback
        };
        if result.succeeded() {
            Ok(result)
        } else {
            Err(self.failure(result.error(&format!("sudo {binary}"))))
        }
    }
}

fn words<const SIZE: usize>(words: [&str; SIZE]) -> Vec<String> {
    words.map(str::to_owned).into()
}

fn sanitized_id(value: &str) -> String {
    value
        .strip_prefix("sha256:")
        .unwrap_or(value)
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(64)
        .collect()
}

fn id(value: &str) -> Result<String, String> {
    let value = sanitized_id(value);
    if value.is_empty() {
        Err("Missing container or image id".into())
    } else {
        Ok(value)
    }
}

fn image_ref(value: &str) -> Result<String, String> {
    let reference: String = value.trim().chars().take(256).collect();
    if reference.is_empty() || reference.chars().any(char::is_control) {
        return Err("Missing or invalid image reference".into());
    }
    Ok(reference)
}

fn container_action(
    container_id: &str,
    action: ContainerAction,
    new_name: Option<&str>,
) -> Result<Vec<String>, String> {
    let id = id(container_id)?;
    let args = match action {
        ContainerAction::Start => words(["start", &id]),
        ContainerAction::Stop => words(["stop", &id]),
        ContainerAction::Restart => words(["restart", &id]),
        ContainerAction::Rm => words(["rm", "-f", &id]),
        ContainerAction::Pause => words(["pause", &id]),
        ContainerAction::Unpause => words(["unpause", &id]),
        ContainerAction::Kill => words(["kill", &id]),
        ContainerAction::Rename => {
            let name: String = new_name
                .unwrap_or_default()
                .trim()
                .chars()
                .take(128)
                .filter(|character| character.is_ascii_alphanumeric() || "_.-".contains(*character))
                .collect();
            if name.is_empty() {
                return Err("Invalid container name".into());
            }
            words(["rename", "--", &id, &name])
        }
    };
    Ok(args)
}

fn image_action(action: ImageAction) -> Result<(Vec<String>, u64), String> {
    let result = match action {
        ImageAction::Pull {
            image_ref: reference,
        } => (words(["pull", "--", &image_ref(&reference)?]), 600),
        ImageAction::Rm {
            image_id,
            force,
            repository,
            tag,
        } => {
            let repo = repository.as_deref().unwrap_or_default().trim();
            let tag = tag.as_deref().unwrap_or_default().trim();
            let tagged = !matches!(repo, "" | "<none>") && !matches!(tag, "" | "<none>");
            let mut args = words(["rmi"]);
            if !tagged && force == Some(true) {
                args.push("-f".into());
            }
            args.push("--".into());
            args.push(if tagged {
                image_ref(&format!("{repo}:{tag}"))?
            } else {
                id(image_id.as_deref().unwrap_or_default())?
            });
            (args, 15)
        }
        ImageAction::Prune { all } => {
            let mut args = words(["image", "prune"]);
            if all == Some(true) {
                args.push("-a".into());
            }
            args.push("-f".into());
            (args, 120)
        }
        ImageAction::Tag {
            image_id,
            repository,
            tag,
        } => {
            let repository = image_ref(&repository)?;
            let tag: String = tag
                .as_deref()
                .unwrap_or_default()
                .trim()
                .chars()
                .take(128)
                .collect();
            let tag = if tag.is_empty() { "latest" } else { &tag };
            let reference = image_ref(&format!("{repository}:{tag}"))?;
            (words(["tag", "--", &id(&image_id)?, &reference]), 15)
        }
    };
    Ok(result)
}

enum Response {
    Containers,
    Images,
    Stats,
    ContainerInspect,
    ImageInspect,
    Action,
}

pub(super) async fn operate(
    target: &Target,
    runtime: Option<&str>,
    request: Request,
) -> Result<Value, String> {
    let runtime = Runtime::from_name(runtime);
    let (args, duration, response) = match request {
        Request::List => (
            words(["ps", "-a", "--format", "{{json .}}"]),
            12,
            Response::Containers,
        ),
        Request::Images => (
            words(["images", "--format", "{{json .}}"]),
            12,
            Response::Images,
        ),
        Request::Stats { ids } => {
            let mut args = words(["stats", "--no-stream", "--format", "{{json .}}"]);
            args.extend(
                ids.into_iter()
                    .flatten()
                    .map(|value| sanitized_id(&value))
                    .filter(|id| !id.is_empty()),
            );
            (args, 15, Response::Stats)
        }
        Request::Inspect { container_id } => (
            words(["inspect", &id(&container_id)?]),
            10,
            Response::ContainerInspect,
        ),
        Request::InspectImage { image_id } => (
            words(["image", "inspect", &id(&image_id)?]),
            10,
            Response::ImageInspect,
        ),
        Request::Manage {
            container_id,
            action,
            new_name,
        } => (
            container_action(&container_id, action, new_name.as_deref())?,
            15,
            Response::Action,
        ),
        Request::ManageImage { action } => {
            let (args, duration) = image_action(action)?;
            (args, duration, Response::Action)
        }
    };
    let output = match runtime.execute(target, &args, duration).await {
        Ok(output) => output,
        Err(error) => return Ok(error),
    };
    let result = match response {
        Response::Containers => {
            json!({"success": true, "containers": parse::containers(&output.stdout)})
        }
        Response::Images => json!({"success": true, "images": parse::images(&output.stdout)}),
        Response::Stats => json!({"success": true, "stats": parse::stats(&output.stdout)}),
        Response::ContainerInspect | Response::ImageInspect => {
            let image = matches!(response, Response::ImageInspect);
            let inspect = parse::inspect(&output.stdout, image)?;
            json!({"success": true, "inspect": inspect})
        }
        Response::Action => {
            json!({"success": true, "stdout": output.stdout, "stderr": output.stderr, "code": output.code})
        }
    };
    Ok(result)
}
