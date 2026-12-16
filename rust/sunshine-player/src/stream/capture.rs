//! Select and verify outputs on the connection worker. Only a verified
//! capture can reach the renderer, audio device, clipboard and input path.
use super::*;
use deskferry_sunshine::{
    DISPLAY_INVENTORY_CACHE, DisplayKind, DisplayList, DisplayTopology, PairedHost,
    VIRTUAL_SECONDARY_ID,
};

pub(crate) struct VerifiedDisplay {
    inventory: DisplayList,
    captured_id: String,
    return_display: Option<String>,
}

impl Recovery {
    pub(super) fn show_displays(&mut self, list: Option<DisplayList>, current: Option<String>) {
        self.displays.clear();
        let mut vdd_state = None;
        if let Some(list) = list {
            vdd_state = list.vdd.map(|status| status.state);
            self.displays = list
                .displays
                .into_iter()
                .filter(|d| {
                    d.activity == DisplayActivity::Active
                        && self.fixed_display.as_ref().is_none_or(|id| id == &d.id)
                })
                .collect();
        }
        let inventory = self
            .displays
            .iter()
            .map(|d| {
                json!({
                    "id": d.id, "name": d.label(), "width": d.width, "height": d.height,
                    "primary": d.primary, "active": true, "isVirtual": d.kind == DisplayKind::FoundationVirtual
                })
            })
            .collect::<Vec<_>>();
        emit(json!({
            "type": "displays", "displays": inventory, "vddState": vdd_state,
            "captureOutputId": self.fixed_display,
            "currentDisplayId": current,
        }));
    }

    pub(crate) fn display_verified(&mut self, display: VerifiedDisplay) {
        // A default capture does not normally produce a VerifiedDisplay. The
        // exception is the temporary managed target negotiated on a retry.
        if self.options.display == DisplayTarget::Default {
            self.display_state.temporary_virtual = true;
            self.options.display = DisplayTarget::VirtualSecondary;
            status("已确认主机使用临时虚拟屏幕，本次连接不更改保存的屏幕设置。");
        } else if self.options.display != DisplayTarget::VirtualSecondary {
            self.display_state.temporary_virtual = false;
        }
        self.display_state.return_display = display.return_display;
        self.display_state.single_virtual = self.options.display == DisplayTarget::VirtualSecondary
            && self.display_state.return_display.is_none()
            && display.inventory.active_stable_display(&display.captured_id)
                .is_some_and(|d| d.primary && d.kind == DisplayKind::FoundationVirtual)
            && display.inventory.displays.iter().filter(|d| d.activity == DisplayActivity::Active).count() == 1;
        self.show_displays(Some(display.inventory), Some(display.captured_id));
    }
}

pub(super) fn select_display<'a>(
    requested: &str,
    pin: Option<&str>,
    return_display: Option<&str>,
    displays: &'a [Display],
) -> Result<(DisplayTarget, Option<&'a Display>), String> {
    if pin
        .is_some_and(|id| id == VIRTUAL_SECONDARY_ID || (!requested.is_empty() && id != requested))
    {
        return Err("该基地版实例固定采集一块屏幕，无法切换输出。".into());
    }
    let primary = displays
        .iter()
        .find(|d| d.primary)
        .or_else(|| displays.first());
    if requested == VIRTUAL_SECONDARY_ID {
        // For a new VDD, "follow host" starts from the existing desktop size.
        let existing = displays
            .iter()
            .find(|d| d.kind == DisplayKind::FoundationVirtual);
        return Ok((DisplayTarget::VirtualSecondary, existing.or(primary)));
    }
    // Leaving a managed display must explicitly select the original primary
    // once. A bare Resume can keep streaming the VDD. Never use global /cancel:
    // Foundation owns VDD lifetime and may be serving another client.
    let id = if requested.is_empty() {
        pin.or(return_display)
    } else {
        Some(requested)
    };
    let Some(id) = id else {
        return Ok((DisplayTarget::Default, primary));
    };
    let selected = displays.iter().find(|d| d.id == id);
    // The panel can discover new monitors after the player has started. The
    // worker checks the live inventory before it sends a named launch.
    if selected.is_none() && (requested.is_empty() || id.trim() != id || id.len() > 1024) {
        return Err("选择的远程屏幕不可用，请检查主机当前显示布局。".into());
    }
    Ok((DisplayTarget::Named(id.to_owned()), selected))
}

pub(super) enum CapturePlan {
    Automatic,
    Existing(String),
    ExistingVirtual(String),
    Managed {
        before: DisplayTopology,
        automatic: bool,
        restoring_single: bool,
    },
}

fn active_virtual<'a>(
    displays: impl Iterator<Item = &'a Display>,
) -> Result<Option<&'a Display>, &'static str> {
    let mut virtuals = displays.filter(|d| d.kind == DisplayKind::FoundationVirtual);
    let Some(display) = virtuals.next() else {
        return Ok(None);
    };
    if virtuals.next().is_some()
        || !display.stable_id
        || display.system_name.is_empty()
        || display.id.is_empty()
    {
        return Err("暂时无法确认唯一的活动虚拟屏幕。");
    }
    Ok(Some(display))
}

impl CapturePlan {
    pub(super) fn prepare(
        recovery: &Recovery,
        options: &mut LaunchOptions,
    ) -> Result<Self, OpenError> {
        match &recovery.options.display {
            DisplayTarget::Default => Ok(Self::Automatic),
            DisplayTarget::Named(id) => {
                let inventory = recovery
                    .client
                    .displays()
                    .map_err(|err| OpenError::Retry(err.to_string()))?;
                if inventory.active_stable_display(id).is_none() {
                    return Err(OpenError::Unavailable(
                        "目标屏幕已断开或未启用，请刷新主机显示器列表。".into(),
                    ));
                }
                Ok(Self::Existing(id.clone()))
            }
            DisplayTarget::VirtualSecondary => {
                status("正在检查主机虚拟显示器和原有屏幕…");
                let before = recovery
                    .client
                    .observe_display_layout()
                    .map_err(|err| OpenError::Retry(err.to_string()))?;
                // The prior service may still own a live VDD. Reuse it by
                // stable ID rather than asking the restarted service to
                // attach a second one. Never redirect this request to Default.
                if let Some(display) = active_virtual(before.active_displays())
                        .map_err(|reason| OpenError::Retry(reason.into()))?
                {
                    if before
                        .inventory
                        .active_stable_display(&display.id)
                        .is_none()
                    {
                        return Err(OpenError::Retry("主机显示器列表尚未更新。".into()));
                    }
                    crate::recovery_log::record("virtual-reuse");
                    status("正在连接主机已启用的虚拟屏幕…");
                    options.display = DisplayTarget::Named(display.id.clone());
                    return Ok(Self::ExistingVirtual(display.id.clone()));
                }
                before.check_virtual_secondary().map_err(|err| {
                    if recovery.is_resuming() {
                        OpenError::Retry(err.to_string())
                    } else {
                        OpenError::Display(err.to_string())
                    }
                })?;
                crate::recovery_log::record(if resume::may_create_virtual(&before) {
                    "virtual-headless"
                } else {
                    "virtual-with-display"
                });
                Ok(Self::Managed {
                    before,
                    automatic: false,
                    restoring_single: recovery.restoring_single_virtual(),
                })
            }
            DisplayTarget::VirtualActive => {
                Err(OpenError::Display("请通过虚拟屏选项选择远端屏幕。".into()))
            }
            DisplayTarget::SuperScreen | DisplayTarget::Only(_) => {
                Err(OpenError::Display("不支持关闭主机的其他显示器。".into()))
            }
        }
    }

    pub(super) fn needs_verification(&self) -> bool {
        !matches!(self, Self::Automatic)
    }

    fn confirm(&self, after: DisplayTopology) -> Result<VerifiedDisplay, String> {
        let captured = match self {
            Self::Existing(id) => after
                .verified_capture(id)
                .ok_or("未能确认采集的是所选屏幕。请检查活动显示器及其他串流会话。")?,
            Self::ExistingVirtual(id) => {
                let selected = active_virtual(after.active_displays())?
                    .filter(|display| &display.id == id)
                    .ok_or("原有虚拟屏幕已发生变化。")?;
                after
                    .verified_capture(&selected.id)
                    .filter(|_| after.can_confirm_extension())
                    .ok_or("尚未确认基地版正在采集原有的虚拟屏幕。")?
            }
            // After RDP releases the console its transient display can vanish.
            // Only a reconnect of an already verified, single virtual desktop
            // may retain that layout. Creating an extension still requires proof
            // that the primary and all other outputs survived.
            Self::Managed { restoring_single: true, .. } if after.has_only_stable_virtual_display() => {
                let output = after.current.as_ref()
                    .and_then(|current| after.verified_capture(&current.id))
                    .ok_or("尚未确认采集的是恢复后的虚拟屏。")?;
                crate::recovery_log::record("virtual-solo-restored");
                output
            }
            Self::Managed { before, .. } => after
                .verified_virtual_secondary(before)
                .map_err(|err| err.to_string())?,
            Self::Automatic => unreachable!(),
        };
        let return_display = (captured.kind == DisplayKind::FoundationVirtual)
            .then(|| {
                after
                    .active_displays()
                    .find(|d| d.primary && d.id != captured.id)
            })
            .flatten()
            .map(|d| d.id.clone());
        Ok(VerifiedDisplay {
            captured_id: captured.id.clone(),
            inventory: after.inventory,
            return_display,
        })
    }

    pub(super) fn verify(
        &self,
        client: &PairedHost,
        cancel: &AtomicBool,
        terminated: &AtomicBool,
    ) -> Result<VerifiedDisplay, OpenError> {
        status("正在确认桌面画面…");
        // The first video callback and the host's capture metadata may race.
        // Give stale /displays one full cache expiry without blocking the HWND.
        let deadline = Instant::now() + DISPLAY_INVENTORY_CACHE + Duration::from_millis(400);
        let mut backoff = Duration::from_millis(200);
        let interrupted = || cancel.load(Ordering::Acquire) || terminated.load(Ordering::Acquire);
        loop {
            if interrupted() {
                return Err(OpenError::Retry("串流已中断。".into()));
            }
            let result = client
                .observe_topology()
                .map_err(|err| OpenError::Display(err.to_string()))
                .and_then(|after| {
                    if let Self::Managed { before, .. } = self
                        && resume::may_create_virtual(before)
                        && !interrupted()
                        && let Some(current) = &after.current
                        && client.confirm_headless_capture(&after)
                    {
                        crate::recovery_log::record("live-display-confirmed");
                        return Ok(VerifiedDisplay {
                            captured_id: current.id.clone(),
                            inventory: after.inventory,
                            return_display: None,
                        });
                    }
                    self.confirm(after).map_err(|err| match self {
                        Self::Managed {
                            before,
                            automatic: true,
                            ..
                        } if before.can_use_virtual_without_physical_display() => {
                            OpenError::UnconfirmedAutomaticCapture(err)
                        }
                        Self::Managed { automatic: false, .. } => {
                            OpenError::UnconfirmedVirtualCapture(err)
                        }
                        _ => OpenError::Display(err),
                    })
                });
            if interrupted() {
                return Err(OpenError::Retry("串流已中断。".into()));
            }
            if result.is_ok() || Instant::now() >= deadline {
                return result;
            }
            let next = deadline.min(Instant::now() + backoff);
            while !interrupted() && Instant::now() < next {
                std::thread::sleep(Duration::from_millis(50));
            }
            backoff *= 2;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display(id: &str, primary: bool, kind: DisplayKind) -> Display {
        Display {
            id: id.into(),
            name: id.into(),
            system_name: id.into(),
            index: u32::from(!primary),
            kind,
            activity: DisplayActivity::Active,
            stable_id: true,
            primary,
            width: Some(if primary { 2560 } else { 1920 }),
            height: Some(if primary { 1440 } else { 1080 }),
            scale_percent: None,
            recommended_scale_percent: None,
            supported_scales: Vec::new(),
            scale_set_supported: false,
        }
    }

    #[test]
    fn recovery_only_reuses_a_unique_stable_virtual_output() {
        let host = display("desktop", true, DisplayKind::Unclassified);
        let vdd = display("current-vdd", false, DisplayKind::FoundationVirtual);
        assert!(active_virtual([&host].into_iter()).unwrap().is_none());
        assert_eq!(
            active_virtual([&host, &vdd].into_iter())
                .unwrap()
                .unwrap()
                .id,
            "current-vdd"
        );
        assert_eq!(
            active_virtual([&vdd].into_iter()).unwrap().unwrap().id,
            "current-vdd"
        );
        let other = display("new-vdd", false, DisplayKind::FoundationVirtual);
        assert!(active_virtual([&vdd, &other].into_iter()).is_err());
        let mut transient = vdd;
        transient.stable_id = false;
        assert!(active_virtual([&transient].into_iter()).is_err());
    }

    #[test]
    fn display_selector_preserves_primary_and_returns_to_it_after_managed_capture() {
        let mut displays = vec![display("desktop", true, DisplayKind::Unclassified)];
        let (target, source) = select_display(VIRTUAL_SECONDARY_ID, None, None, &displays).unwrap();
        assert_eq!(target, DisplayTarget::VirtualSecondary);
        assert_eq!(source.unwrap().width, Some(2560));
        displays.push(display("vdd", false, DisplayKind::FoundationVirtual));
        let (_, source) = select_display(VIRTUAL_SECONDARY_ID, None, None, &displays).unwrap();
        assert_eq!(source.unwrap().width, Some(1920));
        let (target, _) = select_display("", None, Some("desktop"), &displays).unwrap();
        assert_eq!(target, DisplayTarget::Named("desktop".into()));
        let (target, _) = select_display("vdd", None, None, &displays).unwrap();
        assert_eq!(target, DisplayTarget::Named("vdd".into()));
        let (new, cached) = select_display("hotplug", None, None, &displays).unwrap();
        assert_eq!(new, DisplayTarget::Named("hotplug".into()));
        assert!(cached.is_none());
        assert_eq!(
            select_display("", None, None, &[]).unwrap().0,
            DisplayTarget::Default
        );
    }

    #[test]
    fn display_selector_never_overrides_the_service_pin() {
        let displays = [display("fixed", false, DisplayKind::Unclassified)];
        for requested in ["", "fixed"] {
            let (target, _) = select_display(requested, Some("fixed"), None, &displays).unwrap();
            assert_eq!(target, DisplayTarget::Named("fixed".into()));
        }
        for requested in ["desktop", VIRTUAL_SECONDARY_ID] {
            assert!(select_display(requested, Some("fixed"), None, &displays).is_err());
        }
        assert!(select_display("", Some("fixed"), None, &[]).is_err());
    }
}
