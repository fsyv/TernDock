#![cfg(windows)]

pub mod application_link;
pub mod appearance;
pub mod input_meter;
pub mod display_driver;
#[path = "../../windows-monitor.rs"]
pub mod monitor;
#[path = "../../windows-system-keys.rs"]
pub mod system_keys;
pub mod file_drag;
pub mod fonts;
pub mod host_browser;
pub mod pdf;
pub mod processes;
pub mod proxy;
pub mod sandbox;
pub mod screen_capture;
pub mod serial;
pub mod desktop;
pub mod stream_surface;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_DOWNLOAD_STATE, COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED,
    COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS, ICoreWebView2_4, ICoreWebView2Controller,
    ICoreWebView2DownloadOperation, ICoreWebView2DownloadStartingEventArgs,
};
use webview2_com::{
    BytesReceivedChangedEventHandler, DownloadStartingEventHandler, StateChangedEventHandler,
    take_pwstr,
};
use windows_core::{HSTRING, Interface, PWSTR, Result};

pub struct Request {
    pub url: String,
    pub suggested_path: PathBuf,
    pub content_disposition: String,
    pub total: u64,
}

pub struct Target {
    pub id: String,
    pub path: PathBuf,
}

#[derive(Clone, Copy)]
pub struct Statistics {
    pub received: u64,
    pub total: u64,
}

struct Active {
    operation: ICoreWebView2DownloadOperation,
    progress_event: i64,
    state_event: i64,
}

thread_local! {
    static OPERATIONS: RefCell<HashMap<String, Active>> = RefCell::new(HashMap::new());
}

pub fn register_downloads(
    controller: &ICoreWebView2Controller,
    begin: impl Fn(Request) -> Option<Target> + 'static,
    progress: impl Fn(&str, Statistics) + 'static,
    complete: impl Fn(&str, bool, Statistics) + 'static,
) -> Result<()> {
    // SAFETY: The controller is used on its WebView2 UI apartment and remains alive for the call.
    let webview: ICoreWebView2_4 = unsafe { controller.CoreWebView2()? }.cast()?;
    let progress = Rc::new(progress);
    let complete = Rc::new(complete);
    let handler = DownloadStartingEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else {
            return Ok(());
        };
        // SAFETY: WebView2 supplies valid event args on its UI apartment.
        let operation = unsafe { args.DownloadOperation()? };
        let request = read_request(&args, &operation)?;
        let Some(target) = begin(request) else {
            // SAFETY: Cancellation is permitted during DownloadStarting.
            return unsafe { args.SetCancel(true) };
        };
        if let Err(error) = start(
            &args,
            &operation,
            &target,
            progress.clone(),
            complete.clone(),
        ) {
            complete(&target.id, false, statistics(&operation));
            // SAFETY: The same DownloadStarting callback still owns the event args.
            let _ = unsafe { args.SetCancel(true) };
            return Err(error);
        }
        Ok(())
    }));
    // SAFETY: The runtime retains the handler until the WebView is destroyed. The token lives
    // for the duration of the registration call.
    unsafe { webview.add_DownloadStarting(&handler, &mut 0) }
}

pub fn cancel_download(id: &str) {
    let operation =
        OPERATIONS.with(|active| active.borrow().get(id).map(|entry| entry.operation.clone()));
    if let Some(operation) = operation {
        // SAFETY: Operations are stored and retrieved on the owning UI apartment.
        let _ = unsafe { operation.Cancel() };
    }
}

fn read_request(
    args: &ICoreWebView2DownloadStartingEventArgs,
    operation: &ICoreWebView2DownloadOperation,
) -> Result<Request> {
    let mut url = PWSTR::null();
    let mut suggested_path = PWSTR::null();
    // SAFETY: Both APIs initialize the accompanying out pointer on success. take_pwstr
    // consumes WebView2's COM-allocated string.
    unsafe { operation.Uri(&mut url)? };
    let url = take_pwstr(url);
    // SAFETY: The event args are valid while handling DownloadStarting.
    unsafe { args.ResultFilePath(&mut suggested_path)? };
    let suggested_path = PathBuf::from(take_pwstr(suggested_path));
    let mut header = PWSTR::null();
    // SAFETY: The operation writes the Content-Disposition value to the out pointer.
    let content_disposition = match unsafe { operation.ContentDisposition(&mut header) } {
        Ok(()) => take_pwstr(header),
        Err(_) => String::new(),
    };
    let total = statistics(operation).total;
    Ok(Request {
        url,
        suggested_path,
        content_disposition,
        total,
    })
}

type Progress = Rc<dyn Fn(&str, Statistics)>;
type Complete = Rc<dyn Fn(&str, bool, Statistics)>;

fn start(
    args: &ICoreWebView2DownloadStartingEventArgs,
    operation: &ICoreWebView2DownloadOperation,
    target: &Target,
    progress: Progress,
    complete: Complete,
) -> Result<()> {
    let path = HSTRING::from(target.path.as_os_str());
    let progress_id = target.id.clone();
    let result_id = target.id.clone();
    let progress_handler =
        BytesReceivedChangedEventHandler::create(Box::new(move |operation, _| {
            if let Some(operation) = operation {
                progress(&progress_id, statistics(&operation));
            }
            Ok(())
        }));
    let state_handler = StateChangedEventHandler::create(Box::new(move |operation, _| {
        let Some(operation) = operation else {
            return Ok(());
        };
        let mut state = COREWEBVIEW2_DOWNLOAD_STATE::default();
        // SAFETY: The sender is the operation WebView2 supplied on its apartment.
        unsafe { operation.State(&mut state)? };
        if state != COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS {
            let entry = OPERATIONS.with(|active| active.borrow_mut().remove(&result_id));
            if let Some(entry) = entry {
                // SAFETY: Both tokens were registered against this download operation.
                unsafe {
                    let _ = operation.remove_BytesReceivedChanged(entry.progress_event);
                    let _ = operation.remove_StateChanged(entry.state_event);
                }
                complete(
                    &result_id,
                    state == COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED,
                    statistics(&operation),
                );
            }
        }
        Ok(())
    }));
    let mut progress_event = 0;
    let mut state_event = 0;
    // SAFETY: The event is still in DownloadStarting, the path is an owned HSTRING,
    // and the handler tokens are initialized when their registrations succeed.
    unsafe {
        args.SetResultFilePath(&path)?;
        args.SetHandled(true)?;
        operation.add_BytesReceivedChanged(&progress_handler, &mut progress_event)?;
        if let Err(error) = operation.add_StateChanged(&state_handler, &mut state_event) {
            let _ = operation.remove_BytesReceivedChanged(progress_event);
            return Err(error);
        }
    }
    OPERATIONS.with(|active| {
        active.borrow_mut().insert(
            target.id.clone(),
            Active {
                operation: operation.clone(),
                progress_event,
                state_event,
            },
        )
    });
    Ok(())
}

fn statistics(operation: &ICoreWebView2DownloadOperation) -> Statistics {
    let mut received = 0;
    let mut total = 0;
    // SAFETY: WebView2's operation is used on its apartment with valid i64 out values.
    unsafe {
        let _ = operation.BytesReceived(&mut received);
        let _ = operation.TotalBytesToReceive(&mut total);
    }
    Statistics {
        received: received.max(0) as u64,
        total: total.max(0) as u64,
    }
}
