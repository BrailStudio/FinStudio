use windows::core::PWSTR;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFAttributes, MFCreateAttributes, MFEnumDeviceSources, MFShutdown, MFStartup,
    MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID, MF_VERSION,
};

/// Enumerates real webcams via Media Foundation's video capture device
/// source enumeration — the same API OBS and the stock Windows Camera app
/// use, so anything listed here is genuinely openable by
/// `fin-capture::webcam` (which uses `IMFActivate::ActivateObject` on the
/// same device to actually start frames flowing).
pub fn enumerate_cameras() -> anyhow::Result<Vec<String>> {
    unsafe {
        MFStartup(MF_VERSION, MFSTARTUP_FULL_FLAG)?;
        let result = enumerate_inner();
        let _ = MFShutdown();
        result
    }
}

// MFSTARTUP_FULL constant isn't re-exported with a friendly name in every
// windows-rs version; 0 is MFSTARTUP_FULL's real underlying value.
const MFSTARTUP_FULL_FLAG: u32 = 0;

unsafe fn enumerate_inner() -> anyhow::Result<Vec<String>> {
    let mut attributes: Option<IMFAttributes> = None;
    MFCreateAttributes(&mut attributes, 1)?;
    let attributes = attributes.ok_or_else(|| anyhow::anyhow!("MFCreateAttributes returned no object"))?;
    attributes.SetGUID(
        &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
        &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
    )?;

    let mut raw: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    MFEnumDeviceSources(&attributes, &mut raw, &mut count)?;

    let mut names = Vec::new();
    if !raw.is_null() {
        for i in 0..count as usize {
            if let Some(device) = &*raw.add(i) {
                let mut name = PWSTR::null();
                let mut len = 0u32;
                if device
                    .GetAllocatedString(&MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, &mut name, &mut len)
                    .is_ok()
                {
                    names.push(String::from_utf16_lossy(name.as_wide()));
                    CoTaskMemFree(Some(name.0 as *const std::ffi::c_void));
                }
            }
        }
        // Release each activation object, then the array itself.
        for i in 0..count as usize {
            std::ptr::drop_in_place(raw.add(i));
        }
        CoTaskMemFree(Some(raw as *const std::ffi::c_void));
    }

    Ok(names)
}
