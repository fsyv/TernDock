use serde_json::{Value, json};

pub(super) fn build_preview(payload: &Value) -> Value {
    let count = |field| {
        payload
            .get(field)
            .and_then(Value::as_array)
            .map_or(0, Vec::len)
    };
    let settings = payload.get("settings").and_then(Value::as_object);
    json!({
        "hostCount": count("hosts"),
        "keyCount": count("keys"),
        "snippetCount": count("snippets"),
        "noteCount": count("notes"),
        "identityCount": count("identities"),
        "portForwardingRuleCount": count("portForwardingRules"),
        "aiSessionCount": count("aiSessions"),
        "settingCount": settings.map_or(0, |entries| {
            entries.values().filter(|value| !value.is_null()).count()
        }),
    })
}
