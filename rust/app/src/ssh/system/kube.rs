use std::{collections::HashSet, sync::LazyLock};

use chrono::{DateTime, Utc};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};

use super::Target;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum Request {
    Contexts,
    Namespaces {
        context: String,
    },
    Pods {
        context: String,
        namespace: Option<String>,
    },
    Delete {
        context: String,
        namespace: Option<String>,
        pod: String,
    },
}

fn safe_argument(value: &str) -> bool {
    !value.is_empty()
        && value.encode_utf16().count() <= 512
        && !value
            .chars()
            .any(|character| character <= '\u{1f}' || character == '\u{7f}')
}

fn scope(context: String, namespace: Option<String>, error: &str) -> Result<Vec<String>, String> {
    if !safe_argument(&context) {
        return Err(error.into());
    }
    let mut args = vec!["--context".into(), context];
    if let Some(namespace) = namespace.filter(|namespace| !namespace.is_empty()) {
        if !safe_argument(&namespace) {
            return Err(error.into());
        }
        args.extend(["-n".into(), namespace]);
    }
    Ok(args)
}

fn classify_failure(error: String) -> Value {
    static FORBIDDEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bforbidden\b").unwrap());
    let lower = error.to_ascii_lowercase();
    let unavailable = [
        "couldn't get current server api group list",
        "couldnt get current server api group list",
        "could not get current server api group list",
        "unable to connect to the server",
        "connection refused",
        "dial tcp",
        "i/o timeout",
        "no such host",
        "network is unreachable",
        "context deadline exceeded",
        "tls handshake timeout",
    ];
    if !FORBIDDEN.is_match(&error) && unavailable.iter().any(|reason| lower.contains(reason)) {
        json!({"success": false, "errorCode": "clusterUnreachable"})
    } else {
        json!({"success": false, "error": error})
    }
}

fn parse_reply(stdout: &str, error: &str) -> Result<Value, String> {
    stdout
        .match_indices(['{', '['])
        .find_map(|(index, _)| serde_json::from_str(&stdout[index..]).ok())
        .ok_or_else(|| error.into())
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.is_empty())
}

fn contexts(stdout: &str) -> Result<Value, String> {
    let config = parse_reply(stdout, "Failed to parse Kubernetes contexts")?;
    let current = config["current-context"].as_str().unwrap_or_default();
    let contexts: Vec<_> = array(&config["contexts"])
        .iter()
        .filter_map(|entry| {
            let name = nonempty(&entry["name"])?;
            let namespace = nonempty(&entry["context"]["namespace"]).unwrap_or("default");
            Some(json!({"name": name, "namespace": namespace, "current": name == current}))
        })
        .collect();
    Ok(json!({"success": true, "contexts": contexts, "current": current}))
}

fn namespaces(stdout: &str) -> Result<Value, String> {
    let list = parse_reply(stdout, "Failed to parse Kubernetes namespaces")?;
    let namespaces: Vec<_> = array(&list["items"])
        .iter()
        .filter_map(|item| nonempty(&item["metadata"]["name"]))
        .collect();
    Ok(json!({"success": true, "namespaces": namespaces}))
}

fn age(timestamp: &Value, now: DateTime<Utc>) -> String {
    let Some(created) = timestamp
        .as_str()
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
    else {
        return String::new();
    };
    let seconds = (now - created.with_timezone(&Utc)).num_seconds().max(0);
    match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3599 => format!("{}m", seconds / 60),
        3600..=86399 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86400),
    }
}

fn display_status<'a>(metadata: &Value, status: &'a Value) -> &'a str {
    if nonempty(&metadata["deletionTimestamp"]).is_some() {
        return "Terminating";
    }
    let statuses = array(&status["initContainerStatuses"])
        .iter()
        .chain(array(&status["containerStatuses"]));
    if let Some(reason) = statuses
        .clone()
        .find_map(|container| nonempty(&container["state"]["waiting"]["reason"]))
    {
        return reason;
    }
    if let Some(reason) = status["reason"]
        .as_str()
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
    {
        return reason;
    }
    if let Some(reason) = statuses
        .filter_map(|container| nonempty(&container["state"]["terminated"]["reason"]))
        .find(|reason| *reason != "Completed")
    {
        return reason;
    }
    match nonempty(&status["phase"]).unwrap_or("Unknown") {
        "Succeeded" => "Completed",
        phase => phase,
    }
}

fn container_names(spec: &Value) -> Vec<&str> {
    let mut seen = HashSet::new();
    ["containers", "initContainers", "ephemeralContainers"]
        .into_iter()
        .flat_map(|kind| array(&spec[kind]))
        .filter_map(|container| nonempty(&container["name"]))
        .filter(|name| seen.insert(*name))
        .collect()
}

fn shell_names<'a>(containers: &[&'a str], status: &'a Value) -> Vec<&'a str> {
    let mut seen = HashSet::new();
    let running: Vec<_> = [
        "containerStatuses",
        "initContainerStatuses",
        "ephemeralContainerStatuses",
    ]
    .into_iter()
    .flat_map(|kind| array(&status[kind]))
    .filter(|container| container["state"]["running"].is_object())
    .filter_map(|container| nonempty(&container["name"]))
    .filter(|name| seen.insert(*name))
    .collect();
    containers
        .iter()
        .copied()
        .filter(|name| seen.contains(name))
        .chain(
            running
                .into_iter()
                .filter(|name| !containers.contains(name)),
        )
        .collect()
}

fn pods(stdout: &str) -> Result<Value, String> {
    let list = parse_reply(stdout, "Failed to parse Kubernetes pods")?;
    let now = Utc::now();
    let pods: Vec<_> = array(&list["items"]).iter().filter_map(|pod| {
        let metadata = &pod["metadata"];
        let name = nonempty(&metadata["name"])?;
        let status = &pod["status"];
        let containers = container_names(&pod["spec"]);
        let restarts = array(&status["containerStatuses"]).iter().chain(array(&status["initContainerStatuses"]))
            .filter_map(|container| container["restartCount"].as_f64().or_else(|| container["restartCount"].as_str()?.parse().ok()))
            .filter(|number: &f64| number.is_finite()).sum::<f64>();
        Some(json!({
            "name": name, "namespace": metadata["namespace"].as_str().unwrap_or_default(),
            "status": display_status(metadata, status), "restarts": restarts, "age": age(&metadata["creationTimestamp"], now),
            "containers": containers, "shellContainers": shell_names(&containers, status),
        }))
    }).collect();
    Ok(json!({"success": true, "pods": pods}))
}

pub(super) async fn operate(target: &Target, request: Request) -> Result<Value, String> {
    type Parser = fn(&str) -> Result<Value, String>;
    let (mut args, tail, seconds, parse): (_, &[&str], _, Parser) = match request {
        Request::Contexts => (Vec::new(), &["config", "view", "-o", "json"], 10, contexts),
        Request::Namespaces { context } => (
            scope(context, None, "Invalid context")?,
            &["get", "namespaces", "-o", "json"],
            12,
            namespaces,
        ),
        Request::Pods { context, namespace } => (
            scope(context, namespace, "Invalid context or namespace")?,
            &["get", "pods", "-o", "json"],
            15,
            pods,
        ),
        Request::Delete {
            context,
            namespace,
            pod,
        } => {
            if !safe_argument(&pod) {
                return Err("Invalid pod".into());
            }
            let mut args = scope(context, namespace, "Invalid pod")?;
            args.extend([
                "delete".into(),
                "pod".into(),
                "--wait=false".into(),
                "--".into(),
                pod,
            ]);
            (args, &[], 20, |_| Ok(json!({"success": true})))
        }
    };
    args.extend(tail.iter().map(|word| (*word).to_owned()));
    match target.run_cli("kubectl", &args, seconds, None).await {
        Ok(output) if output.succeeded() => parse(&output.stdout),
        Ok(output) => Ok(classify_failure(output.error("kubectl exited"))),
        Err(error) => Ok(classify_failure(error)),
    }
}
