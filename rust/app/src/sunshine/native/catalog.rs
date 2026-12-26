//! A control-only sponsor for application views. It never owns a player,
//! a desktop input lease or a clipboard observer. Granted children retain
//! the hub after the application picker is dismissed.
use super::{AppLock, Manager, Session, Value, hub, json, surfaces};
use std::{sync::Arc, time::{Duration, Instant}};
use tokio::sync::mpsc;

pub(super) async fn run(
    s: &Arc<Session>, input: &Value, mut commands: mpsc::Receiver<Value>,
) -> Result<(), String> {
    let mut link = tokio::select! {
        _ = s.adapter_stop.cancelled() => return Ok(()),
        result = hub::Endpoint::connect(s, input) => result?,
    };
    let cancel = link.cancel();
    let mut tick = tokio::time::interval(Duration::from_millis(200));
    let mut deadline = Some(Instant::now() + Duration::from_secs(110));
    let mut granted = false;
    let mut applications = false;
    let mut paused = false;
    loop {
        tokio::select! {
            _ = s.adapter_stop.cancelled() => return Ok(()),
            _ = cancel.cancelled() => return Err(link.reason()),
            _ = tick.tick() => {
                s.app.state::<AppLock>().require_unlocked()?;
                if deadline.is_some_and(|d| Instant::now() >= d) {
                    return Err("未收到应用列表，请重新连接".into());
                }
            }
            cmd = commands.recv() => {
                let Some(cmd) = cmd else { return Ok(()) };
                match cmd["type"].as_str() {
                    Some("approve" | "deny") if !granted => {
                        s.view.lock().unwrap().adapter_approval.decide(&cmd)?;
                        link.send(&cmd).await?;
                        if cmd["type"] == "deny" { return Ok(()) }
                    }
                    Some("discover") if granted && !paused => link.send(&json!({"type":"discover"})).await?,
                    Some("stop") => return Ok(()),
                    _ => {}
                }
            }
            packet = link.recv() => {
                let packet = packet.ok_or_else(|| link.reason())?;
                if packet.0 != 0 { return Err("应用目录收到意外的媒体数据".into()) }
                let event = packet.value()?;
                match event["type"].as_str() {
                    Some("approval") if !granted => {
                        s.view.lock().unwrap().adapter_approval.request(&event)?;
                        deadline = Some(Instant::now() + Duration::from_secs(95));
                    }
                    Some("grant") if !granted => {
                        let mut view = s.view.lock().unwrap();
                        view.adapter_approval.verify(&event["permissions"])?;
                        applications = event["permissions"]["extra"]["applications"] == true;
                        view.adapter_grant = Some(event.clone());
                        granted = true;
                        deadline = Some(Instant::now() + Duration::from_secs(15));
                    }
                    Some("surfaces") if granted && !paused => {
                        let mut list = surfaces::catalog(event)?;
                        if !applications {
                            list["surfaces"].as_array_mut().unwrap().retain(|item| item["kind"] == "display");
                        }
                        s.view.lock().unwrap().adapter_surfaces = Some(list.clone());
                        deadline = None;
                        s.emit(list);
                        continue;
                    }
                    Some("pause") if granted => {
                        paused = event["paused"] == true;
                        {
                            let mut view = s.view.lock().unwrap();
                            view.adapter_pause = Some(event.clone());
                            view.adapter_surfaces = None;
                        }
                        if !paused { link.send(&json!({"type":"discover"})).await?; }
                    }
                    Some("transfer" | "displayLayout" | "microphone" | "status" | "surfaces") if granted => continue,
                    _ => return Err("应用目录不可用，请检查两端的扩展版本".into()),
                }
                s.emit(event);
            }
        }
    }
}
