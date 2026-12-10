use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock, mpsc};
use std::time::Duration;

use windows::Win32::Foundation::{ERROR_IO_PENDING, GlobalFree, HGLOBAL};
use windows::Win32::Networking::WinHttp::*;
use windows_core::{HSTRING, PCWSTR, w};

pub enum Route {
    Direct,
    Proxy {
        scheme: &'static str,
        host: String,
        port: u16,
    },
}

struct Handle(usize);

impl Handle {
    fn raw(&self) -> *mut c_void {
        self.0 as *mut c_void
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: This wrapper owns the non-null WinHTTP handle.
        let _ = unsafe { WinHttpCloseHandle(self.raw()) };
    }
}

struct SystemConfig(WINHTTP_CURRENT_USER_IE_PROXY_CONFIG);

impl Drop for SystemConfig {
    fn drop(&mut self) {
        for value in [
            self.0.lpszAutoConfigUrl,
            self.0.lpszProxy,
            self.0.lpszProxyBypass,
        ] {
            if !value.is_null() {
                // SAFETY: WinHTTP allocates these three strings with GlobalAlloc.
                let _ = unsafe { GlobalFree(Some(HGLOBAL(value.0.cast()))) };
            }
        }
    }
}

struct ProxyResult(WINHTTP_PROXY_RESULT);

impl Drop for ProxyResult {
    fn drop(&mut self) {
        // SAFETY: The result was initialized by WinHttpGetProxyResult.
        unsafe { WinHttpFreeProxyResult(&mut self.0) };
    }
}

static SESSION: OnceLock<Option<Handle>> = OnceLock::new();
static NEXT_REQUEST: AtomicUsize = AtomicUsize::new(1);
static COMPLETIONS: LazyLock<Mutex<HashMap<usize, mpsc::Sender<bool>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

unsafe extern "system" fn on_status(
    _: *mut c_void,
    context: usize,
    status: u32,
    _: *mut c_void,
    _: u32,
) {
    let mut pending = COMPLETIONS.lock().unwrap_or_else(|err| err.into_inner());
    if let Some(sender) = pending.remove(&context) {
        let _ = sender.send(status == WINHTTP_CALLBACK_STATUS_GETPROXYFORURL_COMPLETE);
    }
}

pub fn resolve_system(target: &str) -> Option<Route> {
    let mut config = SystemConfig(WINHTTP_CURRENT_USER_IE_PROXY_CONFIG::default());
    // SAFETY: config is writable, and its allocation fields are owned by the wrapper.
    unsafe { WinHttpGetIEProxyConfigForCurrentUser(&mut config.0) }.ok()?;
    let discover = config.0.fAutoDetect.as_bool();
    let script = PCWSTR(config.0.lpszAutoConfigUrl.0);
    resolve(target, script, discover)
}

pub fn resolve_script(target: &str, script: &str) -> Option<Route> {
    let script = HSTRING::from(script);
    resolve(target, PCWSTR(script.as_ptr()), false)
}

fn resolve(target: &str, script: PCWSTR, discover: bool) -> Option<Route> {
    let mut options = WINHTTP_AUTOPROXY_OPTIONS::default();
    if !script.is_null() {
        options.dwFlags |= WINHTTP_AUTOPROXY_CONFIG_URL;
        options.lpszAutoConfigUrl = script;
    }
    if discover {
        options.dwFlags |= WINHTTP_AUTOPROXY_AUTO_DETECT;
        options.dwAutoDetectFlags = WINHTTP_AUTO_DETECT_TYPE_DNS_A | WINHTTP_AUTO_DETECT_TYPE_DHCP;
    }
    if options.dwFlags == 0 {
        return None;
    }
    if target.starts_with("http://") {
        options.dwFlags |= WINHTTP_AUTOPROXY_NO_CACHE_CLIENT | WINHTTP_AUTOPROXY_NO_CACHE_SVC;
    }
    let session = SESSION
        .get_or_init(|| {
            // SAFETY: The name is a terminated literal and both proxy strings may be null.
            let raw = unsafe {
                WinHttpOpen(
                    w!("Netcatty"),
                    WINHTTP_ACCESS_TYPE_NO_PROXY,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    WINHTTP_FLAG_ASYNC,
                )
            };
            (!raw.is_null()).then(|| Handle(raw as usize))
        })
        .as_ref()?;

    let mut raw = ptr::null_mut();
    // SAFETY: The shared session is live, and raw is writable.
    if unsafe { WinHttpCreateProxyResolver(session.raw(), &mut raw) } != 0 || raw.is_null() {
        return None;
    }
    let resolver = Handle(raw as usize);
    // SAFETY: The callback is process-wide and treats the context only as a numeric key.
    let previous = unsafe {
        WinHttpSetStatusCallback(
            resolver.raw(),
            Some(on_status),
            WINHTTP_CALLBACK_FLAG_GETPROXYFORURL_COMPLETE | WINHTTP_CALLBACK_FLAG_REQUEST_ERROR,
            0,
        )
    };
    if previous.is_some_and(|callback| callback as usize == usize::MAX) {
        return None;
    }
    let target = HSTRING::from(target);
    let context = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed);
    let (sender, receiver) = mpsc::channel();
    COMPLETIONS
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .insert(context, sender);
    // SAFETY: The resolver, terminated strings and options are alive for the call.
    let status =
        unsafe { WinHttpGetProxyForUrlEx(resolver.raw(), &target, &options, Some(context)) };
    let completed = status == ERROR_IO_PENDING.0
        && receiver
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or(false);
    COMPLETIONS
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .remove(&context);
    if !completed {
        return None;
    }
    let mut result = WINHTTP_PROXY_RESULT::default();
    // SAFETY: WinHTTP has signalled completion on the still-live resolver.
    if unsafe { WinHttpGetProxyResult(resolver.raw(), &mut result) } != 0 {
        return None;
    }
    let result = ProxyResult(result);
    if result.0.cEntries == 0 || result.0.pEntries.is_null() {
        return None;
    }
    // SAFETY: WinHTTP reported at least one entry and the result owns the array.
    let first = unsafe { &*result.0.pEntries };
    if !first.fProxy.as_bool() {
        return Some(Route::Direct);
    }
    let scheme = match first.ProxyScheme {
        WINHTTP_INTERNET_SCHEME_HTTP => "http",
        WINHTTP_INTERNET_SCHEME_HTTPS => "https",
        WINHTTP_INTERNET_SCHEME_SOCKS => "socks4",
        _ => return None,
    };
    if first.pwszProxy.is_null() {
        return None;
    }
    // SAFETY: The proxy hostname is a terminated WinHTTP string owned by the result.
    let host = unsafe { first.pwszProxy.to_string() }.ok()?;
    Some(Route::Proxy {
        scheme,
        host,
        port: first.ProxyPort,
    })
}
