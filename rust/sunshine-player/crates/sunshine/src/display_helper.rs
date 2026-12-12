// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::HashSet;
use std::time::Duration;

use roxmltree::Node;
use serde::Deserialize;

use crate::{Error, PairedHost, REQUEST_TIMEOUT, Result, xml_document};

const APP_LIST: &str = "applist";
const ACTION_ENDPOINT: &str = "supercmd";
const LEASE_ENDPOINT: &str = "deskferry-display-lease";
const LEASE_REQUEST_TIMEOUT: Duration = Duration::from_secs(45);
const MENU_LIST: &str = "SuperCmds";

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum DisplayHelperAction {
    Enable,
    Restore,
    SuperScreen,
    Renew,
    RestoreSuperScreen,
    AcquireExtension,
    PromoteExtension,
    DemoteExtension,
    RestoreOwnedExtension,
}

impl DisplayHelperAction {
    const ALL: [Self; 9] = [
        Self::Enable,
        Self::Restore,
        Self::SuperScreen,
        Self::Renew,
        Self::RestoreSuperScreen,
        Self::AcquireExtension,
        Self::PromoteExtension,
        Self::DemoteExtension,
        Self::RestoreOwnedExtension,
    ];

    pub const fn command_id(self) -> &'static str {
        match self {
            Self::Enable => "deskferry-display-enable",
            Self::Restore => "deskferry-display-restore",
            Self::SuperScreen => "deskferry-display-super",
            Self::Renew => "deskferry-display-renew",
            Self::RestoreSuperScreen => "deskferry-display-restore-super",
            Self::AcquireExtension => "deskferry-display-acquire-extension",
            Self::PromoteExtension => "deskferry-display-promote-extension",
            Self::DemoteExtension => "deskferry-display-demote-extension",
            Self::RestoreOwnedExtension => "deskferry-display-restore-owned-extension",
        }
    }
}

/// Foundation acknowledged the request. It does not report whether the helper ran or applied it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DisplayHelperAcknowledged;

#[derive(Clone)]
pub struct FixedDisplayLeaseId(String);

impl FixedDisplayLeaseId {
    pub fn generate() -> Self {
        let mut bytes = rand::random::<[u8; 16]>();
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        let encoded = hex::encode(bytes);
        Self(format!(
            "{}-{}-{}-{}-{}",
            &encoded[..8],
            &encoded[8..12],
            &encoded[12..16],
            &encoded[16..20],
            &encoded[20..]
        ))
    }
}

#[derive(Clone, Copy)]
pub enum FixedSuperAction {
    Enable,
    Extend,
    Promote(u32),
    Demote(u32),
    Renew,
    Restore,
}

impl FixedSuperAction {
    fn operation(self) -> &'static str {
        match self {
            Self::Enable => "enable",
            Self::Extend => "extend",
            Self::Promote(_) => "promote",
            Self::Demote(_) => "demote",
            Self::Renew => "renew",
            Self::Restore => "restore",
        }
    }

    fn step(self) -> Option<u32> {
        match self {
            Self::Promote(step) | Self::Demote(step) => Some(step),
            Self::Enable | Self::Extend | Self::Renew | Self::Restore => None,
        }
    }
}

impl PairedHost {
    /// Inspect the paired host's Desktop app for the two locally enrolled helper actions.
    pub fn display_helper_available(&self, desktop_app_id: u32) -> Result<bool> {
        self.display_helper_action_available(desktop_app_id, DisplayHelperAction::Enable)
    }

    /// Inspect the paired Desktop app for the optional Super Screen action and its restoration.
    pub fn display_helper_super_screen_available(&self, desktop_app_id: u32) -> Result<bool> {
        self.display_helper_action_available(desktop_app_id, DisplayHelperAction::SuperScreen)
    }

    /// A fixed pair must be able to renew Super Screen without acquiring it again.
    pub fn display_helper_fixed_super_screen_available(&self, desktop_app_id: u32) -> Result<bool> {
        if !self.info()?.fixed_display_lease {
            return Ok(false);
        }
        let body = self.get(APP_LIST, &[], REQUEST_TIMEOUT)?;
        let actions = display_helper_actions(&body, desktop_app_id)?;
        Ok([
            DisplayHelperAction::Enable,
            DisplayHelperAction::Restore,
            DisplayHelperAction::SuperScreen,
            DisplayHelperAction::Renew,
            DisplayHelperAction::RestoreSuperScreen,
        ]
        .iter()
        .all(|action| actions.contains(action)))
    }

    pub fn display_helper_fixed_transition_available(&self, desktop_app_id: u32) -> Result<bool> {
        if !self.info()?.fixed_display_transition {
            return Ok(false);
        }
        let body = self.get(APP_LIST, &[], REQUEST_TIMEOUT)?;
        let actions = display_helper_actions(&body, desktop_app_id)?;
        Ok(DisplayHelperAction::ALL
            .iter()
            .all(|action| actions.contains(action)))
    }

    /// An ordered action bound to this paired client's lease. The host waits for the helper.
    pub fn request_fixed_super_screen_lease(
        &self,
        desktop_app_id: u32,
        action: FixedSuperAction,
        lease: &FixedDisplayLeaseId,
    ) -> Result<()> {
        let app = desktop_app_id.to_string();
        let step = action.step().map(|step| step.to_string());
        let mut query = vec![
            ("op", action.operation()),
            ("lease", lease.0.as_str()),
            ("app", app.as_str()),
        ];
        if let Some(step) = &step {
            query.push(("step", step));
        }
        let body = self.get(LEASE_ENDPOINT, &query, LEASE_REQUEST_TIMEOUT)?;
        let reply = xml_document(&body, LEASE_ENDPOINT)?;
        if unique_text(
            reply.root_element(),
            "deskferryDisplayLease",
            LEASE_ENDPOINT,
        )? != Some("1")
        {
            return Err(Error::Response(LEASE_ENDPOINT));
        }
        Ok(())
    }

    /// Request one fixed helper action. Check the resulting display topology separately.
    pub fn request_display_helper(
        &self,
        desktop_app_id: u32,
        action: DisplayHelperAction,
    ) -> Result<DisplayHelperAcknowledged> {
        if !self.display_helper_action_available(desktop_app_id, action)? {
            return Err(Error::DisplayHelper("该桌面应用未公布请求的显示助手操作。"));
        }
        self.request_enrolled_display_helper(desktop_app_id, action)
    }

    /// Prefer the operation which can renew an existing lease without entering a display mode.
    pub fn renew_display_helper(
        &self,
        desktop_app_id: u32,
        legacy_action: DisplayHelperAction,
    ) -> Result<DisplayHelperAcknowledged> {
        let inventory = self.get(APP_LIST, &[], REQUEST_TIMEOUT)?;
        let action = if has_display_helper(&inventory, desktop_app_id, DisplayHelperAction::Renew)?
        {
            DisplayHelperAction::Renew
        } else if matches!(
            legacy_action,
            DisplayHelperAction::Enable | DisplayHelperAction::SuperScreen
        ) && has_display_helper(&inventory, desktop_app_id, legacy_action)?
        {
            legacy_action
        } else {
            return Err(Error::DisplayHelper("该桌面应用未公布显示助手续期操作。"));
        };
        self.request_enrolled_display_helper(desktop_app_id, action)
    }

    fn request_enrolled_display_helper(
        &self,
        desktop_app_id: u32,
        action: DisplayHelperAction,
    ) -> Result<DisplayHelperAcknowledged> {
        if self.info()?.current_app != Some(desktop_app_id) {
            return Err(Error::DisplayHelper(
                "主机当前运行的应用与已核对的桌面应用不符。",
            ));
        }
        let body = self.get(
            ACTION_ENDPOINT,
            &[("cmdId", action.command_id())],
            REQUEST_TIMEOUT,
        )?;
        let reply = xml_document(&body, ACTION_ENDPOINT)?;
        if unique_text(reply.root_element(), "supercmd", ACTION_ENDPOINT)? != Some("1") {
            return Err(Error::Response(ACTION_ENDPOINT));
        }
        Ok(DisplayHelperAcknowledged)
    }

    fn display_helper_action_available(
        &self,
        desktop_app_id: u32,
        action: DisplayHelperAction,
    ) -> Result<bool> {
        let body = self.get(APP_LIST, &[], REQUEST_TIMEOUT)?;
        has_display_helper(&body, desktop_app_id, action)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MenuCommand {
    id: String,
    name: String,
}

fn has_display_helper(
    body: &str,
    desktop_app_id: u32,
    action: DisplayHelperAction,
) -> Result<bool> {
    let actions = display_helper_actions(body, desktop_app_id)?;
    Ok([
        DisplayHelperAction::Enable,
        DisplayHelperAction::Restore,
        action,
    ]
    .iter()
    .all(|required| actions.contains(required)))
}

fn display_helper_actions(body: &str, desktop_app_id: u32) -> Result<HashSet<DisplayHelperAction>> {
    let xml = xml_document(body, APP_LIST)?;
    let mut app_ids = HashSet::new();
    let mut actions = HashSet::new();
    for app in xml
        .root_element()
        .children()
        .filter(|node| node.has_tag_name("App"))
    {
        let app_id = unique_text(app, "ID", APP_LIST)?
            .and_then(|value| value.parse::<u32>().ok())
            .filter(|&id| id != 0)
            .ok_or(Error::Response(APP_LIST))?;
        if !app_ids.insert(app_id) {
            return Err(Error::Response(APP_LIST));
        }
        let is_target = app_id == desktop_app_id
            && unique_text(app, "AppTitle", APP_LIST)?
                .is_some_and(|name| name.eq_ignore_ascii_case("Desktop") || name == "桌面");
        let Some(menu) = unique_text(app, MENU_LIST, MENU_LIST)? else {
            continue;
        };
        // An empty Foundation menu is JSON null. A malformed published menu cannot authorize an action.
        let commands: Option<Vec<MenuCommand>> =
            serde_json::from_str(menu).map_err(|_| Error::Response(MENU_LIST))?;
        let mut menu_ids = HashSet::new();
        for command in commands.iter().flatten() {
            if command.id.trim().is_empty()
                || command.name.trim().is_empty()
                || !menu_ids.insert(&command.id)
            {
                return Err(Error::Response(MENU_LIST));
            }
            let Some(registered) = DisplayHelperAction::ALL
                .into_iter()
                .find(|action| command.id == action.command_id())
            else {
                continue;
            };
            // Prevent another app from binding these IDs to different commands if the host app
            // changes between the active-app check and the request.
            if !is_target {
                return Ok(HashSet::new());
            }
            actions.insert(registered);
        }
    }
    Ok(actions)
}

fn unique_text<'a>(node: Node<'a, '_>, name: &str, stage: &'static str) -> Result<Option<&'a str>> {
    let mut fields = node.children().filter(|child| child.has_tag_name(name));
    let Some(field) = fields.next() else {
        return Ok(None);
    };
    let mut content = field.children();
    let value = content
        .next()
        .filter(Node::is_text)
        .and_then(|child| child.text())
        .map(str::trim);
    if fields.next().is_some() || content.next().is_some() {
        return Err(Error::Response(stage));
    }
    value.map(Some).ok_or(Error::Response(stage))
}

#[cfg(test)]
mod tests {
    use super::*;

    use DisplayHelperAction::{Enable, Renew, SuperScreen};

    const REGISTERED: &str = r#"[
        {"id":"help","name":"Help"},
        {"id":"deskferry-display-enable","name":"Enable"},
        {"id":"deskferry-display-restore","name":"Restore"}
    ]"#;

    fn inventory(menu: &str, other_apps: &str) -> String {
        format!(
            r#"<root status_code="200"><App><ID>17</ID><AppTitle>桌面</AppTitle>{menu}</App>{other_apps}</root>"#
        )
    }

    #[test]
    fn discovers_only_both_fixed_actions_on_the_selected_desktop() {
        let menu = format!("<SuperCmds>{REGISTERED}</SuperCmds>");
        let body = inventory(&menu, "");
        assert!(has_display_helper(&body, 17, Enable).unwrap());
        assert!(!has_display_helper(&body, 17, SuperScreen).unwrap());
        assert!(!has_display_helper(&body, 18, Enable).unwrap());
        for menu in [
            "",
            "<SuperCmds>null</SuperCmds>",
            r#"<SuperCmds>[{"id":"deskferry-display-enable","name":"Enable"}]</SuperCmds>"#,
        ] {
            assert!(!has_display_helper(&inventory(menu, ""), 17, Enable).unwrap());
        }

        let other = format!("<App><ID>23</ID><AppTitle>Other</AppTitle>{menu}</App>");
        assert!(!has_display_helper(&inventory(&menu, &other), 17, Enable).unwrap());
    }

    #[test]
    fn super_screen_requires_its_own_unambiguous_enrollment_and_restore() {
        let super_command = r#"{"id":"deskferry-display-super","name":"Super Screen"}"#;
        let legacy = REGISTERED.strip_suffix(']').unwrap();
        let menu = format!("<SuperCmds>{legacy},{super_command}]</SuperCmds>");
        assert!(has_display_helper(&inventory(&menu, ""), 17, SuperScreen).unwrap());
        assert!(
            !has_display_helper(
                &inventory(&format!("<SuperCmds>[{super_command}]</SuperCmds>"), ""),
                17,
                SuperScreen,
            )
            .unwrap()
        );
        let other = format!(
            "<App><ID>23</ID><AppTitle>Other</AppTitle><SuperCmds>[{super_command}]</SuperCmds></App>"
        );
        for action in [Enable, SuperScreen] {
            assert!(!has_display_helper(&inventory(&menu, &other), 17, action).unwrap());
        }
    }

    #[test]
    fn renewal_must_be_separately_enrolled_on_the_same_desktop() {
        let renew = r#"{"id":"deskferry-display-renew","name":"Renew"}"#;
        let legacy = format!("<SuperCmds>{REGISTERED}</SuperCmds>");
        assert!(!has_display_helper(&inventory(&legacy, ""), 17, Renew).unwrap());
        let actions = REGISTERED.strip_suffix(']').unwrap();
        let current = format!("<SuperCmds>{actions},{renew}]</SuperCmds>");
        assert!(has_display_helper(&inventory(&current, ""), 17, Renew).unwrap());
        let other = format!(
            "<App><ID>23</ID><AppTitle>Other</AppTitle><SuperCmds>[{renew}]</SuperCmds></App>"
        );
        assert!(!has_display_helper(&inventory(&current, &other), 17, Renew).unwrap());
    }

    #[test]
    fn rejects_malformed_or_ambiguous_advertisements() {
        for invalid in [
            "not JSON",
            r#"[{"id":"deskferry-display-enable","name":" "}]"#,
            r#"[{"id":"deskferry-display-enable","id":"deskferry-display-restore","name":"Duplicate"}]"#,
            r#"[{"id":"deskferry-display-enable","name":"Enable"},{"id":"deskferry-display-enable","name":"Again"}]"#,
        ] {
            let menu = format!("<SuperCmds>{invalid}</SuperCmds>");
            assert!(matches!(
                has_display_helper(&inventory(&menu, ""), 17, Enable),
                Err(Error::Response(MENU_LIST))
            ));
        }

        let duplicate_menu =
            format!("<SuperCmds>{REGISTERED}</SuperCmds><SuperCmds>null</SuperCmds>");
        assert!(matches!(
            has_display_helper(&inventory(&duplicate_menu, ""), 17, Enable),
            Err(Error::Response(MENU_LIST))
        ));
        let split_menu = format!("<SuperCmds>{REGISTERED}<!-- comment -->null</SuperCmds>");
        assert!(matches!(
            has_display_helper(&inventory(&split_menu, ""), 17, Enable),
            Err(Error::Response(MENU_LIST))
        ));
        let duplicate_app = "<App><ID>17</ID><AppTitle>Other</AppTitle></App>";
        assert!(matches!(
            has_display_helper(&inventory("", duplicate_app), 17, Enable),
            Err(Error::Response(APP_LIST))
        ));
    }
}
