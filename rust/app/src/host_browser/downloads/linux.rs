use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gtk::prelude::WidgetExt;
use tauri::Webview;
use webkit2gtk::glib::prelude::*;
use webkit2gtk::{
    Download, DownloadExt, PolicyDecisionExt, PolicyDecisionType, ResponsePolicyDecision,
    ResponsePolicyDecisionExt, URIRequestExt, URIResponseExt, WebContextExt, WebView, WebViewExt,
};

use super::{Source, Transfer};

thread_local! {
    static ACTIVE: RefCell<HashMap<String, Download>> = RefCell::new(HashMap::new());
}

pub(in crate::host_browser) fn attach(view: &Webview, source: Source) -> tauri::Result<()> {
    view.with_webview(move |platform| {
        let view = platform.inner();
        if let Some(context) = view.context() {
            let owner = view.downgrade();
            let listener = context.connect_download_started(move |_, download| {
                if matches_view(download, &owner) {
                    track(download, &source);
                }
            });
            let listener = RefCell::new(Some(listener));
            view.connect_destroy(move |_| {
                if let Some(listener) = listener.borrow_mut().take() {
                    context.disconnect(listener);
                }
            });
        }
        view.connect_decide_policy(|_, decision, kind| {
            if kind == PolicyDecisionType::Response
                && let Some(policy) = decision.downcast_ref::<ResponsePolicyDecision>()
                && let Some(response) = policy.response()
                && (200..300).contains(&response.status_code())
            {
                let attachment = response
                    .http_headers()
                    .and_then(|headers| headers.one("Content-Disposition"))
                    .is_some_and(|value| super::files::is_attachment(&value));
                let pdf = response
                    .mime_type()
                    .is_some_and(|mime| mime.eq_ignore_ascii_case("application/pdf"));
                if attachment || pdf || !policy.is_mime_type_supported() {
                    decision.download();
                    return true;
                }
            }
            false
        });
    })
}

fn matches_view(download: &Download, owner: &webkit2gtk::glib::WeakRef<WebView>) -> bool {
    owner
        .upgrade()
        .is_some_and(|owner| download.web_view().as_ref() == Some(&owner))
}

fn track(download: &Download, source: &Source) {
    let transfer = Rc::new(RefCell::new(None::<Transfer>));
    let started = transfer.clone();
    let origin = source.clone();
    download.connect_decide_destination(move |download, name| {
        let url = download
            .request()
            .and_then(|request| request.uri())
            .unwrap_or_default();
        let total = download
            .response()
            .map_or(0, |response| response.content_length());
        let result = origin.begin(&url, name, total);
        match result {
            Ok(transfer) => {
                watch_cancel(download, &origin, &transfer);
                download.set_destination(&transfer.path.to_string_lossy());
                *started.borrow_mut() = Some(transfer);
            }
            Err(error) => {
                eprintln!("Host browser could not start the download: {error}");
                download.cancel();
            }
        }
        true
    });
    let progress = transfer.clone();
    let source_progress = source.clone();
    download.connect_received_data(move |download, _| {
        if let Some(transfer) = &*progress.borrow() {
            let total = download
                .response()
                .map_or(0, |response| response.content_length());
            source_progress.progress(transfer, download.received_data_length(), total);
        }
    });
    let failed = Rc::new(Cell::new(false));
    let fail = failed.clone();
    download.connect_failed(move |_, _| fail.set(true));
    let source = source.clone();
    download.connect_finished(move |download| {
        let Some(transfer) = transfer.borrow_mut().take() else {
            return;
        };
        ACTIVE.with(|operations| operations.borrow_mut().remove(&transfer.id));
        let total = download
            .response()
            .map_or(0, |response| response.content_length());
        source.finish(
            &transfer,
            !failed.get(),
            download.received_data_length(),
            total,
        );
    });
}

fn watch_cancel(download: &Download, source: &Source, transfer: &Transfer) {
    let id = transfer.id.clone();
    ACTIVE.with(|operations| operations.borrow_mut().insert(id.clone(), download.clone()));
    let cancel = transfer.cancel.clone();
    let done = transfer.done.clone();
    let app = source.app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::select! {
            biased;
            _ = done.cancelled() => {}
            _ = cancel.cancelled() => {
                let _ = app.run_on_main_thread(move || {
                    let download = ACTIVE.with(|operations| operations.borrow().get(&id).cloned());
                    if let Some(download) = download {
                        download.cancel();
                    }
                });
            }
        }
    });
}
