//! The reverse tunnel carries a single USB/IP import. Do not expose the
//! exporter's device list or let a host select another shared peripheral.
use super::devices::{self, Device};
use deskferry_sunshine::usb::Tunnel;
use rustls::pki_types::ServerName;
use tokio::{
    io::{self, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
};
use tokio_rustls::{TlsConnector, client::TlsStream};

type Result<T> = std::result::Result<T, &'static str>;
const IMPORT: [u8; 8] = [1, 17, 0x80, 3, 0, 0, 0, 0]; // USB/IP v1.1.1 OP_REQ_IMPORT
const SUCCESS: [u8; 8] = [1, 17, 0, 3, 0, 0, 0, 0]; // OP_REP_IMPORT

fn bus_matches(bytes: &[u8], bus: &str) -> bool {
    bytes.get(bus.len()) == Some(&0) && bytes.starts_with(bus.as_bytes())
}

async fn read_request(remote: &mut (impl AsyncRead + Unpin), bus: &str) -> Result<()> {
    // Reading exactly one bounded line preserves an import packet coalesced
    // into the same TLS record as the ready acknowledgement.
    let mut line = Vec::new();
    loop {
        let b = remote.read_u8().await.map_err(|_| "tunnelRejected")?;
        if b == b'\n' {
            break;
        }
        if line.len() >= 4096 {
            return Err("tunnelRejected");
        }
        line.push(b);
    }
    let reply: serde_json::Value = serde_json::from_slice(&line).map_err(|_| "tunnelRejected")?;
    if reply["op"] != "ready" {
        return Err("tunnelRejected");
    }
    let mut request = [0u8; 40];
    remote
        .read_exact(&mut request)
        .await
        .map_err(|_| "importFailed")?;
    if request[..8] != IMPORT || !bus_matches(&request[8..], bus) {
        return Err("wrongDevice");
    }
    Ok(())
}

async fn import(
    local: &mut (impl AsyncRead + AsyncWrite + Unpin),
    remote: &mut (impl AsyncWrite + Unpin),
    device: &Device,
) -> Result<()> {
    let bus = device.bus_id.as_bytes();
    let mut request = [0u8; 40];
    request[..8].copy_from_slice(&IMPORT);
    request[8..8 + bus.len()].copy_from_slice(bus);
    local
        .write_all(&request)
        .await
        .map_err(|_| "exporterError")?;

    // The OP_REP_IMPORT success body is a 312-byte usbip_usb_device record.
    let mut reply = [0u8; 320];
    local
        .read_exact(&mut reply[..8])
        .await
        .map_err(|_| "importFailed")?;
    if reply[..8] != SUCCESS {
        return Err("importFailed");
    }
    let descriptor = &mut reply[8..];
    local
        .read_exact(descriptor)
        .await
        .map_err(|_| "importFailed")?;
    let vid = u16::from_be_bytes([descriptor[300], descriptor[301]]);
    let pid = u16::from_be_bytes([descriptor[302], descriptor[303]]);
    if !bus_matches(&descriptor[256..288], &device.bus_id)
        || [vid, pid] != device.ids
        || !matches!(descriptor[306], 0 | 1 | 6 | 7 | 0x0e | 0xff)
    {
        return Err("wrongDevice");
    }
    remote.write_all(&reply).await.map_err(|_| "importFailed")?;
    remote.flush().await.map_err(|_| "importFailed")
}

pub(super) async fn open(
    tunnel: Tunnel,
    device: &Device,
) -> Result<(TcpStream, TlsStream<TcpStream>)> {
    let host = ServerName::try_from(tunnel.host.clone()).map_err(|_| "hostError")?;
    let tcp = TcpStream::connect((tunnel.host.as_str(), tunnel.port))
        .await
        .map_err(|_| "unreachable")?;
    tcp.set_nodelay(true).map_err(|_| "unreachable")?;
    let mut remote = TlsConnector::from(tunnel.tls.clone())
        .connect(host, tcp)
        .await
        .map_err(|_| "tlsError")?;
    {
        let line = tunnel
            .forward_line(&device.bus_id)
            .map_err(|_| "deviceChanged")?;
        remote.write_all(&line).await.map_err(|_| "unreachable")?;
        remote.flush().await.map_err(|_| "unreachable")?;
    }
    drop(tunnel);
    read_request(&mut remote, &device.bus_id).await?;
    // Re-enumerate just before import in case a device was replaced or
    // unshared while establishing the host tunnel.
    devices::select(devices::list().await?, &device.bus_id, &device.device_id)?;
    let mut local = TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, 3240))
        .await
        .map_err(|_| "exporterError")?;
    local.set_nodelay(true).map_err(|_| "exporterError")?;
    import(&mut local, &mut remote, device).await?;
    Ok((local, remote))
}

pub(super) async fn transfer(
    mut local: impl AsyncRead + AsyncWrite + Unpin,
    mut remote: impl AsyncRead + AsyncWrite + Unpin,
) {
    // End on the first EOF, even if the peer has not closed its write half.
    // Dropping both sockets releases the exporter and triggers host detach.
    let (mut lr, mut lw) = io::split(&mut local);
    let (mut rr, mut rw) = io::split(&mut remote);
    tokio::select! {
        _=io::copy(&mut lr,&mut rw)=>(),
        _=io::copy(&mut rr,&mut lw)=>(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn device() -> Device {
        Device {
            bus_id: "1-2".into(),
            device_id: "id".into(),
            name: "test".into(),
            vid_pid: "1234:5678".into(),
            state: "ready",
            ids: [0x1234, 0x5678],
        }
    }
    fn request() -> Vec<u8> {
        let mut data = b"{\"op\":\"ready\"}\n".to_vec();
        data.extend_from_slice(&IMPORT);
        data.extend_from_slice(b"1-2");
        data.extend([0; 29]);
        data
    }
    fn reply() -> [u8; 320] {
        let mut data = [0; 320];
        data[..8].copy_from_slice(&SUCCESS);
        data[264..267].copy_from_slice(b"1-2");
        data[308..312].copy_from_slice(&[0x12, 0x34, 0x56, 0x78]);
        data
    }

    #[tokio::test]
    async fn ready_is_not_import_and_may_share_a_record_with_usbip() {
        let data = request();
        assert!(
            read_request(&mut &data[..data.len() - 40], "1-2")
                .await
                .is_err()
        );
        assert!(read_request(&mut &data[..], "1-2").await.is_ok());
        assert!(read_request(&mut &data[..], "1-3").await.is_err());
        let mut listing = request();
        let op = listing.len() - 37;
        listing[op] = 5;
        assert!(read_request(&mut &listing[..], "1-2").await.is_err());
        assert!(
            read_request(&mut &b"{\"op\":\"error\"}\n"[..], "1-2")
                .await
                .is_err()
        );
        assert!(read_request(&mut &[b'x'; 4098][..], "1-2").await.is_err());
    }

    #[tokio::test]
    async fn verifies_descriptor_and_stops_when_either_socket_closes() {
        let (mut exporter, mut local) = io::duplex(512);
        let (mut remote, mut host) = io::duplex(512);
        exporter.write_all(&reply()).await.unwrap();
        import(&mut local, &mut remote, &device()).await.unwrap();
        let mut req = [0; 40];
        exporter.read_exact(&mut req).await.unwrap();
        assert!(request().ends_with(&req));
        let mut accepted = [0; 320];
        host.read_exact(&mut accepted).await.unwrap();
        assert_eq!(accepted, reply());
        let task = tokio::spawn(transfer(local, remote));
        host.write_all(b"submit").await.unwrap();
        let mut buf = [0; 6];
        exporter.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"submit");
        exporter.write_all(b"return").await.unwrap();
        host.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"return");
        host.shutdown().await.unwrap();
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(exporter.read(&mut buf).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn invalid_response_is_never_forwarded() {
        for (index, byte) in [(7, 1), (266, b'3'), (308, 0), (311, 0), (314, 8), (314, 3)] {
            let (mut exporter, mut local) = io::duplex(512);
            let mut output = Vec::new();
            let mut changed = reply();
            changed[index] = byte;
            exporter.write_all(&changed).await.unwrap();
            assert!(import(&mut local, &mut output, &device()).await.is_err());
            assert!(output.is_empty());
        }
    }
}
