use serde_json::{Value, json};
use webview2_com::Microsoft::Web::WebView2::Win32::{ICoreWebView2, ICoreWebView2Controller};
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler as Methods,
    DevToolsProtocolEventReceivedEventHandler as Events, take_pwstr,
};
use windows_core::{HSTRING, PWSTR, Result};

pub fn register(
    controller: &ICoreWebView2Controller,
    ready: impl FnOnce(Result<()>) + 'static,
) -> Result<()> {
    // SAFETY: All calls and callbacks use the controller's WebView2 UI apartment.
    unsafe {
        let webview = controller.CoreWebView2()?;
        let receiver =
            webview.GetDevToolsProtocolEventReceiver(&HSTRING::from("Fetch.requestPaused"))?;
        let processing = webview.clone();
        let mut token = 0;
        receiver.add_DevToolsProtocolEventReceived(
            &Events::create(Box::new(move |_, args| {
                let Some(args) = args else {
                    return Ok(());
                };
                let mut value = PWSTR::null();
                args.ParameterObjectAsJson(&mut value)?;
                let Ok(event) = serde_json::from_str::<Value>(&take_pwstr(value)) else {
                    return Ok(());
                };
                let Some(request) = event["requestId"].as_str() else {
                    return Ok(());
                };
                let Some(overrides) = attachment_response(&event) else {
                    return resume(&processing, request);
                };
                let fallback = processing.clone();
                let id = request.to_owned();
                let result = processing.CallDevToolsProtocolMethod(
                    &HSTRING::from("Fetch.continueResponse"),
                    &HSTRING::from(overrides.to_string()),
                    &Methods::create(Box::new(move |result, _| {
                        if result.is_err() {
                            resume(&fallback, &id)?;
                        }
                        Ok(())
                    })),
                );
                if result.is_err() {
                    resume(&processing, request)?;
                }
                Ok(())
            })),
            &mut token,
        )?;
        webview.CallDevToolsProtocolMethod(
            &HSTRING::from("Fetch.enable"),
            &HSTRING::from(
                json!({"patterns":[{"resourceType":"Document","requestStage":"Response"}]})
                    .to_string(),
            ),
            &Methods::create(Box::new(move |result, _| {
                ready(result);
                Ok(())
            })),
        )
    }
}

fn resume(webview: &ICoreWebView2, request: &str) -> Result<()> {
    // SAFETY: Only called from a callback for the same WebView2 on its UI apartment.
    unsafe {
        webview.CallDevToolsProtocolMethod(
            &HSTRING::from("Fetch.continueRequest"),
            &HSTRING::from(json!({"requestId":request}).to_string()),
            &Methods::create(Box::new(|_, _| Ok(()))),
        )
    }
}

fn attachment_response(event: &Value) -> Option<Value> {
    let code = event["responseStatusCode"].as_u64()?;
    if event["resourceType"] != "Document" || !(200..300).contains(&code) {
        return None;
    }
    let mut headers = event["responseHeaders"].as_array()?.clone();
    let has_name = |header: &Value, name: &str| {
        header["name"]
            .as_str()
            .is_some_and(|key| key.eq_ignore_ascii_case(name))
    };
    let mime = headers
        .iter()
        .find(|header| has_name(header, "content-type"))?["value"]
        .as_str()?;
    if !mime
        .split(';')
        .next()?
        .trim()
        .eq_ignore_ascii_case("application/pdf")
    {
        return None;
    }
    let disposition = headers
        .iter()
        .find(|header| has_name(header, "content-disposition"))
        .and_then(|header| header["value"].as_str())
        .unwrap_or_default();
    let (mode, parameters) = disposition.split_once(';').unwrap_or((disposition, ""));
    if mode.trim().eq_ignore_ascii_case("attachment") {
        return None;
    }
    let value = if parameters.is_empty() {
        "attachment".into()
    } else {
        format!("attachment;{parameters}")
    };
    headers.retain(|header| !has_name(header, "content-disposition"));
    headers.push(json!({"name":"content-disposition","value":value}));
    let mut response =
        json!({"requestId":event["requestId"],"responseCode":code,"responseHeaders":headers});
    if let Some(phrase) = event["responseStatusText"]
        .as_str()
        .filter(|text| !text.is_empty())
    {
        response["responsePhrase"] = json!(phrase);
    }
    Some(response)
}
