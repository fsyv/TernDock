//! The source keeps mouse capture, button releases and focus. A native hit
//! on another display of this connection may redirect only absolute motion.
//! Never read a target id from WebView input or remote protocol messages.
use super::{Hub, Lane, Session, Value, json, surfaces};
use super::super::activity;
use crate::sunshine::Surface;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Capture(u8);

impl Capture {
    fn motion(&mut self, command: &Value) -> bool {
        match command["type"].as_str() {
            Some("input") => {
                let event = &command["event"];
                match event["type"].as_str() {
                    Some("button") => {
                        let Some(button @ 1..=5) = event["button"].as_u64() else {return false};
                        let bit = 1u8 << (button-1);
                        if event["pressed"] == true { self.0 |= bit; } else { self.0 &= !bit; }
                    }
                    Some("release") => self.0 = 0,
                    Some("moveAbsolute") => return self.0 != 0,
                    _ => {}
                }
            }
            Some("focus") if command["active"] != true || command["visible"] != true => self.0 = 0,
            Some("shortcut" | "selectDisplay" | "displayLayout") => self.0 = 0,
            Some("configure") if command["config"]["viewOnly"] != false
                || command["config"]["lockMouse"] == true => self.0 = 0,
            _ => {}
        }
        false
    }
}

struct Display {
    session: Arc<Session>,
    surface: Surface,
    parent: isize,
    connection: Uuid,
    epoch: u64,
    size: [u32;2],
    scaling: String,
}

fn snapshot(lane: &Lane, source: bool) -> Option<Display> {
    if !lane.granted || lane.tx.is_closed() || lane.exit.cancel.is_cancelled() {return None}
    let session = lane.session.upgrade()?;
    let view = session.view.lock().ok()?;
    let (parent,layout) = view.layout.as_ref()?;
    if !layout.visible || source && !layout.focused || !view.ready || view.stopped
        || view.adapter_pause.as_ref().is_some_and(|v|v["paused"]==true)
        || view.adapter_grant.as_ref()?["permissions"]["input"] != true
        || view.input["config"]["viewOnly"] != false || view.input["config"]["lockMouse"] == true {
        return None;
    }
    if let Some(id) = view.input["nativeSurfaceId"].as_str()
        && (!id.starts_with("display:") || surfaces::lookup(&view,id)?["kind"]!="display") {
        return None;
    }
    let frame = view.adapter_video.as_ref()?;
    Some(Display {
        session:session.clone(), surface:view.surface.clone()?, parent:*parent,
        connection:view.connection_id, epoch:lane.epoch,
        size:[frame["width"].as_u64()?.try_into().ok()?,frame["height"].as_u64()?.try_into().ok()?],
        scaling:view.input["config"]["scaling"].as_str().unwrap_or("fit").to_owned(),
    })
}

impl Display {
    fn current(&self,lane:&Lane,source:bool) -> bool {
        snapshot(lane,source).is_some_and(|now| self.epoch==now.epoch
            && self.connection==now.connection && self.parent==now.parent
            && self.size==now.size && self.scaling==now.scaling)
    }
}

fn pixel([x,y,w,h]:[i32;4], [vw,vh]:[u32;2], scaling:&str, crop_original:bool) -> Option<Value> {
    if x<0 || y<0 || x>=w || y>=h || w<2 || h<2 || !(2..=32768).contains(&vw)
        || !(2..=32768).contains(&vh) {return None}
    let (w,h)=(f64::from(w),f64::from(h));
    let (a,b)=(f64::from(vw),f64::from(vh));
    let (width,height)=match scaling {
        "stretch" => (w,h),
        "original" if crop_original || w>=a && h>=b => (a,b),
        _ => {
            let scale=(w/a).min(h/b);
            ((a*scale).round(),(b*scale).round())
        }
    };
    let axis=|pos:i32,container:f64,size:f64,remote:f64| {
        let pos=f64::from(pos)-((container-size)/2.).floor();
        (size>=2. && pos>=0. && pos<size).then(||(pos*(remote-1.)/(size-1.)).round() as u32)
    };
    let (x,y)=(axis(x,w,width,a)?,axis(y,h,height,b)?);
    Some(json!({"type":"moveAbsolute","x":x,"y":y,"width":vw,"height":vh}))
}

impl Hub {
    pub(super) fn captured_motion(&mut self, id:u32, command:&mut Value) {
        if let Some(obj)=command.as_object_mut() {obj.remove("dragTo");}
        let Some(sender)=self.lanes.get_mut(&id) else {return};
        if !sender.capture.motion(command) || self.catalog.is_none() || self.paused {return}
        let Some(from)=snapshot(sender,true) else {return};
        if self.lanes.len()<2 || !activity::foreground(&from.session) {return}
        for (&target,lane) in &self.lanes {
            if target==id {continue}
            let Some(to)=snapshot(lane,false) else {continue};
            // WindowFromPoint / AppKit can involve other threads. Every
            // session lock was released before entering either platform.
            let Some(hit)=to.surface.drag_hit(to.parent) else {continue};
            let Some(event)=pixel(hit,to.size,&to.scaling,cfg!(target_os="macos")) else {return};
            if from.current(&self.lanes[&id],true) && to.current(lane,false) {
                command["dragTo"]=json!(target);
                command["event"]=event;
            }
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_captured_local_motion_crosses_views_and_releases_stay_on_source() {
        let mut capture=Capture::default();
        let motion=json!({"type":"input","event":{"type":"moveAbsolute"}});
        let down=json!({"type":"input","event":{"type":"button","button":1,"pressed":true}});
        assert!(!capture.motion(&motion));
        assert!(!capture.motion(&down));
        assert!(capture.motion(&motion));
        assert!(!capture.motion(&json!({"type":"assistantInput","event":motion["event"]})));
        assert!(!capture.motion(&json!({"type":"input","event":{"type":"button","button":1,"pressed":false}})));
        assert!(!capture.motion(&motion));
        capture.motion(&down);
        capture.motion(&json!({"type":"focus","visible":true,"active":false}));
        assert!(!capture.motion(&motion));
    }

    #[test]
    fn physical_pixels_respect_letterboxing_original_size_and_backing_scale() {
        let hit=|x,y,mode|pixel([x,y,1920,1200],[1280,720],mode,false);
        assert!(hit(20,59,"fit").is_none());
        assert_eq!(hit(1919,1139,"fit").unwrap()["x"],1279);
        assert_eq!(hit(1919,1199,"stretch").unwrap()["y"],719);
        assert!(hit(319,240,"original").is_none());
        assert_eq!(hit(320,240,"original").unwrap()["x"],0);
        assert_eq!(pixel([0,0,640,360],[1280,720],"original",true).unwrap()["x"],320);
        assert_eq!(pixel([0,0,640,360],[1280,720],"original",false).unwrap()["x"],0);
    }
}
