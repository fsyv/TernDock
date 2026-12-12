//! Reject an unverified output before exposing video, sound or remote input.
use super::{DisplayTarget, Duration, Instant, LaunchOptions, Value, error, hosts};
use deskferry_sunshine::{
    DISPLAY_INVENTORY_CACHE, DisplayKind, DisplayTopology, PairedHost, VIRTUAL_SECONDARY_ID,
};

pub(super) enum Plan {
    Default,
    Named(String),
    Extension(Box<DisplayTopology>),
    Headless(Box<DisplayTopology>),
}

fn may_request_headless(id: Option<&str>, state: &str, current: Option<u32>, desktop: u32) -> bool {
    id.is_none()
        && match current {
            None => state.ends_with("_SERVER_FREE"),
            Some(app) => app == desktop && state.ends_with("_SERVER_BUSY"),
        }
}

pub(super) fn prepare(
    host: &hosts::Prepared,
    cfg: &Value,
    options: &mut LaunchOptions,
    returning: Option<&str>,
) -> Result<Plan, String> {
    let requested = cfg["displayId"].as_str().unwrap_or_default();
    let pin = host.info.capture_output_id.as_deref();
    if pin
        .is_some_and(|id| id == VIRTUAL_SECONDARY_ID || (!requested.is_empty() && id != requested))
    {
        return Err("固定采集实例不支持切换到该输出。".into());
    }
    let id = if requested.is_empty() {
        pin.or(returning)
    } else {
        Some(requested)
    };
    // Stock Sunshine may not implement /displays. Keep its default launch
    // intact. Never infer an empty inventory from a transport or parse error.
    if may_request_headless(id, &host.info.state, host.info.current_app, host.desktop)
        && let Ok(list) = host.client.displays()
        && let Some(before) = list.into_headless_layout()
    {
        before.check_virtual_secondary().map_err(error)?;
        // Foundation owns the temporary output. Use the configured mode even
        // for "follow remote" since there is no physical mode to follow yet.
        options.display = DisplayTarget::VirtualSecondary;
        return Ok(Plan::Headless(Box::new(before)));
    }
    if id.is_none() && cfg["resolution"] != "remote" {
        return Ok(Plan::Default);
    }
    let before = host.client.observe_display_layout().map_err(error)?;
    let mut target = id;
    if id == Some(VIRTUAL_SECONDARY_ID) {
        let mut virtuals = before
            .active_displays()
            .filter(|d| d.kind == DisplayKind::FoundationVirtual);
        if let Some(existing) = virtuals.next() {
            if virtuals.next().is_some()
                || (!before.can_confirm_extension() && !before.has_only_stable_virtual_display())
            {
                return Err("无法唯一确认可复用的虚拟副屏。".into());
            }
            target = Some(&existing.id);
        }
    }
    let plan = match target {
        None => Plan::Default,
        Some(VIRTUAL_SECONDARY_ID) => {
            before.check_virtual_secondary().map_err(error)?;
            options.display = DisplayTarget::VirtualSecondary;
            Plan::Extension(Box::new(before.clone()))
        }
        Some(id) => {
            if before.inventory.active_stable_display(id).is_none() {
                return Err("选择的屏幕已断开或缺少稳定标识。".into());
            }
            options.display = DisplayTarget::Named(id.to_owned());
            Plan::Named(id.to_owned())
        }
    };
    if cfg["resolution"] == "remote" {
        let selected = match &plan {
            Plan::Named(id) => before.inventory.active_stable_display(id),
            _ => before.active_displays().find(|d| d.primary),
        };
        let (width, height) = selected
            .and_then(|d| d.width.zip(d.height))
            .filter(|(w, h)| (320..=8192).contains(w) && (200..=8192).contains(h))
            .ok_or("无法确认远端分辨率，请选择固定分辨率。")?;
        options.width = width;
        options.height = height;
    }
    Ok(plan)
}

impl Plan {
    pub(super) fn verify(
        &self,
        client: &PairedHost,
        cancelled: impl Fn() -> bool,
    ) -> Result<Option<String>, String> {
        if matches!(self, Self::Default) {
            return Ok(None);
        }
        let deadline = Instant::now() + DISPLAY_INVENTORY_CACHE + Duration::from_millis(500);
        while !cancelled() {
            let after = client.observe_topology().map_err(error)?;
            let captured = match self {
                Self::Default => unreachable!(),
                Self::Named(id) => after.verified_capture(id),
                Self::Extension(before) => after.verified_virtual_secondary(before).ok(),
                Self::Headless(before) => {
                    // The cached inventory may predate VDD creation. In that
                    // case require two matching live primary VDD readbacks.
                    if client.confirm_headless_capture(&after)
                        || after.verified_virtual_secondary(before).is_ok()
                    {
                        return Ok(None);
                    }
                    None
                }
            };
            if let Some(display) = captured {
                let primary = after
                    .active_displays()
                    .find(|d| d.primary && d.id != display.id && d.stable_id);
                if display.kind == DisplayKind::FoundationVirtual {
                    if display.primary && after.has_only_stable_virtual_display() {
                        return Ok(None);
                    }
                    return primary
                        .map(|d| Some(d.id.clone()))
                        .ok_or_else(|| "虚拟副屏连接缺少可验证的主屏。".into());
                }
                return Ok(None);
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(350));
        }
        if matches!(self, Self::Headless(_)) {
            return Err("未能确认主机正在采集临时虚拟屏。请检查基地版虚拟显示器驱动、控制台登录状态和 RDP 连接。".into());
        }
        Err("无法确认采集的是所选屏幕，已停止串流。".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_headless_requires_default_output_and_consistent_desktop_state() {
        let free = "SUNSHINE_SERVER_FREE";
        let busy = "SUNSHINE_SERVER_BUSY";
        assert!(may_request_headless(None, free, None, 1));
        assert!(may_request_headless(None, busy, Some(1), 1));
        assert!(!may_request_headless(None, busy, Some(2), 1));
        assert!(!may_request_headless(None, busy, None, 1));
        assert!(!may_request_headless(None, free, Some(1), 1));
        assert!(!may_request_headless(None, "unknown", None, 1));
        for selected in ["pinned", "returning", VIRTUAL_SECONDARY_ID] {
            assert!(!may_request_headless(Some(selected), free, None, 1));
        }
    }
}
