use std::{future::pending, io::Cursor, time::Duration};

use russh::{Channel, ChannelMsg, client};
use russh_sftp::client::SftpSession;
use tokio::{io::AsyncReadExt, time::timeout};

use crate::ssh::{Transport, exec, message};

const SERVER_PATHS: [&str; 6] = [
    "/usr/lib/openssh/sftp-server",
    "/usr/libexec/openssh/sftp-server",
    "/usr/lib/ssh/sftp-server",
    "/usr/libexec/sftp-server",
    "/usr/local/libexec/sftp-server",
    "/usr/local/lib/sftp-server",
];
const PROMPT: &[u8] = b"SUDOPASSWORD:";
const READY: &[u8] = b"SFTPREADY";

pub(super) async fn open(ssh: &Transport, password: &str) -> Result<SftpSession, String> {
    if password.contains(['\0', '\r', '\n']) {
        return Err("A sudo password cannot contain a line break or NUL".into());
    }
    let mut server = SERVER_PATHS[0];
    for candidate in SERVER_PATHS {
        if exec::run_system_command(
            ssh,
            format!("test -x {candidate}"),
            Duration::from_secs(3),
            16 * 1024,
            None,
            pending(),
        )
        .await
        .is_ok_and(|result| result.is_some_and(|output| output.code == Some(0)))
        {
            server = candidate;
            break;
        }
    }
    let command = format!("sudo -S -p 'SUDOPASSWORD:' sh -c 'printf SFTPREADY; exec {server} -e'");
    let mut channel = exec::open(ssh, command).await?;
    let readiness = timeout(Duration::from_secs(20), await_ready(&mut channel, password)).await
        .map_err(|_| "SFTP sudo handshake timed out. Check the password, sudo privileges, and whether sudo requires a TTY.".to_owned())
        .and_then(|result| result);
    let prefix = match readiness {
        Ok(prefix) => prefix,
        Err(error) => {
            exec::terminate(&channel).await;
            return Err(error);
        }
    };
    let (reader, writer) = tokio::io::split(channel.into_stream());
    let stream = tokio::io::join(Cursor::new(prefix).chain(reader), writer);
    timeout(Duration::from_secs(20), SftpSession::new(stream))
        .await
        .map_err(|_| "SFTP sudo protocol initialization timed out")?
        .map_err(message)
}

async fn await_ready(
    channel: &mut Channel<client::Msg>,
    password: &str,
) -> Result<Vec<u8>, String> {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut answered = false;
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Data { data }) => {
                stdout.extend_from_slice(&data);
                if let Some(marker) = marker_end(&stdout, READY) {
                    return Ok(stdout.split_off(marker));
                }
                keep_marker_overlap(&mut stdout, READY.len());
            }
            Some(ChannelMsg::ExtendedData { data, .. }) => {
                stderr.extend_from_slice(&data);
                if marker_end(&stderr, PROMPT).is_some() {
                    if answered {
                        return Err("SFTP sudo rejected the configured password".into());
                    }
                    channel
                        .data_bytes(format!("{password}\n").into_bytes())
                        .await
                        .map_err(message)?;
                    answered = true;
                    stderr.clear();
                }
                keep_marker_overlap(&mut stderr, PROMPT.len());
            }
            Some(ChannelMsg::ExitStatus { exit_status }) => {
                return Err(format!(
                    "SFTP sudo exited before starting the SFTP server (code {exit_status})"
                ));
            }
            Some(ChannelMsg::Eof | ChannelMsg::Close | ChannelMsg::ExitSignal { .. }) | None => {
                return Err("SFTP sudo stream closed before protocol initialization".into());
            }
            _ => {}
        }
    }
}

fn marker_end(bytes: &[u8], marker: &[u8]) -> Option<usize> {
    bytes
        .windows(marker.len())
        .position(|window| window == marker)
        .map(|start| start + marker.len())
}

fn keep_marker_overlap(bytes: &mut Vec<u8>, marker_length: usize) {
    bytes.drain(..bytes.len().saturating_sub(marker_length - 1));
}
