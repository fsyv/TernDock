use super::{Value, check_grant};

/// Keep the live prompt available if a tab remounts. A negative answer must
/// never put the connection back into the no-prompt (unattended) state.
#[derive(Default)]
pub(crate) enum Approval {
    #[default]
    Initial,
    Pending(Value),
    Accepted(Value),
    Declined,
}

pub(super) fn within(requested: &Value, limit: &Value) -> bool {
    crate::native_bridge::within_grant(requested, limit)
}

impl Approval {
    pub(crate) fn pending(&self) -> Option<&Value> {
        match self {
            Self::Pending(request) => Some(request),
            _ => None,
        }
    }

    pub(super) fn request(&mut self, event: &Value) -> Result<(), String> {
        if !matches!(self, Self::Initial)
            || !check_grant(&event["permissions"])
            || ["peerId", "code", "address"]
                .iter()
                .any(|&k| event[k].as_str().is_none_or(|v| v.trim().is_empty()))
        {
            return Err("无法核对远程设备信息，请重新连接。".into());
        }
        *self = Self::Pending(event.clone());
        Ok(())
    }

    pub(super) fn decide(&mut self, reply: &Value) -> Result<(), String> {
        let request = self.pending().ok_or("设备确认已失效，请重新连接。")?;
        if reply["peerId"] != request["peerId"] || reply["code"] != request["code"] {
            return Err("远程设备或确认码已变更，请重新连接。".into());
        }
        *self = match reply["type"].as_str() {
            Some("deny") => Self::Declined,
            Some("approve") if within(&reply["permissions"], &request["permissions"]) => {
                Self::Accepted(reply["permissions"].clone())
            }
            _ => return Err("未选择有效的权限".into()),
        };
        Ok(())
    }

    pub(super) fn verify(&self, granted: &Value) -> Result<(), String> {
        match self {
            // Paired unattended sessions negotiate directly in the adapter.
            Self::Initial if check_grant(granted) => Ok(()),
            Self::Accepted(selection) if within(granted, selection) => Ok(()),
            _ => Err("扩展超出本次授权".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn prompt() -> Value {
        json!({"type":"approval","peerId":"peer","code":"101 202","address":"192.168.0.5",
            "permissions":{"input":true,"sound":true,"clipboard":false,"assistant":false,"gamepad":false}})
    }

    #[test]
    fn only_unanswered_prompts_are_replayed_and_denial_is_final() {
        let mut a = Approval::default();
        let request = prompt();
        assert!(a.verify(&request["permissions"]).is_ok());
        a.request(&request).unwrap();
        assert_eq!(a.pending(), Some(&request));
        assert!(a.request(&request).is_err());
        assert!(a.verify(&request["permissions"]).is_err());
        let mut answer = request.clone();
        answer["type"] = "deny".into();
        a.decide(&answer).unwrap();
        assert!(a.pending().is_none());
        assert!(a.verify(&request["permissions"]).is_err());
        assert!(a.request(&request).is_err());
    }

    #[test]
    fn approval_is_bound_to_the_current_device_code_and_offer() {
        let mut a = Approval::default();
        let mut request = prompt();
        request["address"] = "  ".into();
        assert!(a.request(&request).is_err());
        let request = prompt();
        a.request(&request).unwrap();
        let mut answer = request.clone();
        answer["type"] = "approve".into();
        for field in ["code", "peerId"] {
            let mut stale = answer.clone();
            stale[field] = "another".into();
            assert!(a.decide(&stale).is_err());
        }
        answer["permissions"]["clipboard"] = true.into();
        assert!(a.decide(&answer).is_err());
        answer["permissions"]["clipboard"] = false.into();
        answer["permissions"]["input"] = false.into();
        a.decide(&answer).unwrap();
        assert!(a.pending().is_none());
        assert!(a.decide(&answer).is_err());
        assert!(a.verify(&request["permissions"]).is_err());
        assert!(a.verify(&answer["permissions"]).is_ok());
        answer["permissions"]["sound"] = false.into();
        assert!(a.verify(&answer["permissions"]).is_ok());
    }
}
