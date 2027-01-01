//! Match renderer fragments to *host* confirmations. Each lane has its own
//! monotonically increasing serial space. No MCP UUID or screenshot leaves TD.
use serde_json::{Value,json};
use std::collections::HashSet;

#[derive(Default)]
pub(super) struct Confirmations {
    serial:u32,
    pending:Option<Pending>,
}
struct Pending {
    request:Value,
    outstanding: HashSet<u32>,
    reply:Option<Value>,
    failure:Option<(&'static str, &'static str)>,
}

impl Confirmations {
    pub(super) fn cancel(&mut self) { self.pending = None; }
    pub(super) fn fragment(&mut self, request:&Value)->Result<u32,String> {
        if self.pending.as_ref().is_none_or(|p|p.request!=*request) {
            self.pending=Some(Pending {
                request:request.clone(),outstanding:HashSet::new(),reply:None,failure:None
            });
        }
        let p=self.pending.as_mut().unwrap();
        if p.outstanding.len()>=1024 || p.reply.is_some() {return Err("远程输入队列已满".into());}
        self.serial=self.serial.checked_add(1).ok_or("请重新连接后继续操作")?;
        p.outstanding.insert(self.serial);
        Ok(self.serial)
    }

    /// Screenshot replies and local-only operations bypass the input barrier.
    pub(super) fn local(&mut self, reply:Value)->Option<Value> {
        let Some(p)=self.pending.as_mut().filter(|p|p.request==reply["requestId"]) else{return Some(reply)};
        p.reply=Some(reply);
        self.finish()
    }
    pub(super) fn remote(&mut self, ack:&Value)->Option<Value> {
        let serial=u32::try_from(ack["serial"].as_u64()?).ok()?;
        let p=self.pending.as_mut()?;
        if !p.outstanding.remove(&serial) {return None;}
        let failure=match ack["status"].as_str() {
            Some("applied")=>None,
            Some("background")=>Some(("background", "远端目标应用不在前台，未切换焦点。请先确认目标窗口。")),
            Some("outside")=>Some(("outside", "鼠标不在目标窗口内，请重新读取画面后定位。")),
            Some("inactive")=>Some(("inactive", "目标画面或授权已改变，请重新读取画面。")),
            _=>Some(("unknown", "主机未能完成输入，操作可能部分生效，请先检查远端画面。")),
        };
        p.failure=p.failure.or(failure);
        self.finish()
    }
    fn finish(&mut self)->Option<Value> {
        let p=self.pending.as_mut()?;
        if !p.outstanding.is_empty(){return None;}
        let mut reply=p.reply.take()?;
        if let Some((status, reason))=p.failure {
            reply=json!({"requestId":p.request,"ok":false,"error":reason,"inputRejection":status});
        }
        self.pending=None;
        Some(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_success_before_all_fragments_arrive_and_one_failure_wins(){
        let mut a=Confirmations::default();
        let id=json!("a");
        let first=a.fragment(&id).unwrap();
        let second=a.fragment(&id).unwrap();
        let ack=json!({"serial":second,"status":"background"});
        assert!(a.remote(&ack).is_none());
        assert!(a.local(json!({"requestId":"a","ok":true})).is_none());
        assert!(a.remote(&ack).is_none());
        let error=a.remote(&json!({"serial":first,"status":"applied"})).unwrap();
        assert_eq!(error["ok"],false);
        assert_eq!(error["inputRejection"],"background");
        assert!(error["error"].as_str().unwrap().contains("前台"));
    }
    #[test]
    fn cancellation_and_late_ack_cannot_approve_a_new_action(){
        let mut a=Confirmations::default();
        let old=a.fragment(&json!("b")).unwrap();
        a.cancel();
        let current=a.fragment(&json!("c")).unwrap();
        assert!(a.remote(&json!({"serial":old,"status":"applied"})).is_none());
        assert!(a.local(json!({"requestId":"c","ok":true})).is_none());
        assert_eq!(a.remote(&json!({"serial":current,"status":"applied"})).unwrap()["ok"],true);
    }
}
