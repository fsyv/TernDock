use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use tauri::webview::DownloadEvent;
use url::Url;

use super::{Source, Transfer};

pub(in crate::host_browser) struct Tracker {
    source: Source,
    active: Mutex<Vec<(Url, Transfer)>>,
}

impl Tracker {
    pub(in crate::host_browser) fn new(source: Source) -> Self {
        Self {
            source,
            active: Mutex::new(Vec::new()),
        }
    }

    pub(in crate::host_browser) fn event(&self, event: DownloadEvent<'_>) -> bool {
        match event {
            DownloadEvent::Requested { url, destination } => {
                let name = super::files::filename(destination);
                let Ok(transfer) = self.source.begin(url.as_str(), &name, 0) else {
                    return false;
                };
                *destination = transfer.path.clone();
                tauri::async_runtime::spawn(monitor(self.source.clone(), transfer.clone()));
                self.active.lock().unwrap().push((url, transfer));
            }
            DownloadEvent::Finished { url, path, success } => {
                let mut active = self.active.lock().unwrap();
                let index = path
                    .as_deref()
                    .and_then(|path| {
                        active
                            .iter()
                            .position(|(_, transfer)| transfer.path == path)
                    })
                    .or_else(|| active.iter().position(|(requested, _)| *requested == url));
                if let Some(index) = index {
                    let (_, transfer) = active.remove(index);
                    drop(active);
                    self.source.finish(&transfer, success, 0, 0);
                }
            }
            _ => {}
        }
        true
    }
}

impl Drop for Tracker {
    fn drop(&mut self) {
        for (_, transfer) in self.active.get_mut().unwrap().drain(..) {
            self.source.finish(&transfer, false, 0, 0);
        }
    }
}

async fn monitor(source: Source, transfer: Transfer) {
    let mut pending = transfer.path.clone().into_os_string();
    pending.push(".crdownload");
    let pending = PathBuf::from(pending);
    loop {
        tokio::select! {
            _ = transfer.done.cancelled() => return,
            _ = transfer.cancel.cancelled() => return,
            _ = tokio::time::sleep(Duration::from_millis(250)) => {
                let file = match tokio::fs::metadata(&pending).await {
                    Ok(metadata) => Ok(metadata),
                    Err(_) => tokio::fs::metadata(&transfer.path).await,
                };
                if let Ok(file) = file {
                    source.progress(&transfer, file.len(), 0);
                }
            }
        }
    }
}
