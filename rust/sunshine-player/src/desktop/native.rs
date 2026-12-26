//! The supervisor authorizes MCP separately from interactive input. Automation
//! never reads the local screen or injects into the local input queue.
use super::*;

#[derive(Default)]
pub(crate) struct NativeControl {
    state: State,
    pub generation: u64,
    pub enabled: bool,
}

fn send(
    action: &Action,
    size: (u32, u32),
    generation: u64,
    request_id: Option<&str>,
) -> Result<(), String> {
    let origin = native_input::Origin::Assistant {
        generation,
        request_id,
    };
    native_input::forward(action, size, origin, |packet| {
        write_event(packet);
        Ok(())
    })
}

impl NativeControl {
    pub(crate) fn release(&mut self) {
        let _ = self
            .state
            .release(|event| send(event, (0, 0), self.generation, None));
    }

    pub(crate) fn preempt(&mut self) {
        if !self.enabled {
            return;
        }
        let last = self.state.manual.replace(Instant::now());
        if !self.state.held.is_empty() || last.is_none_or(|t| t.elapsed() >= QUIET_TIME) {
            self.release();
            write_event(json!({"type":"desktopPreempt","desktopGeneration":self.generation}));
        }
    }

    pub(crate) fn expire(&mut self, now: Instant) {
        if self.state.expired(now) {
            self.preempt();
        }
    }

    fn current(&self, request: &Request) -> bool {
        self.enabled && request.desktop_generation == Some(self.generation)
    }

    pub(crate) fn request(
        &mut self,
        mut request: Request,
        video: Option<&mut Video>,
        view_only: bool,
        manual: bool,
        complete: impl FnOnce(Snapshot) + Send + 'static,
    ) {
        let Some(video) = video.filter(|_| self.current(&request)) else {
            return request.reply(Err(STALE.into()));
        };
        let result = match request.op.as_str() {
            "release" => {
                self.release();
                Ok(())
            }
            "input" if view_only => Err("仅观看模式已禁止远端输入。".into()),
            "input"
                if manual
                    || self
                        .state
                        .manual
                        .is_some_and(|at| at.elapsed() < QUIET_TIME) =>
            {
                Err(MANUAL.into())
            }
            "input" => Action::parse(request.event.take()).and_then(|action| {
                let size = video.presented_size().ok_or(STALE)?;
                self.state.dispatch(&action, |event| {
                    send(event, size, self.generation, Some(&request.request_id))
                })
            }),
            "snapshot" if self.state.pending_snapshot => Err("上一次截图尚未完成。".into()),
            "snapshot" => {
                let (width, height, pixels) = match video.snapshot() {
                    Ok(frame) => frame,
                    Err(err) => return request.reply(Err(err.to_string())),
                };
                self.state.pending_snapshot = true;
                std::thread::spawn(move || {
                    let size = (width, height);
                    complete(Snapshot {
                        request,
                        size,
                        png: encode(size, &pixels),
                    });
                });
                return;
            }
            _ => Err(INVALID.into()),
        };
        if result.is_err() {
            self.release();
        }
        request.reply(result.map(|_| None));
    }

    pub(crate) fn complete(&mut self, snapshot: Snapshot, size: Option<(u32, u32)>) {
        self.state.pending_snapshot = false;
        if !self.current(&snapshot.request) || Some(snapshot.size) != size {
            return snapshot.request.reply(Err(STALE.into()));
        }
        snapshot
            .request
            .reply(snapshot.png.map(|png| Some((snapshot.size, png))));
    }
}
