//! Wire events shared by the Windows player and in-process macOS renderer.
//! The supervisor rechecks the request after each event crosses its queue.
use super::input::{self, Action};
use serde_json::{Value, json};

#[derive(Clone, Copy)]
pub(super) enum Origin<'a> {
    #[cfg(target_os = "macos")]
    User,
    Assistant {
        generation: u64,
        request_id: Option<&'a str>,
    },
}

pub(super) fn forward(
    action: &Action,
    (width, height): (u32, u32),
    source: Origin<'_>,
    mut emit: impl FnMut(Value) -> Result<(), String>,
) -> Result<(), String> {
    let mut send = |event: Value| {
        emit(match source {
            #[cfg(target_os = "macos")]
            Origin::User => json!({"type":"input","event":event}),
            Origin::Assistant {
                generation,
                request_id,
            } => json!({
                "type":"assistantInput","event":event,
                "requestId":request_id,"desktopGeneration":generation,
            }),
        })
    };
    match action {
        Action::Move { x, y } => send(json!({
            "type":"moveAbsolute","x":input::axis(*x,width),"y":input::axis(*y,height),
            "width":width,"height":height
        })),
        Action::Button { button, down } => {
            send(json!({"type":"button","button":button,"pressed":down}))
        }
        Action::Key {
            vk,
            down,
            modifiers,
        } => send(json!({
            "type":"key","virtualKey":vk,"pressed":down,"modifiers":modifiers,"flags":0
        })),
        Action::Text { text } => {
            for part in input::text_parts(text) {
                send(json!({"type":"text","text":part}))?;
            }
            Ok(())
        }
        Action::Scroll {
            vertical,
            horizontal,
        } => {
            for (delta, horizontal) in [(*vertical, false), (*horizontal, true)] {
                if delta != 0 {
                    send(json!({"type":"scroll","delta":delta,"horizontal":horizontal}))?;
                }
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_fragment_carries_the_same_request_and_display() {
        let source = Origin::Assistant {
            generation: 42,
            request_id: Some("test"),
        };
        let text = "汉".repeat(3000);
        let mut packets = Vec::new();
        for action in [
            Action::Text { text: text.clone() },
            Action::Scroll {
                vertical: 2,
                horizontal: -1,
            },
            Action::Move { x: 1000., y: 0. },
        ] {
            forward(&action, (1920, 1080), source, |packet| {
                packets.push(packet);
                Ok(())
            })
            .unwrap();
        }
        assert_eq!(packets.len(), 5);
        assert!(packets.iter().all(|p| p["type"] == "assistantInput"
            && p["requestId"] == "test"
            && p["desktopGeneration"] == 42));
        let content: String = packets
            .iter()
            .filter_map(|p| p["event"]["text"].as_str())
            .collect();
        assert_eq!(content, text);
        assert_eq!(packets[4]["event"]["x"], 1919);
    }
}
