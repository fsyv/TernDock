use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};

static ACTIVE: LazyLock<Mutex<HashMap<u16, usize>>> = LazyLock::new(Mutex::default);

pub(crate) struct Registration(u16);

pub(crate) fn register(port: u16) -> Registration {
    *ACTIVE.lock().unwrap().entry(port).or_default() += 1;
    Registration(port)
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut active = ACTIVE.lock().unwrap();
        if let Some(count) = active.get_mut(&self.0) {
            *count -= 1;
            if *count == 0 {
                active.remove(&self.0);
            }
        }
    }
}

pub(crate) fn contains(port: u16) -> bool {
    ACTIVE.lock().unwrap().contains_key(&port) || configured_ports().any(|p| p == port)
}

fn configured_ports() -> impl Iterator<Item = u16> {
    static PORTS: LazyLock<Vec<u16>> = LazyLock::new(|| {
        let flags = std::env::var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS").unwrap_or_default();
        let webview = flags.split_whitespace().filter_map(|flag| {
            let flag = flag.trim_matches(['"', '\'']);
            flag.strip_prefix("--remote-debugging-port=")?.parse().ok()
        });
        let inspector = std::env::var("WEBKIT_INSPECTOR_SERVER")
            .ok()
            .and_then(|value| value.rsplit_once(':')?.1.parse().ok());
        let development = std::env::var("VITE_DEV_SERVER_URL")
            .ok()
            .and_then(|value| url::Url::parse(&value).ok()?.port_or_known_default());
        webview.chain(inspector).chain(development).collect()
    });
    PORTS.iter().copied()
}
