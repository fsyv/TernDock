//! These are actions for the remote Windows desktop, regardless of which
//! platform owns the toolbar. No local key injection or arbitrary key list.
use super::super::View;
use super::{Session, Value, activity, json};

const UNAVAILABLE: &str = "此快捷键在当前窗口中不可用";

fn keys(chord: &str, desktop: bool) -> Option<&'static [u16]> {
    Some(match chord {
        "release" => &[],
        "copy" => &[0xa2, b'C' as u16],
        "paste" => &[0xa2, b'V' as u16],
        "selectAll" => &[0xa2, b'A' as u16],
        "escape" => &[0x1b],
        "showDesktop" if desktop => &[0x5b, b'D' as u16],
        "explorer" if desktop => &[0x5b, b'E' as u16],
        "switchWindow" if desktop => &[0xa4, 0x09],
        "taskManager" if desktop => &[0xa2, 0xa0, 0x1b],
        _ => return None,
    })
}

fn allowed(view: &View, chord: &str) -> bool {
    let desktop = view.input["nativeSurfaceId"].is_null()
        || view.input["nativeSurfaceId"].as_str()
            .and_then(|id| super::surfaces::lookup(view,id))
            .is_some_and(|row| row["kind"] == "display");
    view.ready && !view.stopped && view.input["config"]["viewOnly"] == false
        && view.adapter_grant.as_ref().is_some_and(|p| p["permissions"]["input"] == true)
        && !view.adapter_pause.as_ref().is_some_and(|e| e["paused"] == true)
        && keys(chord, desktop).is_some()
}

pub(in crate::sunshine) fn request(
    session: &Session, owner: &str, chord: &str,
) -> Result<(),String> {
    if !activity::foreground(session) { return Err("请先激活远程画面".into()); }
    let view = session.view.lock().unwrap();
    if view.owner != owner || !allowed(&view, chord) { return Err(UNAVAILABLE.into()); }
    session.desktop.cancel();
    session.send(json!({"type":"shortcut","chord":chord,"connection":view.connection_id.to_string()}))
}

pub(super) fn current(view: &View, cmd: &Value) -> bool {
    cmd["connection"] == view.connection_id.to_string()
        && cmd["chord"].as_str().is_some_and(|chord| allowed(view,chord))
}

pub(super) fn events(chord: &str) -> Result<Vec<Value>,String> {
    let sequence = keys(chord,true).ok_or(UNAVAILABLE)?;
    let mut commands = vec![json!({"type":"input","event":{"type":"release"}})];
    for (&vk,pressed) in sequence.iter().map(|vk|(vk,true)).chain(sequence.iter().rev().map(|vk|(vk,false))) {
        commands.push(json!({"type":"input","event":{
            "type":"key","virtualKey":vk,"pressed":pressed,"modifiers":if vk == 0x5b {16} else {0}
        }}));
    }
    Ok(commands)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_are_fixed_scoped_and_release_in_reverse_order() {
        for chord in ["showDesktop","switchWindow","taskManager","explorer"] {
            assert!(keys(chord,false).is_none());
            let series = events(chord).unwrap();
            assert_eq!(series[0]["event"]["type"],"release");
            for i in 1..=series.len()/2 {
                let down = &series[i]["event"];
                let up = &series[series.len()-i]["event"];
                assert_eq!(down["virtualKey"],up["virtualKey"]);
                assert_eq!(down["pressed"],true);
                assert_eq!(up["pressed"],false);
            }
        }
        assert!(events("ctrlAltDelete").is_err());
        assert_eq!(events("release").unwrap().len(),1);
    }
}
