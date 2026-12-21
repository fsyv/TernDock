//! Share AppKit's main queue with WebKit and the Edit menu. Never retain
//! NSPasteboardItem across a change of owner or pass it to a worker.
use dispatch2::DispatchQueue;
use objc2::{MainThreadMarker, rc::autoreleasepool};
use objc2_app_kit::{
    NSPasteboard, NSPasteboardTypePNG, NSPasteboardTypeString, NSPasteboardTypeTIFF,
};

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
        // SAFETY: release only the private board allocated above, after all workers exit.
        let _: () = unsafe { objc2::msg_send![&*board, releaseGlobally] };
    });
    passed
}
