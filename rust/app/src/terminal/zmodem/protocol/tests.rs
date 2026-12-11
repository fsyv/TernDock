use std::path::{Path, PathBuf};
use std::process::Stdio;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{ChildStdin, Command};

use super::*;
use crate::terminal::zmodem::{detect::Detector, files::Source};

struct TestUi(PathBuf);

impl DownloadUi for TestUi {
    async fn directory(&self) -> Result<PathBuf, String> {
        Ok(self.0.clone())
    }
    fn progress(&self, _update: &Progress<'_>) {}
}

impl Wire for ChildStdin {
    async fn send(&mut self, bytes: Vec<u8>) -> Result<(), String> {
        self.write_all(&bytes).await.map_err(message)
    }
}

fn peer(binary: PathBuf, directory: &Path) -> Command {
    let mut command = Command::new(binary);
    command
        .current_dir(directory)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    command
}

async fn communicate(
    mut child: tokio::process::Child,
    direction: Direction,
    transfer: &mut Transfer,
    ui: &TestUi,
) {
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut detector = Detector::default();
    let mut buffer = [0; 1021];
    let mut first = true;
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let length = stdout.read(&mut buffer).await.unwrap();
            assert!(
                length > 0,
                "lrzsz exited before the transfer reported completion"
            );
            let mut incoming = &buffer[..length];
            let detected;
            if first {
                let Some((actual, bytes)) = detector.scan(incoming, &mut Vec::new()) else {
                    continue;
                };
                assert_eq!(actual, direction);
                detected = bytes;
                incoming = &detected;
                first = false;
            }
            if transfer.pump(&mut incoming, &mut stdin, ui).await.unwrap() {
                break;
            }
        }
        let _ = stdout.read_to_end(&mut Vec::new()).await;
        assert!(child.wait().await.unwrap().success());
    })
    .await
    .expect("lrzsz transfer timed out");
}

#[tokio::test]
async fn real_lrzsz_transfers_binary_batches_and_keeps_existing_downloads() {
    let Some(tools) = std::env::var_os("NETCATTY_TEST_LRZSZ").map(PathBuf::from) else {
        return;
    };
    let source = tempfile::tempdir().unwrap();
    let download = tempfile::tempdir().unwrap();
    let upload = tempfile::tempdir().unwrap();
    let binary = (0..300_000)
        .map(|index| (index * 74 + index / 13) as u8)
        .collect::<Vec<_>>();
    std::fs::write(source.path().join("batch.bin"), &binary).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            source.path().join("batch.bin"),
            std::fs::Permissions::from_mode(0o750),
        )
        .unwrap();
    }
    std::fs::write(source.path().join("empty.bin"), []).unwrap();
    std::fs::write(download.path().join("batch.bin"), b"existing").unwrap();
    let ui = TestUi(download.path().into());
    let mut receiver = Transfer::receive(true).unwrap();
    communicate(
        peer(tools.join("sz"), source.path())
            .args(["-q", "batch.bin", "empty.bin"])
            .spawn()
            .unwrap(),
        Direction::Download,
        &mut receiver,
        &ui,
    )
    .await;
    assert_eq!(
        std::fs::read(download.path().join("batch.bin")).unwrap(),
        b"existing"
    );
    assert_eq!(
        std::fs::read(download.path().join("batch (1).bin")).unwrap(),
        binary
    );
    assert_eq!(
        std::fs::read(download.path().join("empty.bin")).unwrap(),
        b""
    );

    let files = vec![
        Offer {
            name: "disk.bin".into(),
            source: Source::Path(source.path().join("batch.bin")),
            replacement: None,
        },
        Offer {
            name: "内存.bin".into(),
            source: Source::Bytes(binary.clone()),
            replacement: None,
        },
        Offer {
            name: "empty.bin".into(),
            source: Source::Path(source.path().join("empty.bin")),
            replacement: None,
        },
    ];
    let mut sender = Transfer::send(files, &ui).await.unwrap();
    communicate(
        peer(tools.join("rz"), upload.path())
            .args(["-q", "-y"])
            .spawn()
            .unwrap(),
        Direction::Upload,
        &mut sender,
        &ui,
    )
    .await;
    assert_eq!(
        std::fs::read(upload.path().join("disk.bin")).unwrap(),
        binary
    );
    assert_eq!(
        std::fs::read(upload.path().join("内存.bin")).unwrap(),
        binary
    );
    assert_eq!(std::fs::read(upload.path().join("empty.bin")).unwrap(), b"");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_ne!(
            std::fs::metadata(upload.path().join("disk.bin"))
                .unwrap()
                .permissions()
                .mode()
                & 0o100,
            0
        );
    }
}
