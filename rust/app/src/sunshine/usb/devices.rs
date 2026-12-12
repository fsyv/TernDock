//! Read the installed Windows exporter's state. TernDock never installs,
//! binds, unbinds, or force-claims hardware.
use deskferry_sunshine::usb::valid_bus_id;
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, process::Command, time::timeout};
use winreg::{RegKey, enums::HKEY_LOCAL_MACHINE};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Device {
    pub bus_id: String,
    pub device_id: String,
    pub name: String,
    pub vid_pid: String,
    pub state: &'static str,
    #[serde(skip)]
    pub ids: [u16; 2],
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Inventory {
    devices: Vec<Record>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Record {
    bus_id: Option<String>,
    instance_id: String,
    description: Option<String>,
    persisted_guid: Option<String>,
    is_forced: bool,
    #[serde(rename = "ClientIPAddress")]
    client: Option<String>,
}

type Result<T> = std::result::Result<T, &'static str>;

fn executable() -> Option<PathBuf> {
    // Use the machine's Program Files directory. Do not consult PATH, the
    // current directory or any renderer-provided program name.
    let root: String = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"SOFTWARE\Microsoft\Windows\CurrentVersion")
        .ok()?
        .get_value("ProgramFilesDir")
        .ok()?;
    let path = PathBuf::from(root).join(r"usbipd-win\usbipd.exe");
    (path.is_absolute() && path.is_file()).then_some(path)
}

async fn state(exe: PathBuf) -> Result<Vec<u8>> {
    const LIMIT: u64 = 1024 * 1024;
    let mut child = Command::new(exe)
        .arg("state")
        .creation_flags(0x08000000) // CREATE_NO_WINDOW
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| "exporterError")?;
    let mut output = Vec::new();
    child
        .stdout
        .take()
        .ok_or("exporterError")?
        .take(LIMIT + 1)
        .read_to_end(&mut output)
        .await
        .map_err(|_| "exporterError")?;
    if output.len() > LIMIT as usize || !child.wait().await.is_ok_and(|status| status.success()) {
        return Err("exporterError");
    }
    Ok(output)
}

fn identifiers(instance: &str) -> Option<[u16; 2]> {
    let mut parts = instance.split('\\');
    if parts.next()? != "USB" {
        return None;
    }
    let vid_pid = parts.next()?;
    let serial = parts.next()?;
    if serial.is_empty() || parts.next().is_some() || instance.contains(['/', '\0']) {
        return None;
    }
    let (vid, pid) = vid_pid.strip_prefix("VID_")?.split_once("&PID_")?;
    if vid.len() != 4 || pid.len() != 4 {
        return None;
    }
    Some([
        u16::from_str_radix(vid, 16).ok()?,
        u16::from_str_radix(pid, 16).ok()?,
    ])
}

// Device descriptions can be localized, misleading, or empty. Only allow
// known peripheral drivers paired with their matching Windows compatible ID.
// HID input, disks, hubs, network adapters and unclassified composites stay local.
fn peripheral(service: &str, compatible: &[String]) -> bool {
    let class = match service.to_ascii_lowercase().as_str() {
        "usbaudio" | "usbaudio2" => "01",
        "usbscan" | "ptpusb" => "06",
        "usbprint" => "07",
        "usbvideo" => "0E",
        "winusb" | "xusb21" | "xusb22" | "xboxgip" => "FF",
        _ => return false,
    };
    let expected = format!(r"USB\CLASS_{class}");
    compatible
        .iter()
        .any(|id| id.eq_ignore_ascii_case(&expected))
}

fn allowed(instance: &str) -> bool {
    let Ok(key) = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(format!(r"SYSTEM\CurrentControlSet\Enum\{instance}"))
    else {
        return false;
    };
    let Ok(service) = key.get_value::<String, _>("Service") else {
        return false;
    };
    let Ok(ids) = key.get_value::<Vec<String>, _>("CompatibleIDs") else {
        return false;
    };
    peripheral(&service, &ids)
}

fn parse(bytes: &[u8], eligible: impl Fn(&str) -> bool) -> Result<Vec<Device>> {
    let data: Inventory =
        serde_json::from_slice(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes))
            .map_err(|_| "exporterError")?;
    let mut devices = Vec::new();
    for record in data.devices {
        let Some(bus_id) = record.bus_id.filter(|b| valid_bus_id(b)) else {
            continue;
        };
        let instance = record.instance_id.to_ascii_uppercase();
        let Some([vid, pid]) = identifiers(&instance) else {
            continue;
        };
        let guid = record.persisted_guid.unwrap_or_default();
        let state = if record.client.is_some_and(|s| !s.is_empty()) {
            "busy"
        } else if record.is_forced || !eligible(&instance) {
            "protected"
        } else if guid.is_empty() {
            "unshared"
        } else {
            "ready"
        };
        let fingerprint = format!("{instance}\0{guid}");
        let device_id = digest(&SHA256, fingerprint.as_bytes())
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let vid_pid = format!("{vid:04X}:{pid:04X}");
        let name: String = record
            .description
            .unwrap_or_default()
            .chars()
            .filter(|c| !c.is_control())
            .take(120)
            .collect();
        devices.push(Device {
            bus_id,
            device_id,
            vid_pid,
            ids: [vid, pid],
            state,
            name: if name.trim().is_empty() {
                "USB".into()
            } else {
                name
            },
        });
    }
    devices.sort_by(|a, b| a.bus_id.cmp(&b.bus_id));
    if devices
        .windows(2)
        .any(|pair| pair[0].bus_id == pair[1].bus_id)
    {
        return Err("exporterError");
    }
    Ok(devices)
}

pub(super) async fn list() -> Result<Vec<Device>> {
    let exe = executable().ok_or("missingExporter")?;
    let bytes = timeout(Duration::from_secs(8), state(exe))
        .await
        .map_err(|_| "exporterError")??;
    parse(&bytes, allowed)
}

pub(super) fn select(devices: Vec<Device>, bus: &str, id: &str) -> Result<Device> {
    let device = devices
        .into_iter()
        .find(|d| d.bus_id == bus && d.device_id == id)
        .ok_or("deviceChanged")?;
    if device.state != "ready" {
        return Err(device.state);
    }
    Ok(device)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_matching_peripheral_drivers_can_be_exported() {
        for driver in [
            "kbdhid", "mouhid", "HidUsb", "UsbStor", "usbccgp", "USBHUB3", "Unknown",
        ] {
            assert!(!peripheral(driver, &[r"USB\Class_FF".into()]));
        }
        assert!(!peripheral("WinUSB", &[r"USB\Class_03".into()]));
        assert!(peripheral("WinUSB", &[r"USB\Class_ff".into()]));
        assert!(peripheral("USBPrint", &[r"USB\Class_07".into()]));
    }

    #[test]
    fn inventory_redacts_serial_and_rejects_replacements_and_force_bindings() {
        let row = json!({"InstanceId":r"USB\VID_2341&PID_007A\PRIVATE_SERIAL","Description":"Controller",
            "BusId":"2-4","PersistedGuid":"guid-a","IsForced":false});
        let inventory = |device, eligible| {
            parse(json!({"Devices":[device]}).to_string().as_bytes(), |_| {
                eligible
            })
            .unwrap()
        };
        let list = inventory(row.clone(), true);
        let id = list[0].device_id.clone();
        assert!(
            !serde_json::to_string(&list)
                .unwrap()
                .contains("PRIVATE_SERIAL")
        );
        assert_eq!(select(list, "2-4", &id).unwrap().ids, [0x2341, 0x007a]);
        assert_eq!(
            select(inventory(row.clone(), false), "2-4", &id).unwrap_err(),
            "protected"
        );
        for (key, value) in [
            ("PersistedGuid", json!("guid-b")),
            ("BusId", json!("1-1")),
            ("ClientIPAddress", json!("127.0.0.1")),
            ("IsForced", json!(true)),
            ("PersistedGuid", json!(null)),
            ("InstanceId", json!(r"USB\VID_2341&PID_007A\replacement")),
        ] {
            let mut next = row.clone();
            next[key] = value;
            assert!(select(inventory(next, true), "2-4", &id).is_err());
        }
    }
}
