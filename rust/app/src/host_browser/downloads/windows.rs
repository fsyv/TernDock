use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use netcatty_windows_webview::{self as native, Target};
use tauri::Webview;

use super::{Source, Transfer, files};

pub(in crate::host_browser) fn attach(view: &Webview, source: Source) -> Result<(), String> {
    let (result, finish) = mpsc::sync_channel(1);
    view.with_webview(move |view| {
        let active = Rc::new(RefCell::new(HashMap::<String, Transfer>::new()));
        let new_downloads = active.clone();
        let progress = active.clone();
        let origin = source.clone();
        let progress_origin = source.clone();
        let registered = native::register_downloads(
            &view.controller(),
            move |request| {
                let name = files::content_filename(&request.content_disposition)
                    .unwrap_or_else(|| files::filename(&request.suggested_path));
                let transfer = origin.begin(&request.url, &name, request.total).ok()?;
                let target = Target {
                    id: transfer.id.clone(),
                    path: transfer.path.clone(),
                };
                watch_cancel(&origin, &transfer);
                new_downloads
                    .borrow_mut()
                    .insert(target.id.clone(), transfer);
                Some(target)
            },
            move |id, status| {
                if let Some(transfer) = progress.borrow().get(id) {
                    progress_origin.progress(transfer, status.received, status.total);
                }
            },
            move |id, success, status| {
                if let Some(transfer) = active.borrow_mut().remove(id) {
                    source.finish(&transfer, success, status.received, status.total);
                }
            },
        );
        if let Err(error) = registered {
            let _ = result.send(Err(error.to_string()));
            return;
        }
        let completed = result.clone();
        if native::pdf::register(&view.controller(), move |status| {
            if let Err(error) = status {
                eprintln!("WebView2 PDF response interception is unavailable: {error}");
            }
            let _ = completed.send(Ok(()));
        })
        .is_err()
        {
            let _ = result.send(Ok(()));
        }
    })
    .map_err(|error| error.to_string())?;
    finish
        .recv_timeout(Duration::from_secs(5))
        .map_err(|error| error.to_string())?
}

fn watch_cancel(source: &Source, transfer: &Transfer) {
    let id = transfer.id.clone();
    let cancel = transfer.cancel.clone();
    let done = transfer.done.clone();
    let app = source.app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::select! {
            biased;
            _ = done.cancelled() => {}
            _ = cancel.cancelled() => {
                let _ = app.run_on_main_thread(move || native::cancel_download(&id));
            }
        }
    });
}
