#![cfg(target_os = "macos")]
pub mod local_network;
pub mod pasteboard;

use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::AnyClass;
use objc2_foundation::{NSAppleEventManager, NSBundle};
use objc2_service_management::{SMAppService, SMAppServiceStatus};

pub fn font_families() -> Vec<String> {
    use objc2_core_foundation::{CFArray, CFRetained, CFString};
    use objc2_core_text::CTFontManagerCopyAvailableFontFamilyNames;

    // Core Text returns a retained immutable array of CFString family names.
    let names = unsafe {
        CFRetained::cast_unchecked::<CFArray<CFString>>(CTFontManagerCopyAvailableFontFamilyNames())
    };
    names.iter().map(|name| name.to_string()).collect()
}

pub fn supported() -> bool {
    AnyClass::get(c"SMAppService").is_some() && NSBundle::mainBundle().bundleIdentifier().is_some()
}

pub fn launched_at_login() -> bool {
    const OPEN_APPLICATION: u32 = u32::from_be_bytes(*b"oapp");
    const PROPERTY_DATA: u32 = u32::from_be_bytes(*b"prdt");
    const LAUNCHED_AS_LOGIN_ITEM: u32 = u32::from_be_bytes(*b"lgit");

    MainThreadMarker::new().is_some()
        && NSAppleEventManager::sharedAppleEventManager()
            .currentAppleEvent()
            .filter(|event| event.eventID() == OPEN_APPLICATION)
            .and_then(|event| event.paramDescriptorForKeyword(PROPERTY_DATA))
            .is_some_and(|value| value.enumCodeValue() == LAUNCHED_AS_LOGIN_ITEM)
}

fn main_service() -> Result<Retained<SMAppService>, String> {
    if MainThreadMarker::new().is_none() || !supported() {
        return Err("The main app login service is unavailable".into());
    }
    // AppKit is active on the main thread and the class is present in this OS.
    Ok(unsafe { SMAppService::mainAppService() })
}

pub fn enabled() -> Result<bool, String> {
    let service = main_service()?;
    // This is the main application service returned by Service Management.
    Ok(matches!(
        unsafe { service.status() },
        SMAppServiceStatus::Enabled | SMAppServiceStatus::RequiresApproval
    ))
}

pub fn set_enabled(want_enabled: bool) -> Result<(), String> {
    let service = main_service()?;
    // The main app service is accessed on the AppKit thread. Keep a registration
    // awaiting approval so System Settings can authorize it.
    unsafe {
        match (want_enabled, service.status()) {
            (true, SMAppServiceStatus::Enabled | SMAppServiceStatus::RequiresApproval)
            | (false, SMAppServiceStatus::NotRegistered | SMAppServiceStatus::NotFound) => Ok(()),
            (true, _) => service
                .registerAndReturnError()
                .map_err(|error| error.to_string()),
            (false, _) => service
                .unregisterAndReturnError()
                .map_err(|error| error.to_string()),
        }
    }
}

pub mod notifications;
