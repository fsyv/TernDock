//! Exercise the same operations as the file browser against macOS OpenSSH.
//! Pipes only. No system account, SSH daemon, network or WebView is needed.
use super::*;
use std::{fs, os::unix::fs::symlink, path::Path, process::Stdio};

#[tokio::test]
async fn openssh_edit_and_browse_unicode_files() -> Result<(), Box<dyn std::error::Error>> {
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
    fs::create_dir_all(&target)?;
    let profile = tempfile::Builder::new()
        .prefix("ssh-test-")
        .tempdir_in(target)?;
    let dirs = crate::temp_dirs::TempDirs::load(
        profile.path().join("files"),
        profile.path().join("preferences.json"),
    );
    let root = dirs.workspace("sftp")?;
    let mut child = tokio::process::Command::new("/usr/libexec/sftp-server")
        .current_dir(root.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let pipe = tokio::io::join(child.stdout.take().unwrap(), child.stdin.take().unwrap());
    let result = timeout(Duration::from_secs(15), async {
        let sftp = SftpSession::new(pipe).await.map_err(message)?;
        let result = exercise(&sftp, root.path()).await;
        sftp.close().await.map_err(message)?;
        result
    })
    .await;
    let status = timeout(Duration::from_secs(3), child.wait()).await??;
    result??;
    assert!(status.success(), "OpenSSH exited with {status}");
    Ok(())
}

async fn exercise(sftp: &SftpSession, root: &Path) -> Result<(), String> {
    let auto = AtomicBool::new(false);
    let run = |op| operate_subsystem(sftp, &auto, op, FilenameEncoding::Auto);
    let directory = "中文 空格";
    let file = "中文 空格/脚本 #1.sh";
    let edited = "中文 空格/改名.sh";
    run(Operation::Mkdir {
        path: directory.into(),
    })
    .await?;
    run(Operation::CreateEmpty { path: file.into() }).await?;
    run(Operation::Chmod {
        path: file.into(),
        mode: "750".into(),
    })
    .await?;
    for content in ["echo '你好 👋'\r\n".repeat(8192), "echo 短\r\n".into()] {
        run(Operation::WriteText {
            path: file.into(),
            content: content.clone(),
        })
        .await?;
        assert!(
            run(Operation::CreateEmpty { path: file.into() })
                .await
                .is_err()
        );
        let saved = run(Operation::Read {
            path: file.into(),
            binary: false,
        })
        .await?;
        assert_eq!(saved, content.replace("\r\n", "\n"));
        assert_eq!(fs::read_to_string(root.join(file)).map_err(message)?, saved);
        let stat = run(Operation::Stat {
            path: file.into(),
            follow: false,
        })
        .await?;
        assert_eq!(stat["permissions"], "750");
    }
    run(Operation::Rename {
        old_path: file.into(),
        new_path: edited.into(),
    })
    .await?;
    symlink("改名.sh", root.join(directory).join("快捷方式")).map_err(message)?;
    symlink("已删除", root.join(directory).join("无效链接")).map_err(message)?;
    let list = run(Operation::List {
        path: directory.into(),
    })
    .await?;
    let entry = |name: &str| {
        list.as_array()
            .unwrap()
            .iter()
            .find(|e| e["name"] == name)
            .unwrap()
    };
    assert_eq!(entry("改名.sh")["type"], "file");
    assert_eq!(entry("快捷方式")["linkTarget"], "file");
    assert_eq!(entry("无效链接")["linkTarget"], Value::Null);
    let delete = |kind: &str| {
        run(Operation::Delete {
            path: "中文 空格/快捷方式".into(),
            expected_type: Some(kind.into()),
        })
    };
    assert!(delete("file").await.is_err());
    delete("symlink").await?;
    assert!(root.join(edited).is_file());
    let content: Vec<u8> = (0..=255).cycle().take(65537).collect();
    let path = "中文 空格/二进制.bin";
    run(Operation::WriteBinary {
        path: path.into(),
        content: content.clone(),
    })
    .await?;
    assert_eq!(
        run(Operation::Read {
            path: path.into(),
            binary: true
        })
        .await?,
        json!(content)
    );
    Ok(())
}
