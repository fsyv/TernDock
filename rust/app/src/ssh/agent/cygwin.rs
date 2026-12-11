use std::io;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

use tokio::fs;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub(super) async fn connect(path: &Path) -> io::Result<TcpStream> {
    let mut text = String::new();
    let path = windows_path(path);
    let info = fs::metadata(&path).await?;
    if !info.is_file() || info.len() > 512 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid Cygwin SSH Agent socket descriptor",
        ));
    }
    let file = fs::File::open(path).await?;
    file.take(512).read_to_string(&mut text).await?;
    let (port, cookie) = descriptor(&text).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid Cygwin SSH Agent socket descriptor",
        )
    })?;
    let (_, mut credentials) = exchange(port, &cookie, &[0; 12]).await?;
    credentials[..4].copy_from_slice(&std::process::id().to_le_bytes());
    let (stream, _) = exchange(port, &cookie, &credentials).await?;
    Ok(stream)
}

fn windows_path(path: &Path) -> PathBuf {
    if let Some((drive, rest)) = path
        .to_str()
        .and_then(|path| path.strip_prefix("/cygdrive/"))
        .and_then(|tail| tail.split_once('/'))
        && drive.len() == 1
        && drive.as_bytes()[0].is_ascii_alphabetic()
    {
        return format!("{drive}:/{rest}").into();
    }
    path.to_owned()
}

fn descriptor(text: &str) -> Option<(u16, [u8; 16])> {
    let (port, words) = text.strip_prefix("!<socket >")?.split_once(" s ")?;
    let port: u16 = port.parse().ok()?;
    if port == 0 {
        return None;
    }
    let mut words = words.split('\0').next()?.trim_end().split('-');
    let mut cookie = [0; 16];
    for word in cookie.as_chunks_mut::<4>().0 {
        let hex = words.next()?;
        if hex.len() != 8 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        word.copy_from_slice(&u32::from_str_radix(hex, 16).ok()?.to_le_bytes());
    }
    words.next().is_none().then_some((port, cookie))
}

async fn exchange(
    port: u16,
    cookie: &[u8; 16],
    credentials: &[u8; 12],
) -> io::Result<(TcpStream, [u8; 12])> {
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
    stream.write_all(cookie).await?;
    let mut returned_cookie = [0; 16];
    stream.read_exact(&mut returned_cookie).await?;
    if &returned_cookie != cookie {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Cygwin SSH Agent socket handshake failed",
        ));
    }
    stream.write_all(credentials).await?;
    let mut returned_credentials = [0; 12];
    stream.read_exact(&mut returned_credentials).await?;
    Ok((stream, returned_credentials))
}
