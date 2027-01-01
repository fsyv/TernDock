// Exercise only our own nonactivating test view. No system key events.
#import <Cocoa/Cocoa.h>
#import <WebKit/WebKit.h>

static void pump(void) {
    @autoreleasepool {
        [NSRunLoop.currentRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:.01]];
    }
}

static BOOL evaluate(WKWebView *web, NSString *script) {
    __block BOOL done = NO, result = NO;
    [web evaluateJavaScript:script completionHandler:^(id value, NSError *err) {
        if (err) fprintf(stderr, "%s: %s\n", script.UTF8String, err.description.UTF8String);
        done = YES;
        result = !err && [value isEqual:@YES];
    }];
    for (int i = 0; i < 200 && !done; i++) pump();
    return result;
}

static void compose(id<NSTextInputClient> client, NSString *preedit, NSString *result) {
    NSRange replace = NSMakeRange(NSNotFound, 0);
    if (preedit) {
        [client setMarkedText:preedit selectedRange:NSMakeRange(preedit.length, 0) replacementRange:replace];
        pump();
    }
    if (result) {
        [client insertText:result replacementRange:replace];
        pump();
    }
}

int main(int argc, const char **argv) {
    @autoreleasepool {
        if (argc != 3) return 1;
        NSApplication *app = NSApplication.sharedApplication;
        [app setActivationPolicy:NSApplicationActivationPolicyAccessory];
        [app finishLaunching];
        NSRect frame = NSMakeRect(0, 0, 880, 600);
        WKWebViewConfiguration *config = [WKWebViewConfiguration new];
        config.websiteDataStore = WKWebsiteDataStore.nonPersistentDataStore;
        WKWebView *web = [[WKWebView alloc] initWithFrame:frame configuration:config];
        NSPanel *panel = [[NSPanel alloc] initWithContentRect:frame
            styleMask:NSWindowStyleMaskBorderless | NSWindowStyleMaskNonactivatingPanel
            backing:NSBackingStoreBuffered defer:NO];
        panel.ignoresMouseEvents = YES;
        panel.hidesOnDeactivate = NO;
        panel.releasedWhenClosed = NO;
        panel.hasShadow = NO;
        panel.alphaValue = .01;
        panel.contentView = web;
        [panel center];
        [panel orderBack:nil];
        [panel makeFirstResponder:web];
        NSURL *url = [NSURL fileURLWithPath:[NSString stringWithUTF8String:argv[1]]];
        NSURL *root = url.URLByDeletingLastPathComponent;
        BOOL sunshine = !strcmp(argv[2], "sunshine");
        if (sunshine || !strcmp(argv[2], "desktop"))
            url = [NSURL URLWithString:[url.absoluteString stringByAppendingFormat:@"?%s", argv[2]]];
        [web loadFileURL:url allowingReadAccessToURL:root];
        BOOL loaded = NO;
        for (int i = 0; i < 600 && !loaded; i++) {
            pump();
            if (!web.loading) loaded = evaluate(web, @"!!window.ready?.()");
        }
        if (!loaded) { fprintf(stderr, "WKWebView input fixture did not load\n"); return 2; }
        for (NSString *point in @[@"270,220", @"664,478", sunshine ? @"834,519" : @"834,550"]) {
            printf("%s @ %s (%.1fx)\n", argv[2], point.UTF8String, panel.backingScaleFactor);
            if (!evaluate(web, [NSString stringWithFormat:@"focusAt(%@)", point])) return 3;
            id<NSTextInputClient> client = (id)panel.firstResponder;
            if (![(id)client respondsToSelector:@selector(setMarkedText:selectedRange:replacementRange:)]) return 4;
            compose(client, @"zhong", nil);
            compose(client, @"zhongwen", nil);
            if (!evaluate(web, [NSString stringWithFormat:@"checkMarked(%@)", point])) return 5;
            compose(client, nil, @"中文");
            compose(client, @"zhongwen", @"中文");
            compose(client, @"quxiao", @"");
            compose(client, nil, @"。");
            if (!evaluate(web, @"checkResult()")) return 6;
        }
        if (!evaluate(web, @"checkCursor()")) return 7;
        [panel close];
    }
    return 0;
}
