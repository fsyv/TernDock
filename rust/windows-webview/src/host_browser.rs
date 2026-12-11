use std::rc::Rc;

use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG, COREWEBVIEW2_FAVICON_IMAGE_FORMAT_PNG,
    COREWEBVIEW2_KEY_EVENT_KIND, COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN,
    COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_ALWAYS_ALLOW, ICoreWebView2, ICoreWebView2_14,
    ICoreWebView2_15, ICoreWebView2Controller,
};
use webview2_com::{
    AcceleratorKeyPressedEventHandler, CapturePreviewCompletedHandler, FaviconChangedEventHandler,
    GetFaviconCompletedHandler, ServerCertificateErrorDetectedEventHandler, take_pwstr,
};
use windows::Win32::Foundation::E_OUTOFMEMORY;
use windows::Win32::System::Com::{IStream, STREAM_SEEK_SET};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows_core::{Error, Interface, PWSTR, Result};

const FAVICON_BYTES: usize = 64 * 1024;
const SNAPSHOT_BYTES: usize = 16 * 1024 * 1024;
const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";

#[derive(Clone, Copy)]
pub enum Shortcut {
    NewTab,
    CloseTab,
    Reload,
    FocusAddress,
}

pub fn accept_page_certificate_errors(controller: &ICoreWebView2Controller) -> Result<()> {
    // SAFETY: Registration is on the UI thread of an isolated host browser page.
    let page: ICoreWebView2_14 = unsafe { controller.CoreWebView2()? }.cast()?;
    let handler = ServerCertificateErrorDetectedEventHandler::create(Box::new(|_, args| {
        if let Some(args) = args {
            // SAFETY: The runtime supplied these arguments for this page's request.
            unsafe { args.SetAction(COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_ALWAYS_ALLOW)? };
        }
        Ok(())
    }));
    // SAFETY: The host page retains its callback for the lifetime of its WebView.
    unsafe { page.add_ServerCertificateErrorDetected(&handler, &mut 0) }
}

pub fn register_shortcuts(
    controller: &ICoreWebView2Controller,
    callback: impl Fn(Shortcut) + 'static,
) -> Result<()> {
    let handler = AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else {
            return Ok(());
        };
        let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
        let mut key = 0;
        // SAFETY: The runtime supplied this event argument on the controller's UI
        // thread. Read the modifier state inside the accompanying key callback.
        unsafe {
            args.KeyEventKind(&mut kind)?;
            if kind != COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN || GetKeyState(VK_CONTROL.0.into()) >= 0
            {
                return Ok(());
            }
            args.VirtualKey(&mut key)?;
        }
        let shortcut = match key {
            0x54 => Shortcut::NewTab,
            0x57 => Shortcut::CloseTab,
            0x52 => Shortcut::Reload,
            0x4c => Shortcut::FocusAddress,
            _ => return Ok(()),
        };
        // SAFETY: Mark the live accelerator callback handled before executing
        // app actions so built-in WebView shortcuts cannot run as well.
        unsafe { args.SetHandled(true)? };
        callback(shortcut);
        Ok(())
    }));
    // SAFETY: The UI-owned controller retains the event handler for its lifetime.
    unsafe { controller.add_AcceleratorKeyPressed(&handler, &mut 0) }
}

pub fn register_favicons(
    controller: &ICoreWebView2Controller,
    callback: impl Fn(String, Vec<u8>) + 'static,
) -> Result<()> {
    let callback = Rc::new(callback);
    // SAFETY: The controller is used on its owning WebView2 UI thread.
    let webview: ICoreWebView2_15 = unsafe { controller.CoreWebView2()? }.cast()?;
    let handler = FaviconChangedEventHandler::create(Box::new(move |sender, _| {
        let Some(webview) = sender else {
            return Ok(());
        };
        let callback = callback.clone();
        fetch_favicon(&webview, move |page, image| callback(page, image))
    }));
    // SAFETY: The tab's WebView retains the handler until it is destroyed.
    unsafe { webview.add_FaviconChanged(&handler, &mut 0) }
}

pub fn refresh_favicon(
    controller: &ICoreWebView2Controller,
    callback: impl FnOnce(String, Vec<u8>) + 'static,
) -> Result<()> {
    // SAFETY: The controller is used on its owning WebView2 UI thread.
    let webview = unsafe { controller.CoreWebView2()? };
    fetch_favicon(&webview, callback)
}

fn fetch_favicon(
    webview: &ICoreWebView2,
    callback: impl FnOnce(String, Vec<u8>) + 'static,
) -> Result<()> {
    let mut source = PWSTR::null();
    // SAFETY: The pointer is the COM-allocated output string from this WebView.
    unsafe { webview.Source(&mut source)? };
    let source = take_pwstr(source);
    let favicon: ICoreWebView2_15 = webview.cast()?;
    let handler = GetFaviconCompletedHandler::create(Box::new(move |status, stream| {
        if status.is_ok()
            && let Some(bytes) = stream
                .as_ref()
                .and_then(|stream| png_bytes(stream, FAVICON_BYTES))
        {
            callback(source, bytes);
        }
        Ok(())
    }));
    // SAFETY: The WebView instance and completion handler live through registration.
    unsafe { favicon.GetFavicon(COREWEBVIEW2_FAVICON_IMAGE_FORMAT_PNG, &handler) }
}

pub fn capture_preview(
    controller: &ICoreWebView2Controller,
    callback: impl FnOnce(Option<Vec<u8>>) + 'static,
) -> Result<()> {
    // SAFETY: SHCreateMemStream initializes a private empty COM IStream. The
    // controller and all stream calls remain on this tab's UI thread.
    let stream =
        unsafe { SHCreateMemStream(None) }.ok_or_else(|| Error::from_hresult(E_OUTOFMEMORY))?;
    let completed = stream.clone();
    let handler = CapturePreviewCompletedHandler::create(Box::new(move |status| {
        callback(
            status
                .ok()
                .and_then(|()| png_bytes(&completed, SNAPSHOT_BYTES)),
        );
        Ok(())
    }));
    // SAFETY: Both the stream and capture handler are owned by this caller
    // until WebView2 accepts them. The handler retains the stream while reading.
    unsafe {
        controller.CoreWebView2()?.CapturePreview(
            COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
            &stream,
            &handler,
        )
    }
}

fn png_bytes(stream: &IStream, max: usize) -> Option<Vec<u8>> {
    // SAFETY: The stream is exclusively being read on its COM apartment
    // after the operation reported completion.
    unsafe { stream.Seek(0, STREAM_SEEK_SET, None) }.ok()?;
    let mut image = Vec::new();
    let mut chunk = [0_u8; 8192];
    loop {
        let mut read = 0;
        // SAFETY: The stream can write at most chunk.len() bytes and initializes
        // read with the exact number it wrote.
        unsafe {
            stream.Read(
                chunk.as_mut_ptr().cast(),
                chunk.len() as u32,
                Some(&mut read),
            )
        }
        .ok()
        .ok()?;
        if read == 0 {
            break;
        }
        if image.len() + read as usize > max {
            return None;
        }
        image.extend_from_slice(chunk.get(..read as usize)?);
    }
    image.starts_with(PNG_MAGIC).then_some(image)
}
