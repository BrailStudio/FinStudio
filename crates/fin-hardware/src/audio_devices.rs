use windows::Win32::Media::Audio::{
    eCapture, eRender, IMMDeviceEnumerator, MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, StructuredStorage::PropVariantClear,
    CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;

/// Enumerates active WASAPI render (speaker/headset — used for desktop
/// audio loopback capture) and capture (microphone) endpoints by their real
/// friendly names, exactly as they'd appear in Windows Sound settings. The
/// device actually opened for loopback/mic capture at recording time is
/// resolved again in `fin-audio::wasapi` by endpoint ID, not by name
/// (names aren't guaranteed unique) — this list is for UI display and
/// selection only.
pub fn enumerate_audio_devices() -> anyhow::Result<(Vec<String>, Vec<String>)> {
    unsafe {
        // COINIT_MULTITHREADED matches the apartment model the rest of the
        // capture/audio pipeline runs under; CoInitializeEx returning
        // S_FALSE (already initialized on this thread) is not an error.
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);

        let result = enumerate_inner();

        CoUninitialize();
        result
    }
}

unsafe fn enumerate_inner() -> anyhow::Result<(Vec<String>, Vec<String>)> {
    let enumerator: IMMDeviceEnumerator =
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;

    let capture_devices = list_endpoints(&enumerator, eCapture)?;
    let render_devices = list_endpoints(&enumerator, eRender)?;

    Ok((capture_devices, render_devices))
}

unsafe fn list_endpoints(
    enumerator: &IMMDeviceEnumerator,
    data_flow: windows::Win32::Media::Audio::EDataFlow,
) -> anyhow::Result<Vec<String>> {
    let collection = enumerator.EnumAudioEndpoints(data_flow, DEVICE_STATE_ACTIVE)?;
    let count = collection.GetCount()?;

    let mut names = Vec::with_capacity(count as usize);
    for i in 0..count {
        let device = collection.Item(i)?;
        let store: IPropertyStore = device.OpenPropertyStore(windows::Win32::System::Com::STGM_READ)?;
        let mut prop = store.GetValue(&PKEY_Device_FriendlyName)?;

        // PROPVARIANT -> string. windows-rs 0.58 gives no usable field
        // access here, so read the documented 64-bit layout directly:
        // `vt: u16` at offset 0 and the data union (here `pwszVal`) at
        // offset 8. The friendly-name property is VT_LPWSTR (31); any
        // other type is a malformed driver and is skipped.
        let base = &prop as *const _ as *const u8;
        if std::mem::size_of_val(&prop) >= 16 && *(base as *const u16) == 31 {
            let text = *(base.add(8) as *const *const u16);
            if !text.is_null() {
                if let Ok(name) = windows::core::PCWSTR(text).to_string() {
                    names.push(name);
                }
            }
        }
        let _ = PropVariantClear(&mut prop);
    }

    Ok(names)
}
