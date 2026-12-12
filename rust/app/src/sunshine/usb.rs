//! Session-owned Sunshine USB forwarding. Only the active stream's paired
//! endpoint may be contacted. The renderer never receives tunnel credentials.
mod devices;
mod relay;

use super::{Session, field, hosts};
use deskferry_sunshine::usb::{Availability, valid_bus_id};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tauri::AppHandle;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Link {
    bus_id: String,
    name: String,
    state: &'static str,
    reason: Option<&'static str>,
    #[serde(skip)]
    generation: Uuid,
    #[serde(skip)]
    cancel: CancellationToken,
}

type Links = Arc<Mutex<BTreeMap<String, Link>>>;

#[derive(Default)]
pub(super) struct Mappings(Links);

impl Drop for Mappings {
    fn drop(&mut self) {
        self.stop_all();
    }
}

impl Mappings {
    pub(super) fn stop_all(&self) {
        let mut links = self.0.lock().unwrap();
        for link in links.values() {
            link.cancel.cancel();
        }
        links.clear();
    }

    fn stop(&self, bus: &str) {
        if let Some(link) = self.0.lock().unwrap().remove(bus) {
            link.cancel.cancel();
        }
    }

    fn snapshot(&self) -> Value {
        json!({"links": self.0.lock().unwrap().values().collect::<Vec<_>>()})
    }

    fn reserve(&self, device: &devices::Device) -> Result<(Uuid, CancellationToken), String> {
        let mut links = self.0.lock().unwrap();
        if links
            .get(&device.bus_id)
            .is_some_and(|l| l.state != "failed")
        {
            return Err("该 USB 设备已在连接或映射中".into());
        }
        let generation = Uuid::new_v4();
        let cancel = CancellationToken::new();
        links.insert(
            device.bus_id.clone(),
            Link {
                bus_id: device.bus_id.clone(),
                name: device.name.clone(),
                generation,
                cancel: cancel.clone(),
                state: "connecting",
                reason: None,
            },
        );
        Ok((generation, cancel))
    }

    fn start(&self, device: devices::Device, app: AppHandle, input: Value) -> Result<(), String> {
        let (generation, cancel) = self.reserve(&device)?;
        let links = self.0.clone();
        tokio::spawn(async move {
            let run = async {
                let tunnel = match capability(app, input).await? {
                    Availability::Disabled => return Err("disabled"),
                    Availability::Unavailable => return Err("unavailable"),
                    Availability::Ready(tunnel) => tunnel,
                };
                let (local, remote) =
                    timeout(Duration::from_secs(15), relay::open(tunnel, &device))
                        .await
                        .map_err(|_| "timeout")??;
                if update(&links, &device.bus_id, generation, None) {
                    relay::transfer(local, remote).await;
                }
                Err::<(), _>("closed")
            };
            tokio::select! {
                biased;
                _=cancel.cancelled()=>{},
                Err(reason)=run=>{update(&links,&device.bus_id,generation,Some(reason));}
            }
        });
        Ok(())
    }
}

// A disconnect immediately followed by reconnect must never let the previous
// task overwrite the new device's state, including when a port was reused.
fn update(links: &Links, bus: &str, generation: Uuid, reason: Option<&'static str>) -> bool {
    let mut links = links.lock().unwrap();
    let Some(link) = links.get_mut(bus).filter(|l| l.generation == generation) else {
        return false;
    };
    link.state = if reason.is_some() { "failed" } else { "mapped" };
    link.reason = reason;
    true
}

async fn capability(app: AppHandle, input: Value) -> Result<Availability, &'static str> {
    tokio::task::spawn_blocking(move || {
        let client = hosts::paired(&app, &input).map_err(|_| "hostError")?;
        client.usb_forwarding().map_err(|_| "capabilityError")
    })
    .await
    .map_err(|_| "hostError")?
}

pub(super) async fn request(
    session: &Arc<Session>,
    action: &str,
    input: &Value,
) -> Result<Value, String> {
    let mappings = &session.usb;
    if action == "usbStatus" {
        if input["linksOnly"] == true {
            return Ok(mappings.snapshot());
        }
        let target = session.view.lock().unwrap().input.clone();
        let (caps, devices) =
            tokio::join!(capability(session.app.clone(), target), devices::list());
        let host = match caps {
            Ok(Availability::Disabled) => "disabled",
            Ok(Availability::Unavailable) => "unavailable",
            Ok(Availability::Ready(_)) => "ready",
            Err(reason) => reason,
        };
        let mut result = mappings.snapshot();
        result["host"] = json!(host);
        result["local"] = json!(devices.as_ref().err().copied().unwrap_or("ready"));
        result["devices"] = json!(devices.unwrap_or_default());
        return Ok(result);
    }
    let bus = field(input, "busId")?;
    if !valid_bus_id(bus) {
        return Err("无效的 USB 总线编号".into());
    }
    match action {
        "usbDisconnect" => mappings.stop(bus),
        "usbConnect" => {
            let id = field(input, "deviceId")?;
            let (owner, generation) = {
                let view = session.view.lock().unwrap();
                (view.owner.clone(), view.generation)
            };
            let device = devices::select(devices::list().await?, bus, id)?;
            let view = session.view.lock().unwrap();
            if view.stopped || !view.ready || view.owner != owner || view.generation != generation {
                return Err("串流窗口已变更，请重新选择 USB 设备".into());
            }
            mappings.start(device, session.app.clone(), view.input.clone())?;
        }
        _ => return Err("无效的 USB 请求".into()),
    }
    Ok(mappings.snapshot())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_cancels_pending_and_active_tunnels_without_cross_generation_updates() {
        let mappings = Mappings::default();
        let mut device = devices::Device {
            bus_id: "1-2".into(),
            device_id: "id".into(),
            name: "Camera".into(),
            vid_pid: "1234:5678".into(),
            ids: [0x1234, 0x5678],
            state: "ready",
        };
        let (old, first) = mappings.reserve(&device).unwrap();
        assert!(mappings.reserve(&device).is_err());
        mappings.stop("1-2");
        assert!(first.is_cancelled());
        let (current, second) = mappings.reserve(&device).unwrap();
        assert!(!update(&mappings.0, "1-2", old, Some("closed")));
        assert!(update(&mappings.0, "1-2", current, None));
        assert_eq!(mappings.snapshot()["links"][0]["state"], "mapped");
        device.bus_id = "2-3".into();
        let (_, third) = mappings.reserve(&device).unwrap();
        mappings.stop_all();
        assert!(second.is_cancelled() && third.is_cancelled());
        assert_eq!(mappings.snapshot(), json!({"links":[]}));
    }
}
