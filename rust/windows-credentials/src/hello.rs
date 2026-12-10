use std::{num::NonZeroUsize, sync::mpsc, time::Duration};

use windows::{
    Security::Credentials::UI::{
        UserConsentVerificationResult, UserConsentVerifier, UserConsentVerifierAvailability,
    },
    Win32::{
        Foundation::HWND,
        System::WinRT::{
            IUserConsentVerifierInterop, RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize,
        },
    },
    core::{HSTRING, RuntimeType, factory},
};
use windows_future::{AsyncOperationCompletedHandler, IAsyncOperation};

// Keep WinRT initialized through the operation and release it on the same thread.
struct Apartment;

impl Apartment {
    fn enter() -> windows::core::Result<Self> {
        // SAFETY: This worker uses the MTA, and every successful call is balanced in Drop.
        unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: The private guard never leaves the thread that entered the apartment.
        unsafe { RoUninitialize() };
    }
}

fn complete<T: RuntimeType>(operation: IAsyncOperation<T>, timeout: Duration) -> Option<T> {
    let (ready, completed) = mpsc::sync_channel(1);
    let callback = AsyncOperationCompletedHandler::new(move |_, _| {
        let _ = ready.try_send(());
        Ok(())
    });
    if operation.SetCompleted(&callback).is_err() || completed.recv_timeout(timeout).is_err() {
        let _ = operation.Cancel();
        return None;
    }
    operation.GetResults().ok()
}

use UserConsentVerificationResult as Verification;
use UserConsentVerifierAvailability as Availability;

pub fn availability() -> Option<&'static str> {
    let _apartment = Apartment::enter().ok()?;
    let operation = UserConsentVerifier::CheckAvailabilityAsync().ok()?;
    Some(match complete(operation, Duration::from_secs(15))? {
        Availability::Available => "Available",
        Availability::DeviceNotPresent => "DeviceNotPresent",
        Availability::NotConfiguredForUser => "NotConfiguredForUser",
        Availability::DisabledByPolicy => "DisabledByPolicy",
        Availability::DeviceBusy => "DeviceBusy",
        _ => "Unknown",
    })
}

/// Requests OS consent using the native handle of the app window that initiated the prompt.
pub fn verify(owner: NonZeroUsize) -> Result<(), &'static str> {
    let _apartment = Apartment::enter().map_err(|_| "failed")?;
    let verifier: IUserConsentVerifierInterop =
        factory::<UserConsentVerifier, _>().map_err(|_| "failed")?;
    let message = HSTRING::from("Unlock Netcatty");
    // SAFETY: The handle comes from an app window. Windows validates it, and the
    // generated interface derives the result type's IID from the typed operation.
    let operation: IAsyncOperation<Verification> = unsafe {
        verifier.RequestVerificationForWindowAsync(HWND(owner.get() as *mut _), &message)
    }
    .map_err(|_| "failed")?;
    match complete(operation, Duration::from_secs(120)) {
        Some(Verification::Verified) => Ok(()),
        Some(Verification::Canceled | Verification::RetriesExhausted) => Err("cancelled"),
        Some(
            Verification::DeviceNotPresent
            | Verification::NotConfiguredForUser
            | Verification::DisabledByPolicy
            | Verification::DeviceBusy,
        ) => Err("unavailable"),
        _ => Err("failed"),
    }
}
