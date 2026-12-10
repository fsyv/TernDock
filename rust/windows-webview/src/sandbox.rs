use std::borrow::Cow;

use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_PERMISSION_STATE_DENY, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL, ICoreWebView2_2, ICoreWebView2_4,
    ICoreWebView2_22, ICoreWebView2Controller,
};
use webview2_com::{
    DownloadStartingEventHandler, PermissionRequestedEventHandler, WebMessageReceivedEventHandler,
    WebResourceRequestedEventHandler, take_pwstr,
};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows_core::{HSTRING, Interface, PWSTR, Result};

pub struct Asset {
    pub body: Cow<'static, [u8]>,
    pub headers: String,
}

/// Install controls on a blank WebView before the package may navigate or execute.
pub fn attach(
    controller: &ICoreWebView2Controller,
    origin: String,
    read: impl Fn(&str) -> Option<Asset> + 'static,
    receive: impl Fn(&str) + 'static,
) -> Result<()> {
    // SAFETY: Called on the UI apartment that owns the controller. WebView2
    // owns each callback and invokes it on that apartment with valid arguments.
    unsafe {
        let webview = controller.CoreWebView2()?;
        let environment = webview.cast::<ICoreWebView2_2>()?.Environment()?;
        let settings = webview.Settings()?;
        settings.SetAreHostObjectsAllowed(false)?;
        settings.SetAreDefaultScriptDialogsEnabled(false)?;
        settings.SetAreDevToolsEnabled(false)?;
        settings.SetAreDefaultContextMenusEnabled(false)?;
        let mut token = 0;
        webview.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args {
                    args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
                }
                Ok(())
            })),
            &mut token,
        )?;
        webview.cast::<ICoreWebView2_4>()?.add_DownloadStarting(
            &DownloadStartingEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args {
                    args.SetHandled(true)?;
                    args.SetCancel(true)?;
                }
                Ok(())
            })),
            &mut token,
        )?;
        let request_origin = origin.clone();
        webview.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else {
                    return Ok(());
                };
                let request = args.Request()?;
                let mut uri = PWSTR::null();
                let mut method = PWSTR::null();
                request.Uri(&mut uri)?;
                let uri = take_pwstr(uri);
                request.Method(&mut method)?;
                let method = take_pwstr(method);
                let asset = uri
                    .strip_prefix(&request_origin)
                    .filter(|_| method == "GET")
                    .and_then(&read);
                let response = if let Some(asset) = asset {
                    let headers = HSTRING::from(asset.headers);
                    let body = SHCreateMemStream(Some(&asset.body));
                    environment.CreateWebResourceResponse(
                        body.as_ref(),
                        200,
                        &HSTRING::from("OK"),
                        &headers,
                    )?
                } else {
                    environment.CreateWebResourceResponse(
                        None,
                        404,
                        &HSTRING::from("Not Found"),
                        &HSTRING::new(),
                    )?
                };
                args.SetResponse(&response)
            })),
            &mut token,
        )?;
        webview
            .cast::<ICoreWebView2_22>()?
            .AddWebResourceRequestedFilterWithRequestSourceKinds(
                &HSTRING::from("*"),
                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
            )?;
        webview.add_WebMessageReceived(
            &WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else {
                    return Ok(());
                };
                let mut source = PWSTR::null();
                args.Source(&mut source)?;
                if take_pwstr(source) != format!("{origin}index.html") {
                    return Ok(());
                }
                let mut json = PWSTR::null();
                args.WebMessageAsJson(&mut json)?;
                let data = take_pwstr(json);
                if data.len() <= 4 * 1024 * 1024 {
                    receive(&data);
                }
                Ok(())
            })),
            &mut token,
        )?;
    }
    Ok(())
}

pub fn send(controller: &ICoreWebView2Controller, json: &str) -> Result<()> {
    // SAFETY: The caller dispatches this to the controller's UI apartment.
    unsafe {
        controller
            .CoreWebView2()?
            .PostWebMessageAsJson(&HSTRING::from(json))
    }
}
