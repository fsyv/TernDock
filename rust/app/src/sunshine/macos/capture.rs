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
    ResumeHeadless(String),
}

#[derive(Default)]
pub(super) struct Recovery {
    returning: Option<String>,
    pending_headless: Option<PendingHeadless>,
}

#[derive(Clone, Copy)]
enum PendingHeadless {
    Deferred,
    Started(u32),
}

impl Recovery {
    // A successful launch can precede the VDD readback. Retry only as a
    // resume of the very same app, never another launch or VDD creation.
    pub(super) fn resume_started(&mut self, app_id: u32) -> bool {
        if !matches!(self.pending_headless, Some(PendingHeadless::Deferred)) {
            return false;
        }
        self.pending_headless = Some(PendingHeadless::Started(app_id));
        true
    }

    pub(super) fn verified(&mut self, returning: Option<String>) {
        self.returning = returning;
        self.pending_headless = None;
    }

    fn headless_action(
        &self,
        eligible: bool,
        auto_reconnect: bool,
        current: Option<u32>,
    ) -> Result<HeadlessAction, String> {
        if let Some(pending) = self.pending_headless {
            if let PendingHeadless::Started(id) = pending
                && current != Some(id)
            {
                return Err("原应用已结束或切换，已停止自动恢复。".into());
            }
            if !eligible || !auto_reconnect {
                return Err("主机桌面或输出已改变，已停止恢复临时虚拟屏。".into());
            }
            return Ok(HeadlessAction::VerifyExisting);
        }
        Ok(if eligible && auto_reconnect {
            HeadlessAction::Probe
        } else {
            HeadlessAction::Skip
        })
    }
}

#[derive(Debug, PartialEq)]
enum HeadlessAction {
    Skip,
    Probe,
    VerifyExisting,
}

fn may_request_headless(id: Option<&str>, state: &str, current: Option<u32>, app_id: u32) -> bool {
    id.is_none()
        && match current {
            None => state.ends_with("_SERVER_FREE"),
            Some(app) => app == app_id && state.ends_with("_SERVER_BUSY"),
        }
}

pub(super) fn prepare(
    host: &hosts::Prepared,
    cfg: &Value,
    options: &mut LaunchOptions,
    recovery: &mut Recovery,
) -> Result<Plan, String> {
    let requested = cfg["displayId"].as_str().unwrap_or_default();
    let pin = host.info.capture_output_id.as_deref();
    if pin
        .is_some_and(|id| id == VIRTUAL_SECONDARY_ID || (!requested.is_empty() && id != requested))
    {
        return Err("固定采集实例不支持切换到该输出。".into());
    }
    let id = if requested.is_empty() {
        pin.or(recovery.returning.as_deref())
    } else {
        Some(requested)
    };
    let action = recovery.headless_action(
        may_request_headless(id, &host.info.state, host.info.current_app, host.app_id),
        cfg["autoReconnect"] == true,
        host.info.current_app,
    )?;
    // A deferred request can already have attached a VDD. Never repeat it
    // or fall through to an unverified default on a failed inventory read.
    if action == HeadlessAction::VerifyExisting {
        let layout = host.client.observe_display_layout().map_err(error)?;
        let target = layout
            .sole_virtual_output_id()
            .ok_or("无法确认临时虚拟屏是唯一活动屏幕，已停止自动恢复。")?;
        options.display = DisplayTarget::Named(target.to_owned());
        return Ok(Plan::ResumeHeadless(target.to_owned()));
    }
    // Stock Sunshine may not implement /displays or have a VDD driver.
    // Keep its ordinary default launch intact in either case.
    if action == HeadlessAction::Probe
        && let Ok(list) = host.client.displays()
        && let Some(before) = list.into_headless_layout()
        && before.can_use_virtual_without_physical_display()
    {
        // Foundation owns the temporary output. Use the configured mode even
        // for "follow remote" since there is no physical mode to follow yet.
        options.display = DisplayTarget::VirtualSecondary;
        recovery.pending_headless = Some(PendingHeadless::Deferred);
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
                Self::ResumeHeadless(id) => {
                    if after.sole_virtual_output_id() == Some(id.as_str())
                        && after.verified_capture(id).is_some()
                    {
                        return Ok(None);
                    }
                    None
                }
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
        if matches!(self, Self::Headless(_) | Self::ResumeHeadless(_)) {
            return Err("未能确认主机正在采集临时虚拟屏。请检查基地版虚拟显示器驱动、控制台登录状态和 RDP 连接。".into());
        }
        Err("无法确认采集的是所选屏幕，已停止串流。".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_headless_retry_cannot_recreate_or_silently_use_default() {
        use HeadlessAction::*;
        let mut state = Recovery::default();
        assert_eq!(state.headless_action(true, false, None).unwrap(), Skip);
        assert_eq!(state.headless_action(false, true, None).unwrap(), Skip);
        assert_eq!(state.headless_action(true, true, None).unwrap(), Probe);
        state.pending_headless = Some(PendingHeadless::Deferred);
        assert_eq!(
            state.headless_action(true, true, None).unwrap(),
            VerifyExisting
        );
        assert!(state.headless_action(false, true, None).is_err());
        assert!(state.headless_action(true, false, None).is_err());
        state.verified(None);
        assert_eq!(state.headless_action(true, true, None).unwrap(), Probe);
    }

    #[test]
    fn macos_unconfirmed_launch_can_only_resume_the_same_running_app_once() {
        let mut state = Recovery::default();
        assert!(!state.resume_started(7));
        state.pending_headless = Some(PendingHeadless::Deferred);
        assert!(state.resume_started(7));
        assert!(!state.resume_started(7));
        assert!(state.headless_action(true, true, None).is_err());
        assert!(state.headless_action(true, true, Some(8)).is_err());
        assert!(state.headless_action(false, true, Some(7)).is_err());
        assert!(state.headless_action(true, false, Some(7)).is_err());
        assert_eq!(
            state.headless_action(true, true, Some(7)).unwrap(),
            HeadlessAction::VerifyExisting
        );
        state.verified(None);
        assert!(!state.resume_started(7));
    }

    #[test]
    fn macos_headless_requires_default_output_and_matching_application() {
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
