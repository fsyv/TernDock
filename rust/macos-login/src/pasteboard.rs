//! Share AppKit's main queue with WebKit and the Edit menu. Never retain
//! NSPasteboardItem across a change of owner or pass it to a worker.
use dispatch2::DispatchQueue;
use objc2::{MainThreadMarker, rc::autoreleasepool};
use objc2_app_kit::{
    NSPasteboard, NSPasteboardTypeFileURL, NSPasteboardTypePNG, NSPasteboardTypeString,
    NSPasteboardTypeTIFF,
};
use objc2_foundation::ns_string;

/// Call without holding a session lock. Only copy the native value here.
/// Decoding, filesystem work and protocol I/O must stay on the worker.
pub fn on_main<T: Send>(work: impl FnOnce() -> T + Send) -> T {
    if MainThreadMarker::new().is_some() {
        return work();
    }
    let mut result = None;
    DispatchQueue::main().exec_sync(|| {
        result = Some(autoreleasepool(|_| work()));
    });
    result.expect("synchronous pasteboard operation")
}

pub fn text() -> Result<String, String> {
    on_main(|| read_text(&NSPasteboard::generalPasteboard()))
}

pub fn change_count() -> u64 {
    on_main(|| NSPasteboard::generalPasteboard().changeCount() as u64)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Content {
    Files,
    Image,
    Text,
    Private,
    Other,
}

// Finder advertises a plain-text fallback alongside file URLs. Never sync
// that fallback as text, even if the peer has not been granted file access.
fn classify(private: bool, files: bool, text: bool, image: bool) -> Content {
    if private {
        Content::Private
    } else if files {
        Content::Files
    } else if text {
        Content::Text
    } else if image {
        Content::Image
    } else {
        Content::Other
    }
}

/// Inspect available formats without reading any files, pixels or strings.
pub fn content() -> (u64, Content) {
    on_main(|| inspect(&NSPasteboard::generalPasteboard()))
}

fn inspect(board: &NSPasteboard) -> (u64, Content) {
    let revision = board.changeCount() as u64;
    let kind = board.types().map_or(Content::Other, |types| {
        let private = types.containsObject(ns_string!("org.nspasteboard.ConcealedType"))
            || types.containsObject(ns_string!("org.nspasteboard.TransientType"));
        // SAFETY: all four type identifiers are immutable AppKit constants.
        unsafe {
            classify(
                private,
                types.containsObject(NSPasteboardTypeFileURL),
                types.containsObject(NSPasteboardTypeString),
                types.containsObject(NSPasteboardTypePNG)
                    || types.containsObject(NSPasteboardTypeTIFF),
            )
        }
    });
    (revision, kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_remote_paste_uses_the_most_specific_permitted_representation() {
        assert_eq!(classify(false, true, true, true), Content::Files);
        assert_eq!(classify(false, false, true, true), Content::Text);
        assert_eq!(classify(false, false, false, true), Content::Image);
        assert_eq!(classify(true, true, true, true), Content::Private);
        assert_eq!(classify(false, false, false, false), Content::Other);
    }
}

fn read_text(board: &NSPasteboard) -> Result<String, String> {
    let before = board.changeCount();
    // SAFETY: AppKit's string pasteboard type is an immutable system constant.
    let text = board.stringForType(unsafe { NSPasteboardTypeString });
    if board.changeCount() != before {
        return Err("Clipboard changed while reading text".into());
    }
    Ok(text.map(|s| s.to_string()).unwrap_or_default())
}

pub fn image_bytes() -> Option<Vec<u8>> {
    on_main(|| {
        let board = NSPasteboard::generalPasteboard();
        // SAFETY: both type identifiers are immutable AppKit constants.
        let types = unsafe { [NSPasteboardTypePNG, NSPasteboardTypeTIFF] };
        types
            .into_iter()
            .find_map(|ty| board.dataForType(ty))
            .map(|data| data.to_vec())
    })
}

/// Exercise concurrent renderer/session requests without accessing the user's pasteboard.
#[cfg(debug_assertions)]
pub fn smoke_test() -> bool {
    use objc2_foundation::NSString;
    let name = on_main(|| NSPasteboard::pasteboardWithUniqueName().name().to_string());
    let passed = std::thread::scope(|scope| {
        let workers = (0..4)
            .map(|id| {
                scope.spawn({
                    let name = &name;
                    move || {
                        (0..128).all(|n| {
                            let sample = format!("TernDock {id} {n} 中文 🖥");
                            on_main(|| {
                                if MainThreadMarker::new().is_none() {
                                    return false;
                                }
                                let board =
                                    NSPasteboard::pasteboardWithName(&NSString::from_str(name));
                                board.clearContents();
                                // SAFETY: same system constant as read_text.
                                board.setString_forType(&NSString::from_str(&sample), unsafe {
                                    NSPasteboardTypeString
                                }) && read_text(&board).as_ref() == Ok(&sample)
                                    && {
                                        board.clearContents();
                                        read_text(&board).is_ok_and(|s| s.is_empty())
                                    }
                            })
                        })
                    }
                })
            })
            .collect::<Vec<_>>();
        workers
            .into_iter()
            .all(|worker| worker.join().unwrap_or(false))
    });
    on_main(|| {
        let board = NSPasteboard::pasteboardWithName(&NSString::from_str(&name));
        let formats = smoke_formats(&board);
        // SAFETY: release only the private board allocated above, after all workers exit.
        let _: () = unsafe { objc2::msg_send![&*board, releaseGlobally] };
        passed && formats
    })
}

// Empty representations are sufficient to exercise AppKit type selection
// and changeCount without touching the general pasteboard or any real file.
#[cfg(debug_assertions)]
fn smoke_formats(board: &NSPasteboard) -> bool {
    use objc2_foundation::NSData;
    let data = NSData::new();
    // SAFETY: these identifiers are immutable AppKit constants.
    let (file, png, text) = unsafe {
        (NSPasteboardTypeFileURL, NSPasteboardTypePNG, NSPasteboardTypeString)
    };
    for (ty, kind) in [(file, Content::Files), (png, Content::Image)] {
        let mut previous = None;
        for _ in 0..2 {
            board.clearContents();
            if !board.setData_forType(Some(&data), ty) {
                return false;
            }
            let (revision, observed) = inspect(board);
            if observed != kind || previous == Some(revision) || inspect(board) != (revision, kind) {
                return false;
            }
            previous = Some(revision);
        }
    }
    board.clearContents();
    board.setString_forType(ns_string!("Example"), text)
        && board.setData_forType(Some(&data), ns_string!("org.nspasteboard.ConcealedType"))
        && inspect(board).1 == Content::Private
}
