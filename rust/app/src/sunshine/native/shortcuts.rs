//! These are actions for the remote desktop, regardless of which
//! platform owns the toolbar. No local key injection or arbitrary key list.
use super::super::View;
use super::{Session, Value, activity, json};

const UNAVAILABLE: &str = "此快捷键在当前窗口中不可用";

pub(in crate::sunshine) fn keys(chord: &str, desktop: bool, mac_host: bool) -> Option<&'static [u16]> {
    if mac_host {
        return Some(match chord {
            "release" => &[],
            "copy" => &[0x5b, b'C' as u16],
            "paste" => &[0x5b, b'V' as u16],
            "selectAll" => &[0x5b, b'A' as u16],
            "escape" => &[0x1b],
            "switchWindow" if desktop => &[0x5b, 0x09],
            _ => return None,
        });
    }
    Some(match chord {
        "release" => &[],
        "copy" => &[0xa2, b'C' as u16],
        "paste" => &[0xa2, b'V' as u16],
        "selectAll" => &[0xa2, b'A' as u16],
        "escape" => &[0x1b],
        "startMenu" if desktop => &[0x5b],
        "showDesktop" if desktop => &[0x5b, b'D' as u16],
        "explorer" if desktop => &[0x5b, b'E' as u16],
        "switchWindow" if desktop => &[0xa4, 0x09],
        "taskManager" if desktop => &[0xa2, 0xa0, 0x1b],
        _ => return None,
    })
}

fn allowed(view: &View, chord: &str) -> bool {
    let mac_host = view.input["nativePluginId"] == "terndock.remote"
        && view.adapter_grant.as_ref().is_some_and(|p| p["hostPlatform"] == "macos");
    let desktop = view.input["nativeSurfaceId"].is_null()
        || view.input["nativeSurfaceId"].as_str()
            .and_then(|id| super::surfaces::lookup(view,id))
            .is_some_and(|row| row["kind"] == "display");
    view.ready && !view.stopped && view.input["config"]["viewOnly"] == false
        && view.adapter_grant.as_ref().is_some_and(|p| p["permissions"]["input"] == true)
        && !view.adapter_pause.as_ref().is_some_and(|e| e["paused"] == true)
        && keys(chord, desktop, mac_host).is_some()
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

pub(super) fn events(chord: &str, mac_host: bool) -> Result<Vec<Value>,String> {
    let sequence = keys(chord,true,mac_host).ok_or(UNAVAILABLE)?;
    let mut commands = vec![json!({"type":"input","event":{"type":"release"}})];
    for (&vk,pressed) in sequence.iter().map(|vk|(vk,true)).chain(sequence.iter().rev().map(|vk|(vk,false))) {
        let mut modifiers = if vk == 0x5b { 16 } else { 0 };
        if mac_host && sequence.first() == Some(&0x5b) && (vk != 0x5b || pressed) {
            modifiers |= 8;
        }
        commands.push(json!({"type":"input","event":{
            "type":"key","virtualKey":vk,"pressed":pressed,"modifiers":modifiers
        }}));
    }
    Ok(commands)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_are_fixed_scoped_and_release_in_reverse_order() {
        for chord in ["startMenu","showDesktop","switchWindow","taskManager","explorer"] {
            assert!(keys(chord,false,false).is_none());
            let series = events(chord,false).unwrap();
            assert_eq!(series[0]["event"]["type"],"release");
            for i in 1..=series.len()/2 {
                let down = &series[i]["event"];
                let up = &series[series.len()-i]["event"];
                assert_eq!(down["virtualKey"],up["virtualKey"]);
                assert_eq!(down["pressed"],true);
                assert_eq!(up["pressed"],false);
            }
        }
        assert!(events("ctrlAltDelete",false).is_err());
        assert_eq!(events("release",false).unwrap().len(),1);
    }

    #[test]
    fn macos_toolbar_actions_use_command_and_scope_app_switching_to_desktops() {
        for (chord, letter) in [("copy", b'C'), ("paste", b'V'), ("selectAll", b'A'), ("switchWindow", 9)] {
            let series = events(chord, true).unwrap();
            assert_eq!(series.len(), 5);
            assert_eq!(series[1]["event"]["virtualKey"], 0x5b);
            assert_eq!(series[1]["event"]["modifiers"], 24);
            assert_eq!(series[2]["event"]["virtualKey"], letter);
            assert_eq!(series[2]["event"]["modifiers"], 8);
            assert_eq!(series[4]["event"]["modifiers"], 16);
        }
        assert!(keys("switchWindow", false, true).is_none());
        assert!(events("taskManager", true).is_err());
    }
}
