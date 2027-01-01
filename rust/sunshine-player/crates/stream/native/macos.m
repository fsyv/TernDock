// SPDX-License-Identifier: GPL-3.0-or-later
// All UI work runs on the main queue. The network workers only publish the
// latest decoded pixel buffer. A minimized window never stalls the decoder.
#import <AppKit/AppKit.h>
#import <AVFoundation/AVFoundation.h>
#import <VideoToolbox/VideoToolbox.h>
#import <CoreImage/CoreImage.h>
#import <objc/runtime.h>
#include <math.h>

@class TDStream;
// Only the foreground stream may own the process-wide cursor association.
static __weak TDStream *mouseOwner;

@interface TDStream : NSObject {
@public
    CMVideoFormatDescriptionRef format;
    VTDecompressionSessionRef decoder;
    CVPixelBufferRef latest;
    uint64_t decoded, lastEnqueued, submitted;
    BOOL scheduled;
    BOOL retryPending;
    NSUInteger retries;
    BOOL queryingMetrics;
    uint64_t metrics[3];
    BOOL closing;
    BOOL hardware;
    int pendingAudio;
    NSUInteger audioGeneration;
}
@property(nonatomic) AVSampleBufferDisplayLayer *display;
@property(nonatomic) CALayer *viewport;
@property(nonatomic) AVAudioEngine *engine;
@property(nonatomic) AVAudioPlayerNode *player;
@property(nonatomic) AVAudioConverter *audio;
@property(nonatomic) AVAudioCompressedBuffer *packet;
@property(nonatomic, strong) id windowKeyMonitor;
@property(nonatomic) uint64_t captureID;
@property(nonatomic, strong) id windowBlurObserver;
@end

@implementation TDStream
- (void)releaseMouse {
    if (mouseOwner != self) return;
    mouseOwner = nil;
    _captureID = 0;
    CGAssociateMouseAndMouseCursorPosition(true);
    [NSCursor unhide];
}
- (void)stopWindowKeys {
    [self releaseMouse];
    if (_windowKeyMonitor) [NSEvent removeMonitor:_windowKeyMonitor];
    _windowKeyMonitor = nil;
    if (_windowBlurObserver) [NSNotificationCenter.defaultCenter removeObserver:_windowBlurObserver];
    _windowBlurObserver = nil;
}
- (void)dealloc {
    if (decoder) {
        VTDecompressionSessionInvalidate(decoder);
        CFRelease(decoder);
    }
    if (format) CFRelease(format);
    CVPixelBufferRelease(latest);
}
- (CVPixelBufferRef)copyFrame {
    @synchronized (self) {
        return CVPixelBufferRetain(latest);
    }
}
- (void)present {
    CVPixelBufferRef frame;
    uint64_t sequence;
    @synchronized (self) {
        scheduled = NO;
        if (closing || !_display.superlayer || !_viewport.superlayer || !latest) return;
        frame = CVPixelBufferRetain(latest);
        sequence = decoded;
    }
    if (_display.status == AVQueuedSampleBufferRenderingStatusFailed || _display.requiresFlushToResumeDecoding) {
        [_display flush];
    }
    // An idle desktop can stop sending immediately after a restore or resize.
    // Retry the newest buffer only. Never retain a queue of missed frames.
    if (!_display.readyForMoreMediaData) {
        CVPixelBufferRelease(frame);
        if (!retryPending && retries < 8) {
            int64_t delay = (8 << MIN(retries, 4)) * NSEC_PER_MSEC;
            retries++;
            retryPending = YES;
            dispatch_after(dispatch_time(DISPATCH_TIME_NOW, delay), dispatch_get_main_queue(), ^{
                self->retryPending = NO;
                if (self->retries) [self present];
            });
        }
        return;
    }
    retries = 0;
    CMVideoFormatDescriptionRef desc = NULL;
    CMSampleBufferRef sample = NULL;
    CMSampleTimingInfo time = {kCMTimeInvalid, kCMTimeZero, kCMTimeInvalid};
    if (!CMVideoFormatDescriptionCreateForImageBuffer(NULL, frame, &desc) &&
        !CMSampleBufferCreateReadyWithImageBuffer(NULL, frame, desc, &time, &sample)) {
        CFArrayRef attachments = CMSampleBufferGetSampleAttachmentsArray(sample, true);
        CFMutableDictionaryRef item = (CFMutableDictionaryRef)CFArrayGetValueAtIndex(attachments, 0);
        CFDictionarySetValue(item, kCMSampleAttachmentKey_DisplayImmediately, kCFBooleanTrue);
        [_display enqueueSampleBuffer:sample];
        // Resizing or moving a window can enqueue the same frame again.
        @synchronized (self) {
            if (sequence != lastEnqueued) {
                lastEnqueued = sequence;
                submitted++;
            }
        }
        CFRelease(sample);
    }
    if (desc) CFRelease(desc);
    CVPixelBufferRelease(frame);
}
- (void)publish:(CVPixelBufferRef)image {
    @synchronized (self) {
        if (closing) return;
        CVPixelBufferRelease(latest);
        latest = CVPixelBufferRetain(image);
        decoded++;
        if (scheduled) return;
        scheduled = YES;
    }
    dispatch_async(dispatch_get_main_queue(), ^{ [self present]; });
}
@end

void *td_media_new(void) {
    return (__bridge_retained void *)[TDStream new];
}

uint64_t td_media_decoded(void *ptr) {
    TDStream *stream = (__bridge TDStream *)ptr;
    @synchronized (stream) { return stream->decoded; }
}

uint64_t td_media_submitted(void *ptr) {
    TDStream *stream = (__bridge TDStream *)ptr;
    @synchronized (stream) { return stream->submitted; }
}

// Return the latest completed measurement without blocking decode on AppKit.
// These are display-layer counters, not an observation of physical scanout.
bool td_media_metrics(void *ptr, uint64_t *out) {
    if (@available(macOS 14.4, *)) {
        TDStream *stream = (__bridge TDStream *)ptr;
        @synchronized (stream) {
            if (stream->closing) return false;
            memcpy(out, stream->metrics, sizeof(stream->metrics));
            if (stream->queryingMetrics) return out[0] != 0;
            stream->queryingMetrics = YES;
        }
        dispatch_async(dispatch_get_main_queue(), ^{
            AVSampleBufferVideoRenderer *renderer = stream.display.sampleBufferRenderer;
            if (!renderer || !stream.viewport.superlayer) {
                @synchronized (stream) { stream->queryingMetrics = NO; }
                return;
            }
            [renderer loadVideoPerformanceMetricsWithCompletionHandler:^(AVVideoPerformanceMetrics *m) {
                @synchronized (stream) {
                    stream->queryingMetrics = NO;
                    if (stream->closing || !m || m.totalNumberOfFrames <= 0 ||
                        m.numberOfDroppedFrames < 0 || m.numberOfDroppedFrames > m.totalNumberOfFrames) return;
                    stream->metrics[0] = (uint64_t)(NSProcessInfo.processInfo.systemUptime * 1000000.);
                    stream->metrics[1] = m.totalNumberOfFrames;
                    stream->metrics[2] = m.numberOfDroppedFrames;
                }
            }];
        });
        return out[0] != 0;
    }
    return false;
}

void td_media_free(void *ptr) {
    @autoreleasepool {
        TDStream *stream = (__bridge_transfer TDStream *)ptr;
        @synchronized (stream) { stream->closing = YES; }
        [stream.player stop];
        [stream.engine stop];
        dispatch_async(dispatch_get_main_queue(), ^{
            [stream stopWindowKeys];
            [stream.viewport removeFromSuperlayer];
            [stream.display flushAndRemoveImage];
        });
    }
}

// AppKit consumes Edit menu equivalents before the WKWebView keydown.
// In games it can take Escape away from the player. Monitor only this app.
// The callback belongs to a single stream generation and stays alive until
// any outstanding main-queue work and the monitor have both let it go.
@interface TDWindowKeys : NSObject {
@public
    void *context;
    void (*destroy)(void *);
}
@end

@implementation TDWindowKeys
- (void)dealloc {
    if (context) destroy(context);
}
@end

// Leave native controls, active IME composition and all other equivalents
// (including application switch, close and quit) with macOS.
static BOOL streamResponder(NSResponder *responder) {
    return [responder isKindOfClass:NSClassFromString(@"WKWebView")] &&
        (![responder respondsToSelector:@selector(hasMarkedText)] ||
         ![(id<NSTextInputClient>)responder hasMarkedText]);
}

static uint8_t editorShortcut(NSEvent *event, NSResponder *responder) {
    NSEventModifierFlags flags = event.modifierFlags;
    if (event.type != NSEventTypeKeyDown || !(flags & NSEventModifierFlagCommand)
        || (flags & (NSEventModifierFlagControl | NSEventModifierFlagOption | NSEventModifierFlagFunction)))
        return 0;
    if (!streamResponder(responder)) return 0;
    NSString *letter = event.charactersIgnoringModifiers.uppercaseString;
    if (letter.length != 1) return 0;
    unichar key = [letter characterAtIndex:0];
    if (key == 'Z') return 'Z';
    if (flags & NSEventModifierFlagShift) return 0;
    switch (key) {
        case 'A': case 'X': case 'C': case 'V': return (uint8_t)key;
        default: return 0;
    }
}

// Use AppKit deltas while the OS pointer stays over the video. WebKit
// pointer lock can fail even on the original button click in a WKWebView.
static BOOL captureMouse(TDStream *stream) {
    NSWindow *window = NSApp.keyWindow;
    NSView *view = window.contentView;
    if (mouseOwner || !NSApp.active || !window.visible || window.miniaturized ||
        window.attachedSheet || NSApp.modalWindow || !streamResponder(window.firstResponder) ||
        !view.layer || stream.viewport.superlayer != view.layer || stream.viewport.hidden) return NO;
    NSRect rect = NSIntersectionRect(view.bounds, stream.viewport.frame);
    if (NSIsEmptyRect(rect)) return NO;
    NSPoint center = [view convertPoint:NSMakePoint(NSMidX(rect), NSMidY(rect)) toView:nil];
    NSPoint screen = [window convertPointToScreen:center];
    CGPoint target = CGPointMake(screen.x, NSMaxY(NSScreen.screens.firstObject.frame) - screen.y);
    if (CGAssociateMouseAndMouseCursorPosition(false) != kCGErrorSuccess) return NO;
    mouseOwner = stream;
    [NSCursor hide];
    if (CGWarpMouseCursorPosition(target) == kCGErrorSuccess) return YES;
    [stream releaseMouse];
    return NO;
}

void td_media_window_keys(void *ptr, bool escape, bool edit, uint64_t capture, void *context,
                          bool (*move)(void *, int16_t, int16_t),
                          bool (*sendKey)(void *, uint8_t, bool, uint8_t), void (*destroy)(void *)) {
    @autoreleasepool {
        TDStream *stream = (__bridge TDStream *)ptr;
        TDWindowKeys *target = [TDWindowKeys new];
        target->context = context;
        target->destroy = destroy;
        dispatch_async(dispatch_get_main_queue(), ^{
            if (capture && mouseOwner == stream && stream.captureID == capture) return;
            [stream stopWindowKeys];
            if (!target->context) return;
            @synchronized (stream) { if (stream->closing) return; }
            __weak TDStream *weakStream = stream;
            if (capture) {
                BOOL locked = captureMouse(stream);
                if (locked) stream.captureID = capture;
                if (!sendKey(context, 2, locked, 0) || !locked) {
                    [stream releaseMouse];
                    return;
                }
            }
            __block double dx = 0, dy = 0;
            __block unsigned short commandTap = 0;
            __block BOOL pressed = NO;
            __block BOOL resigned = NO;
            // The WebView can be throttled during a Space change. Release
            // held input as soon as this stream's window loses key status.
            stream.windowBlurObserver = [NSNotificationCenter.defaultCenter
                addObserverForName:NSWindowDidResignKeyNotification object:nil queue:nil
                usingBlock:^(NSNotification *note) {
                    TDStream *owner = weakStream;
                    NSWindow *window = note.object;
                    if (resigned || !owner.viewport.superlayer ||
                        owner.viewport.superlayer != window.contentView.layer) return;
                    resigned = YES;
                    [owner releaseMouse];
                    sendKey(target->context, capture ? 1 : 0, false, 0); // zero is reserved for blur
                }];
            NSEventMask motion = NSEventMaskMouseMoved | NSEventMaskLeftMouseDragged |
                NSEventMaskRightMouseDragged | NSEventMaskOtherMouseDragged;
            NSEventMask click = NSEventMaskLeftMouseDown | NSEventMaskRightMouseDown |
                NSEventMaskOtherMouseDown | NSEventMaskScrollWheel;
            NSEventMask mask = NSEventMaskKeyDown | NSEventMaskKeyUp | NSEventMaskFlagsChanged | click;
            stream.windowKeyMonitor = [NSEvent addLocalMonitorForEventsMatchingMask:mask | (capture ? motion : 0)
                handler:^NSEvent *(NSEvent *event) {
                    if ((1ULL << event.type) & click) {
                        commandTap = 0;
                        return event;
                    }
                    if ((1ULL << event.type) & motion) {
                        TDStream *current = weakStream;
                        if (resigned || !current || current != mouseOwner) return event;
                        NSWindow *window = NSApp.keyWindow;
                        if (!NSApp.active || !window || window != event.window || window.attachedSheet ||
                            NSApp.modalWindow || current.viewport.hidden || !current.viewport.superlayer ||
                            current.viewport.superlayer != window.contentView.layer) {
                            [current releaseMouse];
                            resigned = YES;
                            sendKey(context, 1, false, 0);
                            return event;
                        }
                        dx += event.deltaX;
                        dy += event.deltaY;
                        int16_t x = fmax(INT16_MIN, fmin(INT16_MAX, trunc(dx)));
                        int16_t y = fmax(INT16_MIN, fmin(INT16_MAX, trunc(dy)));
                        if ((x || y) && move(context, x, y)) {
                            dx -= x;
                            dy -= y;
                        }
                        return nil;
                    }
                    // WKWebView may not deliver modifier-only chords as DOM
                    // keydowns. Keep a local exit even with the pointer locked.
                    NSEventModifierFlags flags = event.modifierFlags;
                    NSEventModifierFlags chord = flags & (NSEventModifierFlagControl | NSEventModifierFlagOption |
                        NSEventModifierFlagShift | NSEventModifierFlagCommand);
                    // Observe before the Edit menu consumes Cmd+C/V etc. A tap
                    // requires a complete, uninterrupted pair in this window.
                    unsigned short pending = commandTap;
                    commandTap = 0;
                    if (escape && !resigned && event.type == NSEventTypeFlagsChanged &&
                        (event.keyCode == 54 || event.keyCode == 55)) {
                        NSWindow *key = NSApp.keyWindow;
                        TDStream *current = weakStream;
                        if (key && NSApp.active && key.visible && !key.attachedSheet && !NSApp.modalWindow &&
                            !current.viewport.hidden && current.viewport.superlayer &&
                            current.viewport.superlayer == key.contentView.layer && streamResponder(key.firstResponder)) {
                            if (!pending && chord == NSEventModifierFlagCommand) commandTap = event.keyCode;
                            if (pending == event.keyCode && !chord) sendKey(context, 3, false, 0);
                        }
                    }
                    NSEventModifierFlags base = NSEventModifierFlagControl | NSEventModifierFlagOption;
                    BOOL release = escape && (
                        (event.type == NSEventTypeFlagsChanged && chord == (base | NSEventModifierFlagShift) &&
                         (event.keyCode == 56 || (event.keyCode >= 58 && event.keyCode <= 62))) ||
                        (event.type == NSEventTypeKeyDown && event.keyCode == 5 && chord == base)); // Ctrl+Option+G
                    if (!release && event.type == NSEventTypeFlagsChanged) return event;
                    BOOL isEscape = event.keyCode == 53; // kVK_Escape
                    if (resigned || (!release && (isEscape ? !escape : !edit))) return event;
                    NSWindow *window = event.window;
                    TDStream *owner = weakStream;
                    if (!owner || !NSApp.active || !window || window != NSApp.keyWindow ||
                        window.attachedSheet || NSApp.modalWindow || !window.visible || window.miniaturized ||
                        owner.viewport.hidden || !owner.viewport.superlayer ||
                        owner.viewport.superlayer != window.contentView.layer) return event;
                    BOOL down = event.type == NSEventTypeKeyDown;
                    if (release) {
                        if (![window.firstResponder isKindOfClass:NSClassFromString(@"WKWebView")]) return event;
                        [owner releaseMouse];
                        if (!sendKey(target->context, 1, false, 0)) return event;
                        resigned = YES;
                        return nil;
                    }
                    if (!isEscape) {
                        uint8_t key = editorShortcut(event, window.firstResponder);
                        if (!key) return event;
                        if (event.isARepeat) return nil;
                        // One packet covers the complete chord. Suppress the original
                        // so the menu and DOM handlers cannot apply it a second time.
                        return sendKey(target->context, key, true,
                            flags & NSEventModifierFlagShift ? 1 : 0) ? nil : event;
                    }
                    // Consume the physical press before AppKit can leave full
                    // screen or WebKit can discard pointer lock. Never steal
                    // Escape from marked text or a native responder.
                    if (down && ((flags & NSEventModifierFlagCommand) ||
                                 !streamResponder(window.firstResponder))) return event;
                    if (down && event.isARepeat) return pressed ? nil : event;
                    if (!down && !pressed) return event;
                    uint8_t modifiers = (flags & NSEventModifierFlagShift ? 1 : 0) |
                        (flags & NSEventModifierFlagControl ? 2 : 0) | (flags & NSEventModifierFlagOption ? 4 : 0);
                    if (!sendKey(target->context, 27, down, modifiers)) return event;
                    pressed = down;
                    return nil;
                }];
        });
    }
}

// The parent is an opaque Tauri NSWindow identity. Never dereference it;
// identify a still-live AppKit window before attaching a non-interactive layer.
static NSWindow *lookupWindow(intptr_t parent) {
    if (parent) for (NSWindow *candidate in NSApp.windows) {
        if ((intptr_t)(__bridge void *)candidate == parent) return candidate;
    }
    return nil;
}

// Keep the source immediately behind its closing game. Let AppKit choose
// the next key window, without raising a hidden app or switching Spaces.
void td_order_launcher(intptr_t closing, intptr_t source) {
    if (!NSThread.isMainThread || !NSApp.isActive) return;
    NSWindow *game = lookupWindow(closing);
    NSWindow *launcher = lookupWindow(source);
    if (!game || !launcher || game == launcher || !game.isKeyWindow
        || !launcher.isVisible || launcher.isMiniaturized || !launcher.isOnActiveSpace
        || launcher.attachedSheet || game.attachedSheet || NSApp.modalWindow) return;
    [launcher orderWindow:NSWindowBelow relativeTo:game.windowNumber];
}

// AppKit omits borderless players from the Window menu. Keep the entry tied
// to the NSWindow across stream restarts, including programmatic closes.
void td_player_window_menu(intptr_t parent, bool opening) {
    if (!NSThread.isMainThread) return;
    NSWindow *window = lookupWindow(parent);
    if (!window || !NSApp.windowsMenu) return;
    static char observerKey;
    if (!objc_getAssociatedObject(window, &observerKey)) {
        // A catalog refresh can precede the popup claim or arrive after close.
        if (!opening || (window.styleMask & NSWindowStyleMaskTitled)) return;
        id observer = [NSNotificationCenter.defaultCenter
            addObserverForName:NSWindowWillCloseNotification object:window queue:nil
            usingBlock:^(NSNotification *note) {
                NSWindow *closing = note.object;
                id token = objc_getAssociatedObject(closing, &observerKey);
                if (token) [NSNotificationCenter.defaultCenter removeObserver:token];
                objc_setAssociatedObject(closing, &observerKey, nil, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
                [NSApp removeWindowsItem:closing];
            }];
        objc_setAssociatedObject(window, &observerKey, observer, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
        window.excludedFromWindowsMenu = NO;
    }
    // Titles can collide. Let AppKit own selection, ordering and restoration.
    for (NSMenuItem *item in NSApp.windowsMenu.itemArray) {
        if (item.target != window || item.action != @selector(makeKeyAndOrderFront:)) continue;
        if (![item.title isEqualToString:window.title])
            [NSApp changeWindowsItem:window title:window.title filename:NO];
        return;
    }
    [NSApp addWindowsItem:window title:window.title filename:NO];
}

bool td_screen_mode(intptr_t parent, uint32_t *mode) {
    void (^read)(void) = ^{
        NSScreen *screen = lookupWindow(parent).screen;
        if (!screen) return;
        NSRect pixels = [screen convertRectToBacking:screen.frame];
        mode[0] = (uint32_t)pixels.size.width;
        mode[1] = (uint32_t)pixels.size.height;
        mode[2] = (uint32_t)screen.maximumFramesPerSecond;
    };
    if (NSThread.isMainThread) read();
    else dispatch_sync(dispatch_get_main_queue(), read);
    return mode[0] && mode[1];
}

// The player is a layer, not a separate NSWindow. Test the owning window
// first and then the very same viewport and nested masks used to present it.
bool td_media_drag_hit(void *ptr, intptr_t parent, int32_t *hit) {
    @autoreleasepool {
        TDStream *stream = (__bridge TDStream *)ptr;
        __block BOOL found = NO;
        void (^read)(void) = ^{
            NSWindow *window = lookupWindow(parent);
            NSView *view = window.contentView;
            CALayer *viewport = stream.viewport;
            if (!window || !view.layer || !viewport || viewport.hidden ||
                viewport.superlayer != view.layer || ![window isVisible] || [window isMiniaturized] ||
                [window ignoresMouseEvents] || ![NSApp isActive]) return;
            NSPoint screen = NSEvent.mouseLocation;
            if ([NSWindow windowNumberAtPoint:screen belowWindowWithWindowNumber:0] != window.windowNumber) return;
            NSPoint inView = [view convertPoint:[window convertPointFromScreen:screen] fromView:nil];
            CGPoint p = [viewport convertPoint:inView fromLayer:view.layer];
            if (!CGRectContainsPoint(viewport.bounds, p)) return;
            for (CALayer *m = viewport.mask; m; m = m.mask) {
                if (![m isKindOfClass:CAShapeLayer.class]) return;
                CGPathRef path = ((CAShapeLayer *)m).path;
                if (!path || !CGPathContainsPoint(path, NULL, p, true)) return;
            }
            CGFloat scale = window.backingScaleFactor;
            hit[0] = (int32_t)floor(p.x * scale);
            hit[1] = (int32_t)floor((view.isFlipped ? p.y : viewport.bounds.size.height-p.y) * scale);
            hit[2] = (int32_t)round(viewport.bounds.size.width * scale);
            hit[3] = (int32_t)round(viewport.bounds.size.height * scale);
            found = YES;
        };
        if (NSThread.isMainThread) read();
        else dispatch_sync(dispatch_get_main_queue(), read);
        return found;
    }
}

void td_media_place(void *ptr, intptr_t parent, const int32_t *rect, const int32_t *holes,
                    size_t count, int scaling) {
    @autoreleasepool {
        TDStream *stream = (__bridge TDStream *)ptr;
        NSData *boxes = [NSData dataWithBytes:holes length:count * 5 * sizeof(int32_t)];
        CGRect bounds = CGRectMake(rect[0], rect[1], rect[2], rect[3]);
        dispatch_async(dispatch_get_main_queue(), ^{
            NSWindow *window = lookupWindow(parent);
            NSView *view = window.contentView;
            @synchronized (stream) {
                if (stream->closing) return;
            }
            if (!view || CGRectIsEmpty(bounds)) {
                [stream releaseMouse];
                [stream.viewport removeFromSuperlayer];
                return;
            }
            view.wantsLayer = YES;
            if (!stream.viewport) {
                stream.viewport = [CALayer layer];
                stream.viewport.masksToBounds = YES;
                stream.viewport.zPosition = 1000;
                stream.display = [AVSampleBufferDisplayLayer layer];
                [stream.viewport addSublayer:stream.display];
            }
            [CATransaction begin];
            [CATransaction setDisableActions:YES];
            CGFloat scale = window.backingScaleFactor;
            CGRect box = CGRectApplyAffineTransform(bounds, CGAffineTransformMakeScale(1/scale, 1/scale));
            if (!view.isFlipped) box.origin.y = view.bounds.size.height - CGRectGetMaxY(box);
            stream.viewport.frame = box;
            stream.viewport.contentsScale = scale;
            stream.display.contentsScale = scale;
            stream.display.frame = stream.viewport.bounds;
            stream.display.videoGravity = scaling == 1 ? AVLayerVideoGravityResize : AVLayerVideoGravityResizeAspect;
            if (scaling == 2) {
                CVPixelBufferRef frame = [stream copyFrame];
                if (frame) {
                    CGFloat width = CVPixelBufferGetWidth(frame)/scale;
                    CGFloat height = CVPixelBufferGetHeight(frame)/scale;
                    stream.display.frame = CGRectMake((box.size.width-width)/2, (box.size.height-height)/2, width, height);
                    CVPixelBufferRelease(frame);
                }
            }
            // Chained masks intersect instead of toggling visibility twice
            // where two dropdowns overlap.
            CALayer *masked = stream.viewport;
            masked.mask = nil;
            for (size_t i=0; i<count; ++i) {
                const int32_t *r = (const int32_t *)boxes.bytes + i*5;
                CGRect hole = CGRectMake((r[0]-bounds.origin.x)/scale, (r[1]-bounds.origin.y)/scale,
                                         r[2]/scale, r[3]/scale);
                if (!view.isFlipped) hole.origin.y = box.size.height - CGRectGetMaxY(hole);
                if (!CGRectIntersectsRect(stream.viewport.bounds, hole)) continue;
                CGMutablePathRef path = CGPathCreateMutable();
                CGPathAddRect(path, NULL, stream.viewport.bounds);
                CGFloat radius = r[4] / scale;
                if (radius > 0) {
                    CGPathAddRoundedRect(path, NULL, hole, radius, radius);
                } else {
                    CGPathAddRect(path, NULL, hole);
                }
                CAShapeLayer *mask = [CAShapeLayer layer];
                mask.frame = stream.viewport.bounds;
                mask.path = path;
                mask.fillRule = kCAFillRuleEvenOdd;
                CGPathRelease(path);
                masked.mask = mask;
                masked = mask;
            }
            if (stream.viewport.superlayer != view.layer) {
                [stream.viewport removeFromSuperlayer];
                [view.layer addSublayer:stream.viewport];
            }
            [CATransaction commit];
            stream->retries = 0;
            [stream present];
        });
    }
}

bool td_media_supports_av1(void) {
    return VTIsHardwareDecodeSupported(kCMVideoCodecType_AV1);
}

bool td_media_supports_hevc(void) {
    return VTIsHardwareDecodeSupported(kCMVideoCodecType_HEVC);
}

// Consumes the retained format description, including on failure.
static BOOL configureFormat(TDStream *stream, CMVideoFormatDescriptionRef desc, bool hardware) {
    if (stream->decoder && CMFormatDescriptionEqual(desc, stream->format)) {
        CFRelease(desc);
        return YES;
    }
    CMVideoDimensions dimensions = CMVideoFormatDescriptionGetDimensions(desc);
    if (dimensions.width < 1 || dimensions.height < 1 || dimensions.width > 8192 || dimensions.height > 8192) {
        CFRelease(desc);
        return NO;
    }
    if (stream->decoder) {
        VTDecompressionSessionInvalidate(stream->decoder);
        CFRelease(stream->decoder);
        stream->decoder = NULL;
    }
    if (stream->format) CFRelease(stream->format);
    stream->format = desc;
    NSDictionary *spec = CMFormatDescriptionGetMediaSubType(desc) == kCMVideoCodecType_AV1
        ? @{(__bridge NSString *)kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder: @YES}
        : @{(__bridge NSString *)kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder: @(hardware)};
    NSDictionary *attrs = @{(__bridge NSString *)kCVPixelBufferMetalCompatibilityKey: @YES,
                            (__bridge NSString *)kCVPixelBufferIOSurfacePropertiesKey: @{}};
    if (VTDecompressionSessionCreate(NULL, desc, (__bridge CFDictionaryRef)spec,
                                     (__bridge CFDictionaryRef)attrs, NULL, &stream->decoder)) return NO;
    VTSessionSetProperty(stream->decoder, kVTDecompressionPropertyKey_RealTime, kCFBooleanTrue);
    CFTypeRef enabled = NULL;
    VTSessionCopyProperty(stream->decoder, kVTDecompressionPropertyKey_UsingHardwareAcceleratedVideoDecoder,
                          NULL, &enabled);
    stream->hardware = enabled && CFEqual(enabled, kCFBooleanTrue);
    if (enabled) CFRelease(enabled);
    return YES;
}

static BOOL configure(TDStream *stream, const uint8_t *vps, size_t nv, const uint8_t *sps, size_t ns, const uint8_t *pps, size_t np, bool hardware) {
    const uint8_t *sets[] = {vps, sps, pps};
    size_t sizes[] = {nv, ns, np};
    CMVideoFormatDescriptionRef desc = NULL;
    OSStatus status = nv
        ? CMVideoFormatDescriptionCreateFromHEVCParameterSets(NULL, 3, sets, sizes, 4, NULL, &desc)
        : CMVideoFormatDescriptionCreateFromH264ParameterSets(NULL, 2, sets+1, sizes+1, 4, &desc);
    if (status || !desc) return NO;
    return configureFormat(stream, desc, hardware);
}

// Synchronous VideoToolbox decode keeps the caller-owned AVCC packet alive
// until the output callback returns. There are no delayed/B frames in GameStream.
int td_media_decode(void *ptr, const uint8_t *vps, size_t nv, const uint8_t *sps, size_t ns, const uint8_t *pps, size_t np,
                    const uint8_t *packet, size_t length, bool hardware, uint32_t *info) {
    @autoreleasepool {
        TDStream *stream = (__bridge TDStream *)ptr;
        if (ns && np && !configure(stream, vps, nv, sps, ns, pps, np, hardware)) return 0;
        if (!stream->decoder || !length) return 0;
        CMBlockBufferRef block = NULL;
        CMSampleBufferRef sample = NULL;
        if (CMBlockBufferCreateWithMemoryBlock(NULL, (void *)packet, length, kCFAllocatorNull, NULL,
                                               0, length, 0, &block)) return 0;
        OSStatus status = CMSampleBufferCreateReady(NULL, block, stream->format, 1, 0, NULL, 1, &length, &sample);
        CFRelease(block);
        if (status != noErr) return 0;
        __block BOOL decoded = NO;
        status = VTDecompressionSessionDecodeFrameWithOutputHandler(stream->decoder, sample, 0, NULL,
            ^(OSStatus result, VTDecodeInfoFlags flags, CVImageBufferRef image, CMTime pts, CMTime duration) {
                if (!result && image) {
                    info[0] = (uint32_t)CVPixelBufferGetWidth(image);
                    info[1] = (uint32_t)CVPixelBufferGetHeight(image);
                    info[2] = stream->hardware;
                    [stream publish:image];
                    decoded = YES;
                }
            });
        CFRelease(sample);
        return status == noErr && decoded;
    }
}

int td_media_decode_av1(void *ptr, const uint8_t *record, size_t size, uint32_t width, uint32_t height,
                        const uint8_t *packet, size_t length, uint32_t *info) {
    @autoreleasepool {
        TDStream *stream = (__bridge TDStream *)ptr;
        if (size) {
            NSData *av1c = [NSData dataWithBytes:record length:size];
            NSDictionary *extensions = @{
                (__bridge NSString *)kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms: @{@"av1C": av1c}
            };
            CMVideoFormatDescriptionRef desc = NULL;
            if (CMVideoFormatDescriptionCreate(NULL, kCMVideoCodecType_AV1, width, height,
                    (__bridge CFDictionaryRef)extensions, &desc) || !desc) return 0;
            if (!configureFormat(stream, desc, true)) return 0;
        }
        if (!stream->format || CMFormatDescriptionGetMediaSubType(stream->format) != kCMVideoCodecType_AV1) return 0;
        return td_media_decode(ptr, NULL, 0, NULL, 0, NULL, 0, packet, length, true, info);
    }
}

static CIContext *td_image_context(void) {
    static CIContext *context;
    static dispatch_once_t once;
    dispatch_once(&once, ^{ context = [CIContext context]; });
    return context;
}

// VideoToolbox may publish compressed surfaces. Reduce on the GPU and read
// one pixel, without locking the decoder buffer or encoding a screenshot.
bool td_media_is_black(void *ptr) {
    @autoreleasepool {
        TDStream *stream = (__bridge TDStream *)ptr;
        CVPixelBufferRef frame = [stream copyFrame];
        if (!frame) return false;
        CIImage *image = [CIImage imageWithCVPixelBuffer:frame];
        CVPixelBufferRelease(frame);
        if (!image || CGRectIsEmpty(image.extent)) return false;
        CIImage *maximum = [image imageByApplyingFilter:@"CIAreaMaximum"
            withInputParameters:@{kCIInputExtentKey: [CIVector vectorWithCGRect:image.extent]}];
        if (!maximum) return false;
        uint8_t rgba[4] = {0};
        CGColorSpaceRef space = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
        [td_image_context() render:maximum toBitmap:rgba rowBytes:4
            bounds:CGRectMake(0, 0, 1, 1) format:kCIFormatRGBA8 colorSpace:space];
        CGColorSpaceRelease(space);
        return rgba[3] == 255 && rgba[0] <= 8 && rgba[1] <= 8 && rgba[2] <= 8;
    }
}

uint8_t *td_media_snapshot(void *ptr, size_t *size) {
    @autoreleasepool {
        TDStream *stream = (__bridge TDStream *)ptr;
        CVPixelBufferRef frame = [stream copyFrame];
        if (!frame) return NULL;
        CIImage *image = [CIImage imageWithCVPixelBuffer:frame];
        CGColorSpaceRef space = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
        NSData *png = [td_image_context() PNGRepresentationOfImage:image format:kCIFormatRGBA8 colorSpace:space options:@{}];
        CGColorSpaceRelease(space);
        CVPixelBufferRelease(frame);
        if (!png.length || png.length > 64*1024*1024) return NULL;
        uint8_t *bytes = malloc(png.length);
        if (!bytes) return NULL;
        [png getBytes:bytes length:png.length];
        *size = png.length;
        return bytes;
    }
}

bool td_media_audio_setup(void *ptr, uint32_t samples) {
    @try { @autoreleasepool {
        TDStream *stream = (__bridge TDStream *)ptr;
        @synchronized (stream) {
            ++stream->audioGeneration;
            stream->pendingAudio = 0;
        }
        [stream.player stop];
        [stream.engine stop];
        stream.player = nil;
        stream.engine = nil;
        stream.audio = nil;
        stream.packet = nil;
        if (!samples) return true;
        AudioStreamBasicDescription format = {.mSampleRate=48000, .mFormatID=kAudioFormatOpus,
            .mChannelsPerFrame=2, .mFramesPerPacket=samples};
        AVAudioFormat *opus = [[AVAudioFormat alloc] initWithStreamDescription:&format];
        AVAudioFormat *pcm = [[AVAudioFormat alloc] initStandardFormatWithSampleRate:48000 channels:2];
        if (!opus || !pcm) return false;
        stream.audio = [[AVAudioConverter alloc] initFromFormat:opus toFormat:pcm];
        if (!stream.audio) return false;
        stream.packet = [[AVAudioCompressedBuffer alloc] initWithFormat:opus packetCapacity:1 maximumPacketSize:4096];
        if (!stream.packet) return false;
        stream.engine = [AVAudioEngine new];
        stream.player = [AVAudioPlayerNode new];
        [stream.engine attachNode:stream.player];
        [stream.engine connect:stream.player to:stream.engine.mainMixerNode format:pcm];
        if (![stream.engine startAndReturnError:nil]) return false;
        [stream.player play];
        return true;
    }} @catch (NSException *exception) {
        // The default output can disappear while AVAudioEngine is starting.
        return false;
    }
}

// -1 output stopped, 0 malformed, 1 buffering, 2 silent PCM, 3 signal, 4 queue full.
int32_t td_media_audio(void *ptr, const uint8_t *bytes, size_t size, uint8_t volume) {
    @try { @autoreleasepool {
        TDStream *stream = (__bridge TDStream *)ptr;
        if (!stream.engine.running || !stream.player.playing) return -1;
        if (!size || size > 4096) return 0;
        stream.player.volume = volume/100.0f;
        AVAudioCompressedBuffer *packet = stream.packet;
        memcpy(packet.data, bytes, size);
        packet.packetCount = 1;
        packet.byteLength = (uint32_t)size;
        uint32_t samples = packet.format.streamDescription->mFramesPerPacket;
        if (packet.packetDescriptions) {
            packet.packetDescriptions[0] = (AudioStreamPacketDescription){0, samples, (uint32_t)size};
        }
        AVAudioPCMBuffer *pcm = [[AVAudioPCMBuffer alloc] initWithPCMFormat:stream.audio.outputFormat frameCapacity:samples];
        __block BOOL sent = NO;
        AVAudioConverterOutputStatus status = [stream.audio convertToBuffer:pcm error:nil
            withInputFromBlock:^AVAudioBuffer *(AVAudioPacketCount count, AVAudioConverterInputStatus *state) {
                if (sent) { *state = AVAudioConverterInputStatus_NoDataNow; return nil; }
                sent = YES;
                *state = AVAudioConverterInputStatus_HaveData;
                return packet;
            }];
        if (status == AVAudioConverterOutputStatus_Error) return 0;
        if (!pcm.frameLength) return 1;
        NSUInteger generation;
        AVAudioFrameCount frames = pcm.frameLength;
        @synchronized (stream) {
            // Drop late audio rather than steadily drifting behind live video.
            if (stream->pendingAudio >= 2400) return 4;
            stream->pendingAudio += frames;
            generation = stream->audioGeneration;
        }
        __weak TDStream *weakStream = stream;
        [stream.player scheduleBuffer:pcm completionHandler:^{
            TDStream *owner = weakStream;
            if (!owner) return;
            @synchronized (owner) {
                if (generation == owner->audioGeneration) owner->pendingAudio -= frames;
            }
        }];
        float *const *channels = pcm.floatChannelData;
        if (channels) for (AVAudioFrameCount i = 0; i < frames; ++i) {
            if (fabsf(channels[0][i]) > 0.0001f || fabsf(channels[1][i]) > 0.0001f) return 3;
        }
        return 2;
    }} @catch (NSException *exception) {
        return -1;
    }
}
