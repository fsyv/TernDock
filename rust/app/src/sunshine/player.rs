//! Keep the player's exit deadline independent of a potentially blocked stdin.
use serde_json::Value;
use std::{
    io::{self, Write},
    process::Child,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};

const POLL: Duration = Duration::from_millis(100);
const CAPACITY: usize = 64;

pub(super) struct Control {
    tx: SyncSender<Value>,
    stopping: AtomicBool,
}

impl Control {
    pub(super) fn new() -> (Self, Receiver<Value>) {
        let (tx, rx) = mpsc::sync_channel(CAPACITY);
        (
            Self {
                tx,
                stopping: AtomicBool::new(false),
            },
            rx,
        )
    }

    pub(super) fn send(&self, command: Value) -> Result<(), String> {
        if self.stopping.load(Ordering::Acquire) {
            return Err("串流正在关闭".into());
        }
        self.tx.try_send(command).map_err(|error| match error {
            TrySendError::Full(_) => "播放器繁忙，请稍后重试".to_owned(),
            TrySendError::Disconnected(_) => "串流进程已结束，请重新连接".to_owned(),
        })
    }

    pub(super) fn stop(&self) {
        // Out of band so stop works even when the command queue is full.
        self.stopping.store(true, Ordering::Release);
    }

    fn write_commands(
        &self,
        mut pipe: impl Write,
        start: Value,
        rx: Receiver<Value>,
        done: &AtomicBool,
    ) -> io::Result<()> {
        let mut next = Some(start);
        while !done.load(Ordering::Acquire) {
            if self.stopping.load(Ordering::Acquire) {
                pipe.write_all(b"{\"type\":\"stop\"}\n")?;
                return pipe.flush();
            }
            if let Some(command) = next.take() {
                writeln!(pipe, "{command}")?;
                pipe.flush()?;
            }
            match rx.recv_timeout(POLL) {
                Ok(command) => next = Some(command),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        Ok(())
    }

    pub(super) fn supervise(&self, mut child: Child, start: Value, rx: Receiver<Value>) {
        let stdin = child.stdin.take().expect("player stdin is piped");
        let done = AtomicBool::new(false);
        thread::scope(|scope| {
            let writer = scope.spawn(|| self.write_commands(stdin, start, rx, &done));
            let mut stopping_at = None;
            while matches!(child.try_wait(), Ok(None)) {
                if self.stopping.load(Ordering::Acquire) || writer.is_finished() {
                    let since = stopping_at.get_or_insert_with(Instant::now);
                    if since.elapsed() >= Duration::from_secs(3) {
                        break;
                    }
                }
                thread::sleep(POLL);
            }
            // Killing a hung child closes the read handle and wakes WriteFile.
            done.store(true, Ordering::Release);
            let _ = child.kill();
            let _ = child.wait();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn full_queue_never_blocks_shutdown_or_replays_pending_input() {
        let (control, rx) = Control::new();
        for _ in 0..CAPACITY {
            control.send(json!({"type":"paste"})).unwrap();
        }
        assert!(control.send(json!({"type":"focus"})).is_err());
        control.stop();
        assert!(control.send(json!({"type":"paste"})).is_err());
        let mut output = Vec::new();
        control
            .write_commands(
                &mut output,
                json!({"type":"start"}),
                rx,
                &AtomicBool::new(false),
            )
            .unwrap();
        assert_eq!(output, b"{\"type\":\"stop\"}\n");
    }

    #[test]
    fn hung_player_cannot_block_the_exit_deadline() {
        // Only the dedicated child of this test sleeps. It deliberately
        // leaves its stdin pipe unread for longer than the shutdown budget.
        const CHILD: &str = "TERNDOCK_TEST_HUNG_PLAYER";
        if std::env::var_os(CHILD).is_some() {
            thread::sleep(Duration::from_secs(15));
            return;
        }
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "sunshine::player::tests::hung_player_cannot_block_the_exit_deadline",
            ])
            .env(CHILD, "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let (control, rx) = Control::new();
        let start = Instant::now();
        thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(250));
                control.stop();
            });
            control.supervise(child, Value::String("x".repeat(2 * 1024 * 1024)), rx);
        });
        assert!(start.elapsed() >= Duration::from_secs(3));
        assert!(start.elapsed() < Duration::from_secs(10));
    }
}
