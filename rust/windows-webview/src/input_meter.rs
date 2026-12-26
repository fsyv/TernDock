//! Short local microphone check. Never read PCM buffers or open an encoder.
//! Keep the endpoint pinned so a disconnected headset cannot silently switch
//! to another microphone.
use windows::Win32::{
    Devices::FunctionDiscovery::PKEY_Device_FriendlyName,
    Media::Audio::{
        AUDCLNT_SHAREMODE_SHARED, Endpoints::IAudioMeterInformation, IAudioClient, IMMDevice,
        IMMDeviceEnumerator, MMDeviceEnumerator, eCapture, eConsole,
    },
    System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
        CoUninitialize, STGM_READ, StructuredStorage::{PropVariantClear, PropVariantToStringAlloc},
    },
};
use windows_core::Result;

fn friendly_name(device: &IMMDevice) -> Result<String> {
    // SAFETY: Queried on this worker's COM apartment. Both the property and
    // the separately allocated string belong to this caller.
    unsafe {
        let properties = device.OpenPropertyStore(STGM_READ)?;
        let mut value = properties.GetValue(&PKEY_Device_FriendlyName)?;
        let name = PropVariantToStringAlloc(&value);
        let _ = PropVariantClear(&mut value);
        let name = name?;
        let text = name.to_string().unwrap_or_default();
        CoTaskMemFree(Some(name.as_ptr().cast()));
        Ok(text)
    }
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: Only constructed after successful initialization on this thread.
        unsafe { CoUninitialize() };
    }
}

/// Call only on a worker after the user requests a local test. Returning
/// false ends the stream. The callback owns cancellation and the time limit.
pub fn observe_default_input(mut observe: impl FnMut(&str, f32) -> bool) -> Result<()> {
    // SAFETY: All objects live on one initialized thread and drop before the
    // apartment. The shared-mode format is supplied by this exact endpoint.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let _apartment = Apartment;
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = devices.GetDefaultAudioEndpoint(eCapture, eConsole)?;
        let name = friendly_name(&device).unwrap_or_default();
        let meter: IAudioMeterInformation = device.Activate(CLSCTX_ALL, None)?;
        // A software meter may remain silent until there is an active stream.
        let stream: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let format = stream.GetMixFormat()?;
        let result = stream.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 1_000_000, 0, format, None);
        CoTaskMemFree(Some(format.cast()));
        result?;
        stream.Start()?;
        while observe(&name, meter.GetPeakValue()?) {}
        stream.Stop()
    }
}
