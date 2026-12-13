// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::BTreeSet;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{
    CapturedDisplay, Display, DisplayList, DisplayTarget, Error, PairedHost, REQUEST_TIMEOUT,
    Result,
};

/// Foundation's cached /displays inventory can lag topology changes for this long.
pub const DISPLAY_INVENTORY_CACHE: Duration = Duration::from_secs(3);
/// Local profile selector. Never send this as a host device ID.
pub const VIRTUAL_SECONDARY_ID: &str = "@vdd:secondary";
const MAX_INVENTORY_DISPLAYS: usize = 24;
const DISPLAY_SCALE_PATH: &str = "display-scale";

/// Two windows on a stock Sunshine endpoint share a capture source. Only open a
/// second independent desktop when both authenticated services pin distinct
/// outputs on the same Windows desktop. Peer discovery alone is not proof.
pub fn verify_independent_outputs(
    primary: &PairedHost,
    peer: &PairedHost,
) -> Result<(Display, Display)> {
    if primary.id == peer.id
        || primary.endpoint.path("/") == peer.endpoint.path("/")
        || !primary.transport.distinct_server_pin(&peer.transport)
    {
        return Err(Error::Launch(
            "请使用两个分别配对、证书独立的固定采集实例。",
        ));
    }
    let first = primary.info()?;
    let second = peer.info()?;
    if !first.paired || !second.paired || first.id.eq_ignore_ascii_case(&second.id) {
        return Err(Error::Launch(
            "两路串流必须连接不同的已配对 Sunshine 实例。",
        ));
    }
    let (Some(a), Some(b)) = (first.capture_output_id, second.capture_output_id) else {
        return Err(Error::Launch(
            "两个实例都需要支持固定采集输出，普通基地版单实例无法独立串流多屏。",
        ));
    };
    independent_pair(&primary.displays()?, &peer.displays()?, &a, &b)
}

fn independent_pair(
    first: &DisplayList,
    second: &DisplayList,
    a: &str,
    b: &str,
) -> Result<(Display, Display)> {
    let (Some(left), Some(right), Some(left_again), Some(right_again)) = (
        first.active_stable_display(a),
        first.active_stable_display(b),
        second.active_stable_display(a),
        second.active_stable_display(b),
    ) else {
        return Err(Error::Launch(
            "两端未同时识别到相同的两块活动屏幕，请检查固定输出和扩展桌面。",
        ));
    };
    if a.eq_ignore_ascii_case(b)
        || left.system_name.eq_ignore_ascii_case(&right.system_name)
        || !left
            .system_name
            .eq_ignore_ascii_case(&left_again.system_name)
        || !right
            .system_name
            .eq_ignore_ascii_case(&right_again.system_name)
    {
        return Err(Error::Launch(
            "两路输出相同、处于复制模式或主机显示布局已改变。请使用扩展模式。",
        ));
    }
    Ok((left.clone(), right_again.clone()))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DisplayActivity {
    Active,
    Inactive,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DisplayKind {
    FoundationVirtual,
    /// Foundation does not report the connection type of other monitors.
    Unclassified,
}

impl DisplayKind {
    pub fn from_host_name(name: &str) -> Self {
        // Foundation's own monitor friendly name, from src/globals.cpp.
        if name.eq_ignore_ascii_case("Zako HDR") {
            Self::FoundationVirtual
        } else {
            Self::Unclassified
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct DisplayScaleChange {
    pub device_id: String,
    pub display_name: String,
    pub previous_scale_percent: Option<u32>,
    pub current_scale_percent: Option<u32>,
    #[serde(rename = "supported_scale_percents")]
    pub supported_scales: Vec<u32>,
    pub restart_required: bool,
    /// Foundation observed the requested scale in its immediate Windows readback.
    pub effective_immediately: bool,
}

#[derive(Deserialize)]
struct DisplayScaleResponse {
    status_code: u32,
    #[serde(default)]
    status_message: String,
    success: bool,
    #[serde(flatten)]
    change: DisplayScaleChange,
}

#[derive(Serialize)]
struct DisplayScaleRequest<'a> {
    device_id: &'a str,
    scale_percent: u32,
}

impl DisplayScaleRequest<'_> {
    fn body(&self) -> Result<Vec<u8>> {
        if self.device_id.trim().is_empty() {
            return Err(Error::Launch("调整主机缩放需要固定的显示器标识"));
        }
        if self.scale_percent == 0 || i32::try_from(self.scale_percent).is_err() {
            return Err(Error::Launch("主机缩放百分比超出接口范围"));
        }
        serde_json::to_vec(self).map_err(|_| Error::Response(DISPLAY_SCALE_PATH))
    }

    fn parse_response(&self, bytes: &[u8]) -> Result<DisplayScaleChange> {
        let response: DisplayScaleResponse =
            serde_json::from_slice(bytes).map_err(|_| Error::Response(DISPLAY_SCALE_PATH))?;
        if response.status_code != 200 || !response.success {
            return Err(Error::Host {
                stage: DISPLAY_SCALE_PATH,
                status: response.status_code,
                message: response.status_message,
            });
        }
        let change = response.change;
        if change.device_id != self.device_id {
            return Err(Error::Response("缩放响应中的显示器标识与请求不符"));
        }
        if !change.supported_scales.contains(&self.scale_percent) {
            return Err(Error::Response("主机未确认显示器支持所请求的缩放"));
        }
        let scale_matches = change.current_scale_percent == Some(self.scale_percent);
        if change.effective_immediately != scale_matches
            || change.restart_required == change.effective_immediately
        {
            return Err(Error::Response("主机缩放读回与返回的生效状态不符"));
        }
        Ok(change)
    }
}

#[derive(Clone, Debug)]
pub struct DisplayTopology {
    pub inventory: DisplayList,
    /// The first active video session authenticated by this client's certificate.
    pub current: Option<CapturedDisplay>,
    readback_consistent: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DisplayTransition {
    /// The active set and captured target agree with the requested transition.
    Confirmed,
    Pending(&'static str),
    Ambiguous(&'static str),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DisplayTransitionReport {
    pub state: DisplayTransition,
    /// Whether the DPI percentages of all previously active displays matched.
    pub scale_verified: bool,
    /// Whether the response proved the previous coordinates and native modes.
    /// The current Foundation /displays endpoint does not provide coordinates.
    pub exact_layout_verified: bool,
}

impl DisplayTransitionReport {
    fn pending(reason: &'static str) -> Self {
        Self::new(DisplayTransition::Pending(reason), false)
    }

    fn ambiguous(reason: &'static str) -> Self {
        Self::new(DisplayTransition::Ambiguous(reason), false)
    }

    fn new(state: DisplayTransition, scale_verified: bool) -> Self {
        Self {
            state,
            scale_verified,
            exact_layout_verified: false,
        }
    }
}

enum ActiveProbe {
    Active(CapturedDisplay),
    NotActive,
    Unknown,
}

impl PairedHost {
    /// Request a Windows DPI change for the given active display's stable device ID.
    /// A remote acceptance can precede the actual DPI change. Check the returned
    /// readback and `effective_immediately` before reporting that the change applied.
    pub fn set_display_scale(
        &self,
        device_id: &str,
        scale_percent: u32,
    ) -> Result<DisplayScaleChange> {
        let request = DisplayScaleRequest {
            device_id,
            scale_percent,
        };
        let reply = self.transport.post_json(
            &self.endpoint,
            DISPLAY_SCALE_PATH,
            &self.id,
            request.body()?,
            REQUEST_TIMEOUT,
        )?;
        request.parse_response(&reply)
    }

    /// Read display inventory and independently query current Windows display
    /// paths. Call this on a worker. A stale inventory or unavailable CCD query
    /// cannot confirm a topology transition.
    pub fn observe_topology(&self) -> Result<DisplayTopology> {
        Ok(self.observe_displays(self.displays()?, true))
    }

    /// Read Windows display paths while this instance may have no active video session.
    pub fn observe_display_layout(&self) -> Result<DisplayTopology> {
        Ok(self.observe_displays(self.displays()?, false))
    }

    /// Shorten only the initial read of /displays during a service handoff.
    /// Follow-up checks of individual live display paths keep their own limits.
    pub fn probe_display_layout(&self, inventory_timeout: Duration) -> Result<DisplayTopology> {
        Ok(self.observe_displays(self.displays_with_timeout(inventory_timeout)?, false))
    }

    /// Immediately after a headless launch, /displays can still contain the
    /// pre-launch empty list. Check two live Windows paths instead. This only
    /// confirms this stream, never an extension or a switchable inventory.
    pub fn confirm_headless_capture(&self, after: &DisplayTopology) -> bool {
        after.live_virtual_matches(|id| self.probe_display(id))
    }

    fn observe_displays(&self, inventory: DisplayList, include_current: bool) -> DisplayTopology {
        let probes_allowed =
            !inventory.displays.is_empty() && inventory.displays.len() <= MAX_INVENTORY_DISPLAYS;
        let (current, probes) = std::thread::scope(|scope| {
            let current = include_current.then(|| scope.spawn(|| self.current_display().ok()));
            let tasks: Vec<_> = inventory
                .displays
                .iter()
                .map(|display| {
                    let id = &display.id;
                    (probes_allowed && display.stable_id)
                        .then(|| scope.spawn(move || self.probe_display(id)))
                })
                .collect();
            let probes = tasks
                .into_iter()
                .map(|task| {
                    task.and_then(|task| task.join().ok())
                        .unwrap_or(ActiveProbe::Unknown)
                })
                .collect();
            (current.and_then(|task| task.join().ok().flatten()), probes)
        });
        DisplayTopology::reconcile(inventory, current, probes)
    }

    fn probe_display(&self, id: &str) -> ActiveProbe {
        match self.get(
            "display-scale-options",
            &[("device_id", id)],
            Duration::from_secs(4),
        ) {
            Ok(body) => match CapturedDisplay::parse(&body) {
                Ok(display) if display.id == id => ActiveProbe::Active(display),
                _ => ActiveProbe::Unknown,
            },
            Err(Error::Host { status: 404, .. }) => ActiveProbe::NotActive,
            Err(_) => ActiveProbe::Unknown,
        }
    }
}

impl DisplayList {
    /// Only a complete, empty inventory has no paths left to probe. Do not
    /// interpret filtered, stale-count or inactive entries as a headless host.
    pub fn into_headless_layout(self) -> Option<DisplayTopology> {
        (self.inventory_complete && self.displays.is_empty())
            .then(|| DisplayTopology::reconcile(self, None, vec![]))
    }
}

impl DisplayTopology {
    fn live_virtual_matches(&self, probe: impl FnOnce(&str) -> ActiveProbe) -> bool {
        let Some(captured) = &self.current else {
            return false;
        };
        let is_virtual = |display: &CapturedDisplay| {
            display.primary == Some(true)
                && !display.id.trim().is_empty()
                && !display.system_name.trim().is_empty()
                && !display.id.eq_ignore_ascii_case(&display.system_name)
                && DisplayKind::from_host_name(&display.name) == DisplayKind::FoundationVirtual
        };
        self.inventory.inventory_complete
            && self.inventory.displays.is_empty()
            && self
                .inventory
                .vdd
                .as_ref()
                .is_some_and(crate::VddStatus::is_ready)
            && is_virtual(captured)
            && matches!(probe(&captured.id), ActiveProbe::Active(checked)
                if is_virtual(&checked)
                    && checked.id == captured.id
                    && checked.system_name.eq_ignore_ascii_case(&captured.system_name))
    }

    /// Automatic fallback is restricted to a headless host or its sole active
    /// Zako display. Unknown/inconsistent paths never count as headless.
    pub fn can_use_virtual_without_physical_display(&self) -> bool {
        self.check_virtual_secondary().is_ok()
            && self
                .active_displays()
                .all(|d| d.kind == DisplayKind::FoundationVirtual)
    }

    /// A default Resume after VDD negotiation is safe only if Windows
    /// reports exactly one stable active output and it is the Zako screen.
    /// This does not prove which screen a previous connection was capturing.
    pub fn has_only_stable_virtual_display(&self) -> bool {
        self.sole_virtual_output_id().is_some()
    }

    /// A stable resume target. Call verified_capture after opening the stream.
    pub fn sole_virtual_output_id(&self) -> Option<&str> {
        let id = self.active_displays().next()?.id.as_str();
        (self.can_use_virtual_without_physical_display() && self.confirms_exclusive_output(id))
            .then_some(id)
    }

    /// Re-read before each negotiation, including Resume. In particular, do not
    /// turn an existing mirrored layout into an extended desktop by accident.
    pub fn check_virtual_secondary(&self) -> Result<()> {
        match self.inventory.vdd.as_ref().map(|vdd| vdd.state.as_str()) {
            Some("ready") => {}
            Some("driver_missing") => {
                return Err(Error::Launch(
                    "请先在基地版 Sunshine 中安装虚拟显示器驱动。",
                ));
            }
            Some("driver_unreachable") => {
                return Err(Error::Launch(
                    "主机虚拟显示器驱动不可用，请先在 Sunshine 中修复驱动。",
                ));
            }
            _ => return Err(Error::Launch("主机没有报告可用的虚拟显示器功能。")),
        }
        if self.inventory.inventory_complete && self.inventory.displays.is_empty() {
            return Ok(()); // Headless host.
        }
        if !self.has_independent_active_paths() {
            return Err(Error::Launch(
                "无法确认主机当前显示布局。请检查扩展模式，解锁主机后重试。",
            ));
        }
        if self
            .active_displays()
            .any(|d| d.kind == DisplayKind::FoundationVirtual && d.primary)
            && self.active_displays().count() > 1
        {
            return Err(Error::Launch(
                "虚拟屏已是主屏。请直接选择该屏，避免更改主机主屏。",
            ));
        }
        Ok(())
    }

    /// Confirm the VDD is actually captured and the original non-VDD paths
    /// remain active. Windows may renumber sources when the driver attaches.
    pub fn verified_virtual_secondary(&self, before: &Self) -> Result<&Display> {
        before.check_virtual_secondary()?;
        let output = self
            .current
            .as_ref()
            .and_then(|capture| self.verified_capture(&capture.id))
            .filter(|d| d.kind == DisplayKind::FoundationVirtual)
            .ok_or(Error::Launch(
                "主机未采集虚拟屏。请检查是否仍有 RDP 或其他串流会话。",
            ))?;
        let physical = |d: &&Display| d.kind != DisplayKind::FoundationVirtual;
        let expected = before.active_displays().filter(physical).count();
        if !self.has_independent_active_paths()
            || self.active_displays().count() != expected + 1
            || output.primary != (expected == 0)
            || !before.active_displays().filter(physical).all(|original| {
                self.inventory
                    .active_stable_display(&original.id)
                    .is_some_and(|now| now.kind == original.kind && now.primary == original.primary)
            })
        {
            return Err(Error::Launch(
                "未能确认虚拟副屏与原有显示器同时工作，已停止该路串流。",
            ));
        }
        Ok(output)
    }

    /// Reject a stale inventory, a different monitor with the same GDI name,
    /// or an up-to-date inventory with a stale capture source.
    pub fn verified_capture(&self, id: &str) -> Option<&Display> {
        let capture = self.current.as_ref()?;
        let output = self.inventory.active_stable_display(id)?;
        (self.readback_consistent
            && capture.id == id
            && capture
                .system_name
                .eq_ignore_ascii_case(&output.system_name)
            && capture
                .primary
                .is_none_or(|primary| primary == output.primary))
        .then_some(output)
    }

    pub fn active_displays(&self) -> impl Iterator<Item = &Display> {
        self.inventory
            .displays
            .iter()
            .filter(|display| display.activity == DisplayActivity::Active)
    }

    /// Requires an unambiguous capture and independently named active paths.
    pub fn can_confirm_extension(&self) -> bool {
        self.has_independent_active_paths() && self.has_live_capture()
    }

    fn has_independent_active_paths(&self) -> bool {
        if !self.readback_consistent {
            return false;
        }
        let active: Vec<_> = self.active_displays().collect();
        let sources: BTreeSet<_> = active
            .iter()
            .map(|display| display.system_name.to_ascii_lowercase())
            .collect();
        sources.len() == active.len()
            && active
                .iter()
                .all(|display| display.stable_id && !display.system_name.is_empty())
            && active.iter().filter(|display| display.primary).count() == 1
    }

    fn has_live_capture(&self) -> bool {
        self.current.as_ref().is_some_and(|captured| {
            self.active_displays()
                .any(|display| display.id == captured.id)
        })
    }

    /// Confirm the sole active output without inferring which video stream is capturing it.
    pub fn confirms_exclusive_output(&self, expected: &str) -> bool {
        self.has_independent_active_paths()
            && self.active_displays().count() == 1
            && self.active_displays().any(|display| display.id == expected)
    }

    /// Confirm the original active layout before reopening its video session.
    pub fn confirms_restored_display_layout(&self, before: &Self) -> bool {
        self.preserves_baseline(before, false)
            && self.active_displays().count() == before.active_displays().count()
    }

    /// Reports the sole newly active output after all original paths are read back.
    pub fn confirmed_extension(&self, before: &Self) -> Option<Display> {
        (self.has_live_capture() && before.has_live_capture())
            .then(|| self.extension_output(before, true))
            .flatten()
    }

    /// Confirms an extension by stable output identity across stream changes.
    pub fn confirmed_extension_layout(&self, before: &Self) -> Option<Display> {
        self.extension_output(before, false)
    }

    fn extension_output(&self, before: &Self, require_same_source_names: bool) -> Option<Display> {
        if !self.preserves_baseline(before, require_same_source_names)
            || self.active_displays().count() != before.active_displays().count() + 1
        {
            return None;
        }
        self.active_displays()
            .find(|display| {
                before
                    .active_displays()
                    .all(|original| original.id != display.id)
            })
            .cloned()
    }

    /// Reports the new sole primary output after the paired helper switches the active desktop.
    pub fn confirmed_super_screen(&self, before: &Self) -> Option<Display> {
        if !before.can_confirm_extension() || !self.can_confirm_extension() {
            return None;
        }
        let mut active = self.active_displays();
        let only = active.next()?;
        let current = self.current.as_ref()?;
        (active.next().is_none()
            && current.system_name.eq_ignore_ascii_case(&only.system_name)
            && before
                .active_displays()
                .all(|original| original.id != only.id))
        .then(|| only.clone())
    }

    /// Confirms the original active set and an actual capture on one of its screens.
    pub fn confirms_extension_removed(&self, before: &Self) -> bool {
        self.has_live_capture()
            && before.has_live_capture()
            && self.preserves_baseline(before, true)
            && self.active_displays().count() == before.active_displays().count()
    }

    /// Confirms restoration of the original displays after Windows reactivates their paths.
    /// Windows may assign new source names to those same stable display IDs.
    pub fn confirms_super_screen_restored(&self, before: &Self) -> bool {
        before.has_live_capture()
            && self.confirms_restored_display_layout(before)
            && self.current.as_ref().is_some_and(|captured| {
                self.active_displays().any(|display| {
                    display.id == captured.id
                        && display
                            .system_name
                            .eq_ignore_ascii_case(&captured.system_name)
                })
            })
    }

    fn preserves_baseline(&self, before: &Self, require_same_source_names: bool) -> bool {
        self.has_independent_active_paths()
            && before.has_independent_active_paths()
            && before.active_displays().all(|original| {
                self.active_displays().any(|display| {
                    display.id == original.id
                        && (!require_same_source_names
                            || display
                                .system_name
                                .eq_ignore_ascii_case(&original.system_name))
                        && display.primary == original.primary
                        && original
                            .width
                            .is_none_or(|value| display.width == Some(value))
                        && original
                            .height
                            .is_none_or(|value| display.height == Some(value))
                        && original
                            .scale_percent
                            .is_none_or(|value| display.scale_percent == Some(value))
                })
            })
    }

    /// Best available non-Foundation monitor for exiting Super Screen.
    /// Other virtual monitor brands and physical monitors are indistinguishable in /displays.
    pub fn restoration_target(&self, super_screen: &DisplayTarget) -> Option<&Display> {
        // Foundation removes its own VDD entries from the topology it restores.
        if self
            .active_displays()
            .any(|display| display.kind == DisplayKind::FoundationVirtual)
        {
            return None;
        }
        self.active_displays()
            .filter(|display| display.stable_id)
            .min_by_key(|display| {
                let selected = matches!(super_screen, DisplayTarget::Only(id) if id == &display.id);
                (selected, !display.primary, display.index)
            })
    }

    /// Limit client scale writes to the managed virtual output created or activated for this session.
    pub fn super_screen_scale_target(
        &self,
        before: &Self,
        percent: u32,
    ) -> Option<&CapturedDisplay> {
        if self
            .super_screen_state(before, &DisplayTarget::SuperScreen)
            .state
            != DisplayTransition::Confirmed
        {
            return None;
        }
        self.current.as_ref().filter(|display| {
            display.scale_set_supported
                && display.supported_scales.contains(&percent)
                && !before
                    .active_displays()
                    .any(|original| original.id == display.id)
        })
    }

    pub fn super_screen_state(
        &self,
        before: &Self,
        target: &DisplayTarget,
    ) -> DisplayTransitionReport {
        if !before.readback_consistent {
            return DisplayTransitionReport::ambiguous("进入前的显示器清单未得到确认。");
        }
        if !self.readback_consistent {
            return DisplayTransitionReport::ambiguous("主机显示器清单与当前状态尚未一致。");
        }
        let is_target = |display: &Display| match target {
            DisplayTarget::SuperScreen => display.kind == DisplayKind::FoundationVirtual,
            DisplayTarget::Only(id) => display.id == *id,
            _ => false,
        };
        if !matches!(target, DisplayTarget::SuperScreen | DisplayTarget::Only(_)) {
            return DisplayTransitionReport::ambiguous("请求未指定唯一虚拟输出。");
        }
        let mut active = self.active_displays();
        let Some(only) = active.next().filter(|display| is_target(display)) else {
            return DisplayTransitionReport::pending("虚拟屏尚未成为活动输出。");
        };
        if active.next().is_some() {
            return DisplayTransitionReport::pending("主机仍有其他活动输出。");
        }
        if self
            .current
            .as_ref()
            .is_none_or(|current| current.id != only.id)
        {
            return DisplayTransitionReport::pending("当前串流尚未确认在选定的虚拟屏上。");
        }
        DisplayTransitionReport::new(DisplayTransition::Confirmed, false)
    }

    pub fn layout_restoration_state(
        &self,
        before: &Self,
        target_id: &str,
    ) -> DisplayTransitionReport {
        if !before.readback_consistent || !self.readback_consistent {
            return DisplayTransitionReport::ambiguous("进入前或恢复后的活动显示器无法确认。");
        }
        let initial: BTreeSet<_> = before
            .active_displays()
            .map(|display| display.id.as_str())
            .collect();
        let active: BTreeSet<_> = self
            .active_displays()
            .map(|display| display.id.as_str())
            .collect();
        if !before.active_displays().any(|display| {
            display.id == target_id && display.kind != DisplayKind::FoundationVirtual
        }) {
            return DisplayTransitionReport::ambiguous("恢复目标不在原有显示器清单中。");
        }
        if initial != active {
            return DisplayTransitionReport::pending("活动显示器尚未恢复到原有清单。");
        }
        let previous_primary = before
            .active_displays()
            .filter(|display| display.primary)
            .map(|display| &display.id)
            .collect::<Vec<_>>();
        let primary = self
            .active_displays()
            .filter(|display| display.primary)
            .map(|display| &display.id)
            .collect::<Vec<_>>();
        if previous_primary.len() != 1 || primary.len() != 1 {
            return DisplayTransitionReport::ambiguous("主机未提供唯一的主显示器。");
        }
        if previous_primary != primary {
            return DisplayTransitionReport::pending("主显示器仍与进入前不同。");
        }
        if self
            .current
            .as_ref()
            .is_none_or(|current| current.id != target_id)
        {
            return DisplayTransitionReport::pending("串流尚未确认切回选定的显示器。");
        }

        let mut scale_verified = true;
        for item in self.active_displays() {
            if let Some(previous) = before
                .active_displays()
                .find(|original| original.id == item.id)
            {
                match (previous.scale_percent, item.scale_percent) {
                    (Some(expected), Some(actual)) if expected != actual => {
                        return DisplayTransitionReport::pending(
                            "显示器缩放尚未恢复到进入前的值。",
                        );
                    }
                    (Some(_), None) => {
                        return DisplayTransitionReport::ambiguous("主机未提供当前显示器缩放。");
                    }
                    (None, _) => scale_verified = false,
                    _ => {}
                }
                for (expected, actual) in
                    [(previous.width, item.width), (previous.height, item.height)]
                {
                    if expected
                        .zip(actual)
                        .is_some_and(|(expected, actual)| expected != actual)
                    {
                        return DisplayTransitionReport::pending(
                            "显示器分辨率尚未恢复到进入前的值。",
                        );
                    }
                }
            }
        }
        DisplayTransitionReport::new(DisplayTransition::Confirmed, scale_verified)
    }

    fn reconcile(
        mut inventory: DisplayList,
        current: Option<CapturedDisplay>,
        probes: Vec<ActiveProbe>,
    ) -> Self {
        // A nominal 404 on its own can mean the host lacks the endpoint, not
        // that a monitor is inactive. Require at least one known active path.
        let live_path_observed = probes
            .iter()
            .any(|probe| matches!(probe, ActiveProbe::Active(_)));
        let mut readback_consistent = inventory.inventory_complete
            && probes.len() == inventory.displays.len()
            && live_path_observed;
        for (display, probe) in inventory.displays.iter_mut().zip(probes) {
            let cached_activity = display.activity;
            match probe {
                ActiveProbe::Active(active) => {
                    if active.system_name != display.system_name {
                        readback_consistent = false;
                    }
                    display.activity = DisplayActivity::Active;
                    display.system_name = active.system_name;
                    if let Some(primary) = active.primary {
                        display.primary = primary;
                    } else {
                        readback_consistent = false;
                    }
                    display.scale_percent = active.scale_percent;
                    display.recommended_scale_percent = active.recommended_scale_percent;
                    display.supported_scales = active.supported_scales;
                    display.scale_set_supported = active.scale_set_supported;
                }
                ActiveProbe::NotActive if live_path_observed => {
                    display.activity = DisplayActivity::Inactive;
                    display.primary = false;
                    display.system_name.clear();
                    display.scale_percent = None;
                }
                ActiveProbe::Unknown | ActiveProbe::NotActive => {
                    display.activity = DisplayActivity::Unknown;
                    display.primary = false;
                }
            }
            readback_consistent &= cached_activity == display.activity;
        }
        if let Some(ref current) = current {
            readback_consistent &= inventory.displays.iter().any(|display| {
                display.id == current.id && display.activity == DisplayActivity::Active
            });
        }
        Self {
            inventory,
            current,
            readback_consistent,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn fixture_display(index: u32, id: &str, active: bool, primary: bool, name: &str) -> Value {
        json!({
            "index": index,
            "display_name": if active { format!("\\\\.\\DISPLAY{}", index + 1) } else { String::new() },
            "device_id": id,
            "friendly_name": name,
            "is_primary": primary,
            "current_scale_percent": active.then_some(if index == 0 { 125 } else { 150 }),
            "recommended_scale_percent": active.then_some(125),
            "supported_scale_percents": if active { vec![100, 125, 150] } else { Vec::new() },
            "scale_set_supported": active
        })
    }

    fn physical() -> Vec<Value> {
        vec![
            fixture_display(0, "monitor-a", true, true, "DELL"),
            fixture_display(1, "monitor-b", true, false, "ASUS"),
        ]
    }

    fn virtual_only() -> Vec<Value> {
        vec![
            fixture_display(0, "zako", true, true, "Zako HDR"),
            fixture_display(1, "monitor-a", false, false, "DELL"),
            fixture_display(2, "monitor-b", false, false, "ASUS"),
        ]
    }

    fn inventory(displays: Vec<Value>) -> DisplayList {
        DisplayList::parse(&json!({
            "status_code": 200, "status_message": "OK", "count": displays.len(), "displays": displays,
            "vdd": {"capability_version": 1, "state": "ready"}
        }).to_string()).unwrap()
    }

    fn snapshot(displays: Vec<Value>, captured: Option<&str>) -> DisplayTopology {
        let mut current = None;
        let probes = displays
            .iter()
            .map(|display| {
                if display["display_name"] == "" {
                    ActiveProbe::NotActive
                } else {
                    let live = CapturedDisplay::parse(&display.to_string()).unwrap();
                    if captured.is_some_and(|id| live.id == id) {
                        current = Some(live.clone());
                    }
                    ActiveProbe::Active(live)
                }
            })
            .collect();
        DisplayTopology::reconcile(inventory(displays), current, probes)
    }

    #[test]
    fn headless_layout_requires_an_explicit_complete_empty_list() {
        let ready = inventory(vec![]).into_headless_layout().unwrap();
        assert!(ready.can_use_virtual_without_physical_display());
        for devices in [
            physical(),
            virtual_only(),
            vec![fixture_display(0, "off", false, false, "DELL")],
        ] {
            assert!(inventory(devices).into_headless_layout().is_none());
        }
        let incomplete =
            DisplayList::parse(r#"{"status_code":200,"count":1,"displays":[]}"#).unwrap();
        assert!(incomplete.into_headless_layout().is_none());
        let missing = DisplayList::parse(
            r#"{"status_code":200,"displays":[],"vdd":{"state":"driver_missing"}}"#,
        )
        .unwrap();
        assert!(
            missing
                .into_headless_layout()
                .unwrap()
                .check_virtual_secondary()
                .is_err()
        );
    }

    #[test]
    fn cached_empty_list_requires_two_matching_live_primary_vdd_reads() {
        let mut layout = snapshot(vec![], None);
        let current = CapturedDisplay::parse(&virtual_only()[0].to_string()).unwrap();
        let matching = |_: &str| ActiveProbe::Active(current.clone());
        assert!(!layout.live_virtual_matches(matching));
        layout.current = Some(current.clone());
        assert!(layout.live_virtual_matches(matching));
        assert!(!layout.live_virtual_matches(|_| ActiveProbe::NotActive));
        assert!(!layout.live_virtual_matches(|_| ActiveProbe::Unknown));
        for other in [
            CapturedDisplay {
                id: "different".into(),
                ..current.clone()
            },
            CapturedDisplay {
                primary: None,
                ..current.clone()
            },
            CapturedDisplay {
                name: "physical".into(),
                ..current.clone()
            },
            CapturedDisplay {
                system_name: "other".into(),
                ..current.clone()
            },
        ] {
            assert!(!layout.live_virtual_matches(|_| ActiveProbe::Active(other)));
        }
        layout.inventory.inventory_complete = false;
        assert!(!layout.live_virtual_matches(matching));
        layout.inventory = inventory(physical());
        assert!(!layout.live_virtual_matches(matching));
        layout.inventory = inventory(vec![]);
        layout.inventory.vdd = None;
        assert!(!layout.live_virtual_matches(matching));
    }

    #[test]
    fn default_resume_requires_one_live_stable_zako_and_never_implies_capture() {
        let layout = snapshot(virtual_only(), None);
        assert!(layout.has_only_stable_virtual_display());
        assert_eq!(layout.sole_virtual_output_id(), Some("zako"));
        assert!(layout.verified_capture("zako").is_none());
        assert!(
            snapshot(virtual_only(), Some("zako"))
                .verified_capture("zako")
                .is_some()
        );
        assert!(!snapshot(vec![], None).has_only_stable_virtual_display());
        assert!(!snapshot(physical(), None).has_only_stable_virtual_display());
        let mut mixed = physical();
        mixed.push(fixture_display(2, "zako", true, false, "Zako HDR"));
        assert!(!snapshot(mixed, None).has_only_stable_virtual_display());
        let mut unstable = layout.clone();
        unstable.inventory.displays[0].stable_id = false;
        assert!(!unstable.has_only_stable_virtual_display());
        let mut missing = layout.clone();
        missing.inventory.vdd = None;
        assert!(!missing.has_only_stable_virtual_display());
        let mut stale = layout;
        stale.readback_consistent = false;
        assert!(!stale.has_only_stable_virtual_display());
    }

    #[test]
    fn automatic_secondary_requires_a_complete_headless_or_virtual_inventory() {
        assert!(snapshot(vec![], None).can_use_virtual_without_physical_display());
        assert!(snapshot(virtual_only(), None).can_use_virtual_without_physical_display());
        assert!(!snapshot(physical(), None).can_use_virtual_without_physical_display());
        let mut incomplete = snapshot(vec![], None);
        incomplete.inventory.inventory_complete = false;
        assert!(!incomplete.can_use_virtual_without_physical_display());
        let mut missing = snapshot(vec![], None);
        missing.inventory.vdd = None;
        assert!(!missing.can_use_virtual_without_physical_display());
        let mut uncertain = snapshot(virtual_only(), None);
        uncertain.readback_consistent = false;
        assert!(!uncertain.can_use_virtual_without_physical_display());
        assert!(DisplayList::parse(r#"{"status_code":200,"vdd":{"state":"ready"}}"#).is_err());
    }

    #[test]
    fn virtual_secondary_requires_driver_capture_and_original_active_primary() {
        let before = snapshot(physical(), None);
        let mut extended = physical();
        extended.push(fixture_display(2, "vdd", true, false, "Zako HDR"));
        let after = snapshot(extended.clone(), Some("vdd"));
        assert_eq!(after.verified_virtual_secondary(&before).unwrap().id, "vdd");
        assert!(after.verified_virtual_secondary(&after).is_ok());
        let wrong = snapshot(extended.clone(), Some("monitor-a"));
        assert!(wrong.verified_virtual_secondary(&before).is_err());
        let mut stale = after.clone();
        stale.current.as_mut().unwrap().system_name = "OTHER".into();
        assert!(stale.verified_virtual_secondary(&before).is_err());
        let isolated = snapshot(virtual_only(), Some("zako"));
        assert!(isolated.verified_virtual_secondary(&before).is_err());
        assert!(
            isolated
                .verified_virtual_secondary(&snapshot(Vec::new(), None))
                .is_ok()
        );
        extended[0]["is_primary"] = json!(false);
        extended[2]["is_primary"] = json!(true);
        let reassigned = snapshot(extended, Some("vdd"));
        assert!(reassigned.verified_virtual_secondary(&before).is_err());
        assert!(reassigned.check_virtual_secondary().is_err());
        let mut missing = before;
        missing.inventory.vdd.as_mut().unwrap().state = "driver_missing".into();
        assert!(missing.check_virtual_secondary().is_err());
        missing.inventory.vdd = None;
        assert!(missing.check_virtual_secondary().is_err());
    }

    #[test]
    fn independent_outputs_require_matching_stable_ids_and_distinct_sources() {
        let a = inventory(physical());
        let mut b = a.clone();
        b.displays.reverse();
        b.displays[0].system_name.make_ascii_lowercase();
        let verify = |other: &DisplayList| independent_pair(&a, other, "monitor-a", "monitor-b");
        let (first, second) = verify(&b).unwrap();
        assert_eq!(
            (first.id.as_str(), second.id.as_str()),
            ("monitor-a", "monitor-b")
        );
        assert!(independent_pair(&a, &a, "monitor-a", "monitor-a").is_err());
        let mut mirror = a.clone();
        mirror.displays[0].system_name = mirror.displays[1].system_name.clone();
        assert!(independent_pair(&mirror, &mirror, "monitor-a", "monitor-b").is_err());
        assert!(verify(&mirror).is_err());
        let mut stale = b.clone();
        stale.displays[0].activity = DisplayActivity::Inactive;
        assert!(verify(&stale).is_err());
        let mut unstable = b.clone();
        unstable.displays[1].stable_id = false;
        assert!(verify(&unstable).is_err());
        b.inventory_complete = false;
        assert!(verify(&b).is_err());
    }

    fn scale_reply(current: Option<u32>, effective: bool) -> Value {
        json!({
            "status_code": 200,
            "status_message": "OK",
            "success": true,
            "device_id": "monitor-a",
            "display_name": "\\\\.\\DISPLAY1",
            "previous_scale_percent": 125,
            "current_scale_percent": current,
            "supported_scale_percents": [100, 125, 150],
            "restart_required": !effective,
            "effective_immediately": effective
        })
    }

    #[test]
    fn confirms_one_added_output_only_with_original_paths_and_current_capture() {
        let original = physical().remove(0);
        let before = snapshot(vec![original.clone()], Some("monitor-a"));
        let added = fixture_display(1, "spare", true, false, "Virtual");
        let active = vec![original, added];
        let confirmed = snapshot(active.clone(), Some("spare"));
        assert_eq!(confirmed.confirmed_extension(&before).unwrap().id, "spare");
        assert!(
            snapshot(active.clone(), None)
                .confirmed_extension(&before)
                .is_none()
        );

        let mut clone = active.clone();
        clone[1]["display_name"] = clone[0]["display_name"].clone();
        assert!(
            snapshot(clone, Some("spare"))
                .confirmed_extension(&before)
                .is_none()
        );

        let mut changed = active;
        changed[0]["current_scale_percent"] = json!(150);
        assert!(
            snapshot(changed, Some("spare"))
                .confirmed_extension(&before)
                .is_none()
        );
        assert!(before.confirms_extension_removed(&before));
    }

    #[test]
    fn helper_super_screen_requires_a_different_sole_live_primary_and_capture() {
        let original = fixture_display(0, "zako-before", true, true, "Zako HDR");
        let second = fixture_display(1, "zako-second", true, false, "Zako HDR");
        let spare = fixture_display(2, "zako-spare", false, false, "Zako HDR");
        let before = snapshot(vec![original.clone(), second, spare], Some("zako-before"));
        let retired = fixture_display(0, "zako-before", false, false, "Zako HDR");
        let retired_second = fixture_display(1, "zako-second", false, false, "Zako HDR");
        let switched = fixture_display(2, "zako-spare", true, true, "Zako HDR");
        let during = snapshot(
            vec![retired.clone(), retired_second, switched.clone()],
            Some("zako-spare"),
        );
        assert_eq!(
            during.confirmed_super_screen(&before).unwrap().id,
            "zako-spare"
        );
        assert!(!during.confirms_extension_removed(&before));
        assert!(before.confirms_extension_removed(&before));
        assert!(before.confirmed_super_screen(&before).is_none());

        let mut wrong_primary = switched.clone();
        wrong_primary["is_primary"] = false.into();
        let cases = [
            snapshot(vec![retired.clone(), switched.clone()], None),
            snapshot(vec![retired, wrong_primary], Some("zako-spare")),
            snapshot(vec![original, switched], Some("zako-spare")),
        ];
        for ambiguous in cases {
            assert!(ambiguous.confirmed_super_screen(&before).is_none());
        }
        let mut stale_capture = during;
        stale_capture.current.as_mut().unwrap().system_name =
            before.current.as_ref().unwrap().system_name.clone();
        assert!(stale_capture.confirmed_super_screen(&before).is_none());
    }

    #[test]
    fn pinned_super_screen_reads_layout_before_video_changes_instances() {
        let before = snapshot(physical(), Some("monitor-a"));
        let primary = fixture_display(0, "monitor-a", false, false, "DELL");
        let secondary = fixture_display(1, "monitor-b", true, true, "ASUS");
        let during = snapshot(vec![primary, secondary], None);
        assert!(during.confirms_exclusive_output("monitor-b"));
        assert!(!during.confirms_exclusive_output("monitor-a"));
        assert!(!during.can_confirm_extension());
        assert!(!during.confirms_restored_display_layout(&before));
        assert!(!before.confirms_exclusive_output("monitor-b"));

        let mut reactivated = physical();
        reactivated[0]["display_name"] = json!("\\\\.\\DISPLAY18");
        reactivated[1]["display_name"] = json!("\\\\.\\DISPLAY19");
        let layout_without_video = snapshot(reactivated.clone(), None);
        assert!(layout_without_video.confirms_restored_display_layout(&before));
        assert!(!layout_without_video.confirms_super_screen_restored(&before));
        assert!(
            snapshot(reactivated.clone(), Some("monitor-a"))
                .confirms_super_screen_restored(&before)
        );
        reactivated[1]["current_scale_percent"] = json!(200);
        assert!(!snapshot(reactivated, None).confirms_restored_display_layout(&before));
    }

    #[test]
    fn super_screen_restore_allows_new_source_names_on_the_original_displays() {
        let mut original = physical();
        original[0]["width"] = json!(1920);
        original[0]["height"] = json!(1080);
        original[1]["width"] = json!(1200);
        original[1]["height"] = json!(1920);
        let before = snapshot(original.clone(), Some("monitor-a"));
        let mut restored = original;
        restored[0]["display_name"] = json!(r"\\.\DISPLAY7");
        restored[1]["display_name"] = json!(r"\\.\DISPLAY9");
        let verified = snapshot(restored.clone(), Some("monitor-b"));
        assert!(verified.confirms_super_screen_restored(&before));
        assert!(!verified.confirms_extension_removed(&before));

        for (field, wrong) in [
            ("device_id", json!("different-monitor")),
            ("width", json!(1280)),
            ("height", json!(1024)),
            ("current_scale_percent", json!(100)),
        ] {
            let mut different = restored.clone();
            different[0][field] = wrong;
            assert!(
                !snapshot(different, Some("monitor-b")).confirms_super_screen_restored(&before)
            );
        }

        let mut different_primary = restored.clone();
        different_primary[0]["is_primary"] = json!(false);
        different_primary[1]["is_primary"] = json!(true);
        assert!(
            !snapshot(different_primary, Some("monitor-b")).confirms_super_screen_restored(&before)
        );

        let mut cloned = restored.clone();
        cloned[0]["display_name"] = restored[1]["display_name"].clone();
        assert!(!snapshot(cloned, Some("monitor-b")).confirms_super_screen_restored(&before));
        let mut stale_capture = verified;
        stale_capture.current.as_mut().unwrap().system_name =
            before.current.as_ref().unwrap().system_name.clone();
        assert!(!stale_capture.confirms_super_screen_restored(&before));
    }

    #[test]
    fn through_super_screen_scale_only_targets_a_supported_isolated_new_virtual_output() {
        let physical_before = snapshot(physical(), Some("monitor-a"));
        let isolated = snapshot(virtual_only(), Some("zako"));
        assert_eq!(
            isolated
                .super_screen_scale_target(&physical_before, 150)
                .unwrap()
                .id,
            "zako"
        );
        assert!(
            isolated
                .super_screen_scale_target(&physical_before, 300)
                .is_none()
        );
        assert!(
            physical_before
                .super_screen_scale_target(&physical_before, 150)
                .is_none()
        );

        let mut before_with_virtual = physical();
        before_with_virtual.push(fixture_display(2, "zako", true, false, "Zako HDR"));
        let before_with_virtual = snapshot(before_with_virtual, Some("monitor-a"));
        assert!(
            isolated
                .super_screen_scale_target(&before_with_virtual, 150)
                .is_none()
        );
        let wrong_capture = snapshot(virtual_only(), None);
        assert!(
            wrong_capture
                .super_screen_scale_target(&physical_before, 150)
                .is_none()
        );
    }

    #[test]
    fn leaving_a_custom_super_screen_prefers_another_original_output() {
        let before = snapshot(physical(), Some("monitor-a"));
        let selected = DisplayTarget::Only("monitor-a".into());
        assert_eq!(
            before.restoration_target(&selected).unwrap().id,
            "monitor-b"
        );
        let only_original = snapshot(vec![physical().remove(0)], Some("monitor-a"));
        assert_eq!(
            only_original.restoration_target(&selected).unwrap().id,
            "monitor-a"
        );
    }

    #[test]
    fn scale_write_serializes_only_an_explicit_display_id_and_positive_integer() {
        let request = DisplayScaleRequest {
            device_id: r"{monitor\stable}",
            scale_percent: 150,
        };
        assert_eq!(
            serde_json::from_slice::<Value>(&request.body().unwrap()).unwrap(),
            json!({"device_id": request.device_id, "scale_percent": 150})
        );
        for (device_id, scale_percent) in [("", 150), (" \t", 150), ("id", 0), ("id", u32::MAX)] {
            assert!(
                DisplayScaleRequest {
                    device_id,
                    scale_percent
                }
                .body()
                .is_err()
            );
        }
    }

    #[test]
    fn scale_readback_distinguishes_recommendation_and_immediate_actual_value() {
        let display = CapturedDisplay::parse(
            &fixture_display(0, "monitor-a", true, true, "DELL").to_string(),
        )
        .unwrap();
        assert_eq!(display.recommended_scale_percent, Some(125));
        let request = DisplayScaleRequest {
            device_id: &display.id,
            scale_percent: 150,
        };
        let applied = request
            .parse_response(scale_reply(Some(150), true).to_string().as_bytes())
            .unwrap();
        assert_eq!(applied.previous_scale_percent, Some(125));
        assert_eq!(applied.current_scale_percent, Some(150));
        assert_eq!(applied.supported_scales, [100, 125, 150]);
        assert!(applied.effective_immediately);
        assert!(!applied.restart_required);

        for observed in [Some(125), None] {
            let delayed = request
                .parse_response(scale_reply(observed, false).to_string().as_bytes())
                .unwrap();
            assert_eq!(delayed.current_scale_percent, observed);
            assert!(!delayed.effective_immediately);
            assert!(delayed.restart_required);
        }
    }

    #[test]
    fn scale_write_rejects_wrong_target_rejection_or_false_success_readback() {
        let request = DisplayScaleRequest {
            device_id: "monitor-a",
            scale_percent: 150,
        };
        for (key, value) in [
            ("device_id", json!("monitor-b")),
            ("supported_scale_percents", json!([100, 125])),
            ("current_scale_percent", json!(125)),
            ("restart_required", json!(true)),
        ] {
            let mut reply = scale_reply(Some(150), true);
            reply[key] = value;
            assert!(matches!(
                request.parse_response(reply.to_string().as_bytes()),
                Err(Error::Response(_))
            ));
        }
        for (status_code, success) in [(200, false), (422, true)] {
            let mut reply = scale_reply(Some(150), true);
            reply["status_code"] = json!(status_code);
            reply["success"] = json!(success);
            reply["status_message"] = json!("Unsupported display scale");
            assert!(matches!(
                request.parse_response(reply.to_string().as_bytes()),
                Err(Error::Host { status, message, .. })
                    if status == status_code && message == "Unsupported display scale"
            ));
        }
    }

    #[test]
    fn verifies_only_a_captured_foundation_virtual_display_as_super_screen() {
        let before = snapshot(physical(), Some("monitor-a"));
        assert_eq!(
            before
                .restoration_target(&DisplayTarget::SuperScreen)
                .unwrap()
                .id,
            "monitor-a"
        );
        let after = snapshot(virtual_only(), Some("zako"));
        let state = after.super_screen_state(&before, &DisplayTarget::SuperScreen);
        assert_eq!(state.state, DisplayTransition::Confirmed);
        assert!(!state.exact_layout_verified);
        assert_eq!(
            after.inventory.displays[1].activity,
            DisplayActivity::Inactive
        );
        assert!(after.inventory.displays[1].stable_id);
        assert!(matches!(
            snapshot(virtual_only(), None)
                .super_screen_state(&before, &DisplayTarget::SuperScreen)
                .state,
            DisplayTransition::Pending(_)
        ));
    }

    #[test]
    fn verifies_restored_active_set_primary_scale_and_captured_id() {
        let before = snapshot(physical(), Some("monitor-a"));
        let after = snapshot(physical(), Some("monitor-a"));
        let state = after.layout_restoration_state(&before, "monitor-a");
        assert_eq!(state.state, DisplayTransition::Confirmed);
        assert!(state.scale_verified);
        assert!(!state.exact_layout_verified);

        let mut changed = physical();
        changed[1]["current_scale_percent"] = json!(175);
        let state =
            snapshot(changed, Some("monitor-a")).layout_restoration_state(&before, "monitor-a");
        assert!(matches!(state.state, DisplayTransition::Pending(_)));
        let state =
            snapshot(physical(), Some("monitor-b")).layout_restoration_state(&before, "monitor-a");
        assert!(matches!(state.state, DisplayTransition::Pending(_)));
    }

    #[test]
    fn validates_a_headless_baseline_with_two_stable_third_party_virtual_displays() {
        let displays = vec![
            fixture_display(0, "virtual-a", true, true, "Virtual Display A"),
            fixture_display(1, "virtual-b", true, false, "Virtual Display B"),
        ];
        let before = snapshot(displays.clone(), None);
        let restored = snapshot(displays.clone(), Some("virtual-a"));
        assert_eq!(
            before
                .restoration_target(&DisplayTarget::SuperScreen)
                .map(|d| d.id.as_str()),
            Some("virtual-a")
        );
        assert_eq!(
            restored
                .layout_restoration_state(&before, "virtual-a")
                .state,
            DisplayTransition::Confirmed
        );
        let managed_only = snapshot(virtual_only(), Some("zako"));
        assert!(
            managed_only
                .restoration_target(&DisplayTarget::SuperScreen)
                .is_none()
        );
        let mut mixed = displays;
        mixed.push(fixture_display(2, "zako", true, false, "Zako HDR"));
        let mixed = snapshot(mixed, Some("virtual-a"));
        for target in [
            DisplayTarget::SuperScreen,
            DisplayTarget::Only("virtual-b".into()),
        ] {
            assert!(mixed.restoration_target(&target).is_none());
        }
    }

    #[test]
    fn stale_inventory_and_unsupported_scale_endpoints_are_inconclusive() {
        let before = snapshot(physical(), Some("monitor-a"));
        let current = CapturedDisplay::parse(&virtual_only()[0].to_string()).unwrap();
        let stale = DisplayTopology::reconcile(
            inventory(physical()),
            Some(current),
            vec![ActiveProbe::NotActive, ActiveProbe::NotActive],
        );
        assert!(matches!(
            stale
                .super_screen_state(&before, &DisplayTarget::SuperScreen)
                .state,
            DisplayTransition::Ambiguous(_)
        ));
        let unavailable = DisplayTopology::reconcile(
            inventory(physical()),
            None,
            vec![ActiveProbe::Unknown, ActiveProbe::Unknown],
        );
        assert!(matches!(
            unavailable
                .layout_restoration_state(&before, "monitor-a")
                .state,
            DisplayTransition::Ambiguous(_)
        ));
    }
}
