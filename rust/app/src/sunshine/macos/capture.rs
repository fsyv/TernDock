//! Reject an unverified output before exposing video, sound or remote input.
use super::{DisplayTarget, Duration, Instant, LaunchOptions, Value, error, hosts};
use deskferry_sunshine::{
    DISPLAY_INVENTORY_CACHE, DisplayKind, DisplayTopology, PairedHost, VIRTUAL_SECONDARY_ID,
};

pub(super) enum Plan {
    Default,
    Named(String),
    Extension(Box<DisplayTopology>),
}

pub(super) fn prepare(
    host: &hosts::Prepared,
    cfg: &Value,
    options: &mut LaunchOptions,
    returning: Option<&str>,
) -> Result<Plan, String> {
    let requested = cfg["displayId"].as_str().unwrap_or_default();
    let pin = host.info.capture_output_id.as_deref();
    if pin.is_some_and(|id| !requested.is_empty() && id != requested) {
        return Err("固定采集实例不支持切换到该输出。".into());
    }
    let id = if requested.is_empty() {
        pin.or(returning)
    } else {
        Some(requested)
    };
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
            if virtuals.next().is_some() || !before.can_confirm_extension() {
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
            };
            if let Some(display) = captured {
                let primary = after
                    .active_displays()
                    .find(|d| d.primary && d.id != display.id && d.stable_id);
                if display.kind == DisplayKind::FoundationVirtual {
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
        Err("无法确认采集的是所选屏幕，已停止串流。".into())
    }
}
