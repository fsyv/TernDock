//! UserNotifications is available in a signed .app. Registration of the
//! delegate at launch does not request the user's authorization.
use std::cell::OnceCell;

use block2::{DynBlock, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{Bool, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, define_class, msg_send};
use objc2_foundation::{NSBundle, NSError, NSObject, NSObjectProtocol, NSString};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNMutableNotificationContent, UNNotification,
    UNNotificationDefaultActionIdentifier, UNNotificationPresentationOptions,
    UNNotificationRequest, UNNotificationResponse, UNUserNotificationCenter,
    UNUserNotificationCenterDelegate,
};

type OnClick = Box<dyn Fn(String) + Send + Sync>;

define_class!(
    // SAFETY: NSObject permits subclassing. The delegate has no Drop
    // implementation and the callback can run on any notification queue.
    #[unsafe(super = NSObject)]
    #[name = "TernDockNotificationDelegate"]
    #[ivars = OnClick]
    struct Delegate;

    // SAFETY: NSObject supplies its standard protocol implementation.
    unsafe impl NSObjectProtocol for Delegate {}

    // SAFETY: The method signatures match UNUserNotificationCenterDelegate,
    // and both completion blocks are called exactly once during the callback.
    unsafe impl UNUserNotificationCenterDelegate for Delegate {
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn present(
            &self,
            _center: &UNUserNotificationCenter,
            _notification: &UNNotification,
            complete: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            complete
                .call((UNNotificationPresentationOptions::Banner
                    | UNNotificationPresentationOptions::List,));
        }

        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn respond(
            &self,
            _center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            complete: &DynBlock<dyn Fn()>,
        ) {
            // SAFETY: This constant is present on the minimum supported macOS.
            if *response.actionIdentifier() == *unsafe { UNNotificationDefaultActionIdentifier } {
                let id = response.notification().request().identifier().to_string();
                self.ivars()(id);
            }
            complete.call(());
        }
    }
);

thread_local! {
    // UNUserNotificationCenter keeps only a weak reference.
    static DELEGATE: OnceCell<Retained<Delegate>> = const { OnceCell::new() };
}

pub fn install(on_click: impl Fn(String) + Send + Sync + 'static) -> bool {
    // Calling currentNotificationCenter outside an app bundle can raise
    // an Objective-C exception even with an embedded Info.plist.
    let bundle = NSBundle::mainBundle();
    if MainThreadMarker::new().is_none()
        || bundle.bundleIdentifier().is_none()
        || !bundle.bundlePath().to_string().ends_with(".app")
    {
        return false;
    }
    DELEGATE.with(|slot| {
        slot.get_or_init(|| {
            let delegate = Delegate::alloc().set_ivars(Box::new(on_click));
            // SAFETY: NSObject's init takes no arguments and returns the initialized object.
            let delegate: Retained<Delegate> = unsafe { msg_send![super(delegate), init] };
            UNUserNotificationCenter::currentNotificationCenter()
                .setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            delegate
        });
    });
    true
}

pub fn request_access(reply: impl Fn(bool) + Send + Sync + 'static) {
    let block = RcBlock::new(move |granted: Bool, error: *mut NSError| {
        reply(error.is_null() && granted.as_bool())
    });
    UNUserNotificationCenter::currentNotificationCenter()
        .requestAuthorizationWithOptions_completionHandler(UNAuthorizationOptions::Alert, &block);
}

pub fn submit(id: &str, title: &str, body: &str, reply: impl Fn(bool) + Send + Sync + 'static) {
    let content = UNMutableNotificationContent::new();
    content.setTitle(&NSString::from_str(title));
    content.setBody(&NSString::from_str(body));
    let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
        &NSString::from_str(id),
        &content,
        None,
    );
    let block = RcBlock::new(move |error: *mut NSError| reply(error.is_null()));
    UNUserNotificationCenter::currentNotificationCenter()
        .addNotificationRequest_withCompletionHandler(&request, Some(&block));
}
