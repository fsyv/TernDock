//! Resolve adaptive settings for one view only. The owner and source can
//! both change while the stream is running. Never persist a sampled mode.
use super::{Session, Value, json};
use std::time::{Duration, Instant};
use tauri::Manager;

const MAX_PIXELS: u64 = 33_554_432;
const MAX_RATE: u32 = 240;

pub(in crate::sunshine) fn validate(config: &Value) -> Result<(), String> {
    let w = config["width"].as_u64().unwrap_or_default();
    let h = config["height"].as_u64().unwrap_or_default();
    if !(320..=8192).contains(&w)
        || !(200..=8192).contains(&h)
        || (w | h) & 1 != 0
        || w * h > MAX_PIXELS
    {
        return Err("分辨率超出串流范围，请选择偶数宽高且不超过 33,554,432 像素。".into());
    }
    if !matches!(config["fps"].as_u64(), Some(1..=240)) {
        return Err("请选择 1–240 FPS。".into());
    }
    if !matches!(config["bitrate"].as_u64(), Some(1..=1000))
        || config.get("channels").is_some_and(|n| !matches!(n.as_u64(), Some(2 | 6 | 8)))
        || config.get("volume").is_some_and(|n| !matches!(n.as_u64(), Some(0..=100)))
    {
        return Err("请检查串流码率、音量和声道设置。".into());
    }
    Ok(())
}

type Size = (u32, u32);

fn fit((width, height): Size) -> Size {
    let w = f64::from(width.max(1));
    let h = f64::from(height.max(1));
    let scale = (MAX_PIXELS as f64 / (w * h))
        .sqrt()
        .min(8192. / w.max(h))
        .min(1.);
    (((w * scale) as u32).max(320) & !1, ((h * scale) as u32).max(200) & !1)
}

fn dimensions(row: &Value) -> Option<Size> {
    let pixels = |key: &str| row[key].as_u64().filter(|v| (1..=65535).contains(v)).map(|v| v as u32);
    Some((pixels("width")?, pixels("height")?))
}

fn surface_size(catalog: &Value, id: &str) -> Option<Size> {
    let rows = catalog["surfaces"].as_array()?;
    let target = rows.iter().find(|row| row["id"] == id)?;
    // A launchable app has no dimensions of its own. Resolve it only if
    // there is one unambiguous running window in the authorized list.
    if target["kind"] == "app" {
        let mut children = rows.iter().filter(|row| row["parentId"] == id);
        let only = children.next()?;
        if children.next().is_some() {
            return None;
        }
        return dimensions(only);
    }
    dimensions(target)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Local {
    size: Size,
    refresh: Option<u32>,
}

fn local_mode(session: &Session, refresh: bool) -> Option<Local> {
    #[cfg(windows)]
    {
        let hwnd = session.view.lock().unwrap().layout.as_ref()?.0;
        let mode = netcatty_windows_webview::monitor::Monitor::from_window(hwnd, refresh)?;
        Some(Local { size: mode.size, refresh: mode.refresh })
    }
    #[cfg(target_os = "macos")]
    {
        let owner = session.view.lock().unwrap().owner.clone();
        let window = session.app.get_webview_window(&owner)?;
        let hwnd = crate::sunshine::window_id(&window).ok()?;
        let [w, h, fps] = deskferry_stream::macos::screen_mode(hwnd)?;
        (w != 0 && h != 0).then_some(Local {
            size: (w, h),
            refresh: (refresh && fps > 1).then_some(fps),
        })
    }
}

fn follows_local(config: &Value) -> bool {
    config["resolution"] == "local" || config["followRefresh"] == true
}

pub(super) struct Profile {
    local: Option<Local>,
    candidate: Option<Local>,
    next: Instant,
    remote: Option<Size>,
    window_reported: bool,
    surface: Option<String>,
    changed: bool,
    fallback: bool,
}

impl Profile {
    pub(super) fn new(session: &Session, input: &Value) -> Self {
        let surface = input["nativeSurfaceId"].as_str().map(str::to_owned);
        let remote = surface.as_deref().and_then(|id| {
            let streams = session.app.state::<crate::sunshine::Streams>();
            let parent = streams.sessions.lock().unwrap()
                .get(input["nativeParentSessionId"].as_str()?)?.clone();
            let view = parent.view.lock().unwrap();
            surface_size(view.adapter_surfaces.as_ref()?, id)
        });
        let mut profile = Self {
            local: None,
            candidate: None,
            next: Instant::now(),
            remote,
            window_reported: false,
            surface,
            changed: false,
            fallback: false,
        };
        profile.edit(session, &Value::Null, &input["config"]);
        profile
    }

    pub(super) fn edit(&mut self, session: &Session, previous: &Value, config: &Value) {
        if ["codec", "hardware", "hdr", "chroma444"].iter().any(|&key| previous[key] != config[key]) {
            self.fallback = false;
        }
        if follows_local(config) && (!follows_local(previous) || config["followRefresh"] != previous["followRefresh"]) {
            self.local = local_mode(session, config["followRefresh"] == true);
            self.candidate = None;
        }
    }

    pub(super) fn fallback(&mut self) {
        // Keep a decoder fallback sticky through automatic mode updates and
        // unrelated edits (e.g. volume), until the user edits video options.
        self.fallback = true;
    }

    pub(super) fn decoder_fallback(&self) -> bool {
        self.fallback
    }

    pub(super) fn inventory(&mut self, event: &Value) {
        // Once the bound window reports its size, a later inventory can
        // describe a different instance of the same application.
        if self.window_reported { return; }
        let size = match self.surface.as_deref() {
            Some(id) => surface_size(event, id),
            None => event["displays"].as_array()
                .and_then(|list| list.iter().find(|row| row["id"] == event["selected"]))
                .and_then(dimensions),
        };
        if size.is_some() && self.remote != size {
            self.remote = size;
            self.changed = true;
        }
    }

    pub(super) fn window_state(&mut self, state: &Value) {
        self.window_reported = true;
        if state["minimized"] == true || state["popup"] == true {
            return;
        }
        let size = dimensions(state);
        if size.is_some() && size != self.remote {
            self.remote = size;
            self.changed = true;
        }
    }

    fn observe(&mut self, current: Option<Local>) {
        // Ignore intermediate monitor crossings and missing modes during a
        // display reset. A stable physical change produces only one request.
        if current.is_none() || current == self.local
            || (self.local.is_some_and(|m| m.refresh.is_some())
                && current.is_some_and(|m| m.refresh.is_none()))
        {
            self.candidate = None;
        } else if current == self.candidate {
            self.local = current;
            self.candidate = None;
            self.changed = true;
        } else {
            self.candidate = current;
        }
    }

    pub(super) fn poll(&mut self, session: &Session, config: &Value) -> bool {
        let now = Instant::now();
        if now >= self.next && follows_local(config) {
            self.next = now + Duration::from_millis(500);
            let visible = session.view.lock().unwrap().layout.as_ref().is_some_and(|(_, l)| l.visible);
            if visible {
                self.observe(local_mode(session, config["followRefresh"] == true));
            }
        }
        std::mem::take(&mut self.changed)
    }

    pub(super) fn resolve(&self, config: &Value) -> Value {
        let mut out = config.clone();
        let size = match config["resolution"].as_str() {
            Some("local") => self.local.map(|m| m.size),
            Some("remote") => self.remote,
            _ => None,
        };
        let (w, h) = size.map(fit).or_else(|| dimensions(config)).unwrap_or((1920, 1080));
        let fps = if config["followRefresh"] == true {
            self.local.and_then(|m| m.refresh)
        } else {
            None
        }.unwrap_or_else(|| config["fps"].as_u64().unwrap_or(60) as u32).clamp(1, MAX_RATE);
        out["width"] = json!(w);
        out["height"] = json!(h);
        out["fps"] = json!(fps);
        if self.fallback {
            out["codec"] = json!("h264");
        }
        if cfg!(target_os = "macos") {
            out["channels"] = json!(2);
            if out["codec"] == "av1" {
                out["codec"] = json!("auto");
            }
        }
        if cfg!(target_os = "macos") || out["hardware"] == false || out["codec"] == "h264"
            || self.surface.as_deref().is_some_and(|id| !id.starts_with("display:"))
        {
            out["hdr"] = json!(false);
        }
        if self.fallback || cfg!(target_os = "macos") || out["hdr"] == true
            || w.max(h) > 1920 || w.min(h) > 1080 || fps > 60
        {
            out["chroma444"] = json!(false);
        }
        if config["autoBitrate"] == true {
            let quality = match config["quality"].as_str() {
                Some("smooth") => 0.65,
                Some("high") => 1.5,
                _ => 1.,
            };
            out["bitrate"] = json!(terndock_desktop_media::automatic_bitrate_mbps(
                w, h, fps, quality, out["chroma444"] == true,
            ));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> Profile {
        Profile {
            local: None, candidate: None, next: Instant::now(), remote: None,
            surface: None, changed: false, fallback: false, window_reported: false,
        }
    }

    #[test]
    fn invalid_edits_are_refused_before_the_workspace_controller() {
        let valid = json!({"width":8192,"height":4096,"fps":240,"bitrate":1000});
        assert!(validate(&valid).is_ok());
        for (key, bad) in [("height",4098),("width",8191),("fps",241),("bitrate",1001),("channels",3)] {
            let mut input = valid.clone();
            input[key] = json!(bad);
            assert!(validate(&input).is_err(), "{key}");
        }
        for (w,h) in [(65535,100),(8192,8192),(7680,4320),(1024,65535)] {
            let (width,height) = fit((w,h));
            assert!(validate(&json!({"width":width,"height":height,"fps":120,"bitrate":20})).is_ok());
        }
    }

    #[test]
    fn monitor_switch_is_debounced_and_resolves_before_bitrate() {
        let mut p = profile();
        let c = json!({"width":1920,"height":1080,"fps":60,"bitrate":20,
            "resolution":"local","followRefresh":true,"autoBitrate":true});
        let mode = Some(Local { size: (3840,2160), refresh: Some(360) });
        p.observe(mode);
        assert!(!p.changed);
        p.observe(None);
        p.observe(mode);
        assert!(!p.changed);
        p.observe(mode);
        let actual = p.resolve(&c);
        assert!(p.changed);
        assert_eq!(actual["fps"], 240);
        assert_eq!(actual["bitrate"], 160);
        assert_eq!(c["width"], 1920);
        p.changed = false;
        p.observe(mode);
        assert!(!p.changed);
    }

    #[test]
    fn own_remote_source_wins_over_a_siblings_or_the_decoded_frame() {
        let c = json!({"width":1920,"height":1080,"fps":60,"bitrate":55,"resolution":"remote"});
        let mut root = profile();
        let mut child = profile();
        child.surface = Some("display:7".into());
        for p in [&mut root, &mut child] {
            p.inventory(&json!({"displays":[{"id":"3","width":2560,"height":1440}],"selected":"3"}));
            p.inventory(&json!({"surfaces":[{"id":"display:7","width":3457,"height":1501}]}));
        }
        assert_eq!(root.resolve(&c)["width"], 2560);
        assert_eq!(child.resolve(&c)["width"], 3456);
        assert_eq!(child.resolve(&c)["bitrate"], 55);
        child.fallback();
        assert!(child.decoder_fallback());
        assert!(!root.decoder_fallback());
        assert_eq!(child.resolve(&c)["codec"], "h264");
        assert!(root.resolve(&c)["codec"].is_null());
        let mut app = profile();
        app.surface = Some("app:editor".into());
        app.window_state(&json!({"width":1600,"height":900}));
        app.window_state(&json!({"width":810,"height":400,"popup":true}));
        app.inventory(&json!({"surfaces":[{"id":"app:editor","kind":"app"},
            {"parentId":"app:editor","width":1920,"height":1080}]}));
        assert_eq!(app.resolve(&c)["width"], 1600);
    }
}
