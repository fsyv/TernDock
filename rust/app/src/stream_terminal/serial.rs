use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow, ipc::Channel};
use tokio::sync::{oneshot, watch};
use tokio_serial::{DataBits, FlowControl, Parity, SerialPortBuilderExt, SerialPortType, StopBits};

use super::{Control, Kind, Start, StreamIo, StreamSessions, Transport, start};
use crate::terminal::TerminalEvent;

pub(super) mod ymodem;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortInfo {
    path: String,
    manufacturer: String,
    serial_number: String,
    vendor_id: String,
    product_id: String,
    pnp_id: String,
    #[serde(rename = "type")]
    kind: &'static str,
}

#[tauri::command]
pub async fn list_serial_ports() -> Vec<PortInfo> {
    tauri::async_runtime::spawn_blocking(|| {
        tokio_serial::available_ports()
            .unwrap_or_default()
            .into_iter()
            .map(|port| {
                let mut info = PortInfo {
                    path: port.port_name,
                    manufacturer: String::new(),
                    serial_number: String::new(),
                    vendor_id: String::new(),
                    product_id: String::new(),
                    pnp_id: String::new(),
                    kind: "hardware",
                };
                if let SerialPortType::UsbPort(usb) = port.port_type {
                    info.manufacturer = usb.manufacturer.unwrap_or_default();
                    info.serial_number = usb.serial_number.unwrap_or_default();
                    info.vendor_id = format!("{:04x}", usb.vid);
                    info.product_id = format!("{:04x}", usb.pid);
                }
                info
            })
            .collect()
    })
    .await
    .unwrap_or_default()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Options {
    session_id: String,
    path: String,
    baud_rate: Option<u32>,
    data_bits: Option<u8>,
    stop_bits: Option<f64>,
    parity: Option<String>,
    flow_control: Option<String>,
    charset: Option<String>,
    username: Option<String>,
    password: Option<String>,
    boot_epoch: Option<u64>,
}

fn named_pipe(path: &str) -> bool {
    let Some(prefix) = path.get(..9) else {
        return false;
    };
    let endpoint = &path[9..];
    (prefix.eq_ignore_ascii_case(r"\\.\pipe\") || prefix.eq_ignore_ascii_case(r"\\?\pipe\"))
        && !endpoint.is_empty()
        && !endpoint.contains(['\r', '\n', '\0'])
}

#[cfg(windows)]
async fn open_named_pipe(path: &str) -> std::io::Result<Box<dyn StreamIo>> {
    use tokio::net::windows::named_pipe::ClientOptions;
    let normalized = format!(r"\\.\pipe\{}", &path[9..]);
    ClientOptions::new()
        .open(normalized)
        .map(|pipe| Box::new(pipe) as Box<dyn StreamIo>)
}

#[cfg(not(windows))]
async fn open_named_pipe(_path: &str) -> std::io::Result<Box<dyn StreamIo>> {
    Err(std::io::Error::other(
        "Windows named pipes are only supported on Windows",
    ))
}

#[tauri::command]
pub async fn start_serial(
    window: WebviewWindow,
    options: Options,
    output: Channel<TerminalEvent>,
) -> Result<String, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    let path = options.path.trim();
    if path.is_empty() || options.session_id.is_empty() {
        return Err("Serial connection requires a port and session ID".into());
    }
    let open = async {
        if named_pipe(path) {
            return open_named_pipe(path)
                .await
                .map_err(|error| format!("Failed to open serial port: {error}"));
        }
        if cfg!(windows)
            && path.starts_with(r"\\")
            && !path
                .get(..7)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(r"\\.\COM"))
        {
            return Err("Serial connections require a local port".into());
        }
        let data_bits = match options.data_bits.unwrap_or(8) {
            5 => DataBits::Five,
            6 => DataBits::Six,
            7 => DataBits::Seven,
            8 | 0 => DataBits::Eight,
            _ => return Err("Invalid serial data bits".into()),
        };
        let stop_bits = match options.stop_bits.unwrap_or(1.0) {
            1.0 | 0.0 => StopBits::One,
            #[cfg(windows)]
            1.5 => StopBits::One,
            2.0 => StopBits::Two,
            _ => return Err("The serial driver does not support the selected stop bits".into()),
        };
        let parity = match options.parity.as_deref().unwrap_or("none") {
            "none" => Parity::None,
            "odd" => Parity::Odd,
            "even" => Parity::Even,
            #[cfg(windows)]
            "mark" | "space" => Parity::Even,
            _ => return Err("The serial driver does not support the selected parity".into()),
        };
        let flow_control = match options.flow_control.as_deref().unwrap_or("none") {
            "none" => FlowControl::None,
            "xon/xoff" => FlowControl::Software,
            "rts/cts" => FlowControl::Hardware,
            _ => return Err("Invalid serial flow control".into()),
        };
        let baud = options
            .baud_rate
            .filter(|baud| *baud > 0)
            .unwrap_or(115_200);
        let port = tokio_serial::new(path, baud)
            .data_bits(data_bits)
            .stop_bits(stop_bits)
            .parity(parity)
            .flow_control(flow_control)
            .open_native_async()
            .map_err(|error| format!("Failed to open serial port: {error}"))?;
        #[cfg(windows)]
        netcatty_windows_webview::serial::set_extended_format(
            &port,
            options.stop_bits,
            options.parity.as_deref(),
        )
        .map_err(|error| format!("Failed to configure serial port: {error}"))?;
        Ok(Box::new(port) as Box<dyn StreamIo>)
    };
    start(
        window,
        Start {
            id: options.session_id,
            epoch: options.boot_epoch,
            charset: options.charset,
            username: options.username,
            password: options.password,
            transport: Transport::Serial,
        },
        output,
        open,
    )
    .await
}

async fn run_transfer(
    window: WebviewWindow,
    session_id: String,
    request: ymodem::Request,
) -> Value {
    if let Err(error) = window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()
    {
        return json!({ "success": false, "error": error });
    }
    let Some(session) = window
        .state::<StreamSessions>()
        .get(window.label(), &session_id)
        .filter(|session| session.kind == Kind::Serial)
    else {
        return json!({ "success": false, "error": "YMODEM requires an active serial session" });
    };
    let (cancel, cancelled) = watch::channel(false);
    {
        let Ok(mut active) = session.transfer_cancel.lock() else {
            return json!({ "success": false, "error": "Serial transfer state is unavailable" });
        };
        if active.is_some() {
            return json!({ "success": false, "error": "A YMODEM transfer is already in progress" });
        }
        *active = Some(cancel);
    }
    let (reply, result) = oneshot::channel();
    if session
        .control
        .send(Control::Transfer {
            request,
            cancelled,
            reply,
        })
        .await
        .is_err()
        && let Ok(mut active) = session.transfer_cancel.lock()
    {
        *active = None;
    }
    result.await.unwrap_or_else(|_| {
        json!({ "success": false, "error": "Serial port closed during YMODEM transfer", "code": "YMODEM_SERIAL_CLOSED" })
    })
}

#[tauri::command]
pub async fn send_serial_ymodem(
    window: WebviewWindow,
    session_id: String,
    file_path: PathBuf,
) -> Value {
    if file_path.as_os_str().is_empty() {
        return json!({ "success": false, "error": "No file selected" });
    }
    run_transfer(window, session_id, ymodem::Request::Send(file_path)).await
}

#[tauri::command]
pub async fn receive_serial_ymodem(
    window: WebviewWindow,
    session_id: String,
    destination_dir: PathBuf,
) -> Value {
    if destination_dir.as_os_str().is_empty() {
        return json!({ "success": false, "error": "No destination directory selected" });
    }
    run_transfer(
        window,
        session_id,
        ymodem::Request::Receive(destination_dir),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_local_named_pipes_are_treated_as_pipe_devices() {
        assert!(named_pipe(r"\\.\pipe\serial-fixture"));
        assert!(named_pipe(r"\\?\PiPe\serial-fixture"));
        assert!(!named_pipe(r"\\remote\pipe\serial-fixture"));
        assert!(!named_pipe(r"\\.\pipe\"));
        assert!(!named_pipe("COM11"));
    }
}
