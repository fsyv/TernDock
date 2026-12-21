//! Run explicitly on a Windows desktop with FFmpeg on PATH. Only a synthetic
//! pattern and silent Opus packets enter this child. Never capture the desktop.
//! Set TERNDOCK_STREAM_EXE to exercise the staged player with its bundled DLLs.
#![cfg(windows)]

use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc::{Receiver, channel},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetWindowThreadProcessId, HWND_BOTTOM, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetWindowPos,
};

struct TestPlayer(Child, Receiver<Value>);
impl TestPlayer {
    fn start(benchmark_dir: Option<&Path>) -> Self {
        // Match check-sunshine-recovery.mjs. Cargo can relink the binary when
        // building an integration test, after packaging has already finished.
        let executable = std::env::var_os("TERNDOCK_STREAM_EXE")
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_terndock-stream").into());
        let mut command = Command::new(executable);
        command.env_remove("TERNDOCK_NATIVE_DESKTOP_BENCHMARK_DIR");
        if let Some(dir) = benchmark_dir {
            command.env("TERNDOCK_NATIVE_DESKTOP_BENCHMARK_DIR", dir);
        }
        let mut child = command
            .arg("--native-desktop")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (send, receive) = channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if send.send(serde_json::from_str(&line).unwrap()).is_err() {
                    break;
                }
            }
        });
        Self(child, receive)
    }

    fn send(&mut self, tag: u8, bytes: &[u8]) {
        let input = self.0.stdin.as_mut().unwrap();
        input
            .write_all(&((bytes.len() + 1) as u32).to_be_bytes())
            .unwrap();
        input.write_all(&[tag]).unwrap();
        input.write_all(bytes).unwrap();
        input.flush().unwrap();
    }

    fn command(&mut self, value: Value) {
        self.send(0, &serde_json::to_vec(&value).unwrap());
    }

    fn expect(&self, kind: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let event = self
                .1
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap();
            if event["type"] == kind {
                return event;
            }
            assert_eq!(
                event["type"], "stats",
                "unexpected event waiting for {kind}"
            );
        }
    }

    fn finish(mut self) {
        self.command(json!({"type":"stop"}));
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Some(status) = self.0.try_wait().unwrap() {
                assert!(status.success());
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("renderer did not exit");
    }
}

impl Drop for TestPlayer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn pattern(codec: &str, encoder: &str) -> Vec<u8> {
    let frame = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=30",
            "-frames:v",
            "1",
            "-c:v",
            encoder,
            "-tune",
            "zerolatency",
            "-threads",
            "1",
            "-f",
            codec,
            "pipe:1",
        ])
        .output()
        .unwrap();
    assert!(
        frame.status.success(),
        "{}",
        String::from_utf8_lossy(&frame.stderr)
    );
    let mut data = vec![1, 0, 0, 0, 1, 0, 0, 0, 0];
    data.extend(frame.stdout);
    data
}

#[test]
#[ignore = "requires a Windows desktop, FFmpeg, a D3D11 adapter and audio output"]
fn real_hidden_then_visible_decoder_and_permission_gates() {
    for (codec, encoder) in [("h264", "libx264"), ("hevc", "libx265")] {
        let mut frame = pattern(codec, encoder);
        // Exercise both the ordinary path and the explicit, per-process
        // collector. Never inherit the developer's benchmark directory.
        let dir = (codec == "hevc").then(|| {
            let path = std::env::temp_dir().join(format!("td-cadence-{}", std::process::id()));
            fs::create_dir(&path).unwrap();
            path
        });
        let mut player = TestPlayer::start(dir.as_deref());
        let pid = player.0.id();
        let hwnd = player.expect("window")["hwnd"].as_i64().unwrap() as *mut _;
        player.command(json!({"type":"video","codec":codec,"width":320,"height":240,"fps":30}));
        player.command(json!({"type":"audio","enabled":true}));
        player.send(1, &frame);
        let hidden = player.expect("stats");
        assert_eq!(hidden["fps"], 0.0);
        assert_eq!(hidden["skipped"], 1);
        // Exercise the renderer's own HWND only, behind all other windows.
        unsafe {
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            assert_eq!(pid, player.0.id());
            assert_ne!(
                SetWindowPos(
                    hwnd,
                    HWND_BOTTOM,
                    20,
                    20,
                    64,
                    48,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW
                ),
                0
            );
        }
        player.command(json!({"type":"focus","active":false,"visible":true}));
        frame[4] = 2;
        player.send(1, &frame);
        let ready = player.expect("ready");
        assert_eq!(ready["desktopGeneration"], 1);
        thread::sleep(Duration::from_millis(20));
        frame[4] = 3;
        player.send(1, &frame);
        let snapshot = json!({"type":"desktopRequest","requestId":"read","op":"snapshot","desktopGeneration":1});
        player.command(snapshot.clone());
        assert_eq!(player.expect("desktopReply")["ok"], false);
        player.command(json!({"type":"configure","config":{"mcp":true,"viewOnly":true}}));
        player.command(
            json!({"type":"desktopRequest","requestId":"key","op":"input","desktopGeneration":1,
            "event":{"type":"key","vk":65,"down":true,"modifiers":0}}),
        );
        assert_eq!(player.expect("desktopReply")["ok"], false);
        player.command(snapshot);
        let reply = player.expect("desktopReply");
        assert_eq!(reply["width"], 320);
        assert_eq!(reply["height"], 240);
        assert!(reply["png"].as_str().unwrap().starts_with("iVBOR"));
        for _ in 0..8 {
            player.send(2, &[0xf4, 0xff, 0xfe]);
            thread::sleep(Duration::from_millis(10));
        }
        let visible = player.expect("stats");
        assert_eq!(visible["hardware"], true);
        assert!(visible["fps"].as_f64().unwrap() > 0.0);
        assert_eq!(visible["audioOutput"]["state"], "silent");
        frame[0] = 0;
        frame[4] = 5;
        player.send(1, &frame);
        player.expect("requestKeyframe");
        frame[0] = 1;
        frame[4] = 6;
        player.send(1, &frame);
        let recovered = player.expect("stats");
        assert_eq!(recovered["droppedBeforeDecode"], 1);
        assert!(recovered["fps"].as_f64().unwrap() > 0.0);
        // Inspect the renderer's pipe, without connecting a host or sending
        // keys to the local desktop. Revoke control with keypad Enter held.
        player.command(json!({"type":"configure","config":{"mcp":true,"viewOnly":false}}));
        for (n, (down, mask)) in [(true, 2), (true, 18), (false, 0)].into_iter().enumerate() {
            player.command(
                json!({"type":"desktopRequest","requestId":format!("key-{n}"),
                "op":"input","desktopGeneration":1,
                "event":{"type":"key","vk":13,"down":down,"modifiers":mask}}),
            );
            let input = player.expect("assistantInput");
            assert_eq!(input["requestId"], format!("key-{n}"));
            assert_eq!(input["desktopGeneration"], 1);
            assert_eq!(
                input["event"],
                json!({"type":"key","virtualKey":13,"pressed":down,"modifiers":mask,"flags":0})
            );
            assert_eq!(player.expect("desktopReply")["ok"], true);
        }
        player.command(json!({"type":"configure","config":{"mcp":false,"viewOnly":true}}));
        let release = player.expect("assistantInput");
        assert_eq!(release["desktopGeneration"], 1);
        assert!(release["requestId"].is_null());
        assert_eq!(
            release["event"],
            json!({"type":"key","virtualKey":13,"pressed":false,"modifiers":16,"flags":0})
        );
        player.command(json!({"type":"configure","config":{"mcp":true,"viewOnly":false}}));
        let text = "测试🎮".repeat(1000);
        player.command(json!({"type":"desktopRequest","requestId":"text",
            "op":"input","desktopGeneration":1,"event":{"type":"text","text":text}}));
        let mut output = String::new();
        for _ in 0..2 {
            let chunk = player.expect("assistantInput");
            assert_eq!(chunk["requestId"], "text");
            assert_eq!(chunk["desktopGeneration"], 1);
            let part = chunk["event"]["text"].as_str().unwrap();
            assert!(part.len() <= 8192);
            output.push_str(part);
        }
        assert_eq!(output, text);
        assert_eq!(player.expect("desktopReply")["ok"], true);
        player.finish();
        if let Some(dir) = dir {
            let path = dir.join(format!("native-{pid}.jsonl"));
            let rows = fs::read_to_string(&path).unwrap();
            fs::remove_file(path).unwrap();
            fs::remove_dir(dir).unwrap();
            let rows: Vec<Value> = rows
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert!(rows[0]["presentIntervals"].is_null());
            let visible = rows.iter().find(|row| row["displayed"] == 2).unwrap();
            assert_eq!(visible["presentIntervals"], 1);
            assert!(visible["presentP95Ms"].as_f64().unwrap() > 0.0);
            assert_eq!(visible["presentMaxMs"], visible["presentP95Ms"]);
            // The skipped frame must not erase a visible gap spanning
            // a stats boundary. Only a hidden window resets this clock.
            assert!(rows.iter().any(|row| row["presentStalls100Ms"] == 1));
        }
    }
}
