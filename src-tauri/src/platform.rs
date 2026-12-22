/// Query the native OS rather than a browser user agent or compatibility-manifest version.
pub fn windows_build_number() -> Result<Option<u32>, String> {
    #[cfg(windows)]
    {
        use windows_sys::{
            Wdk::System::SystemServices::RtlGetVersion,
            Win32::System::SystemInformation::OSVERSIONINFOW,
        };
        // SAFETY: the zeroed, correctly sized structure is writable for the synchronous call.
        let mut version: OSVERSIONINFOW = unsafe { std::mem::zeroed() };
        version.dwOSVersionInfoSize = std::mem::size_of::<OSVERSIONINFOW>() as u32;
        let status = unsafe { RtlGetVersion(&mut version) };
        if status < 0 || version.dwBuildNumber == 0 {
            return Err(format!(
                "Could not determine the Windows build (NTSTATUS {status:#x})."
            ));
        }
        Ok(Some(version.dwBuildNumber))
    }
    #[cfg(not(windows))]
    {
        Ok(None)
    }
}

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn native_build_is_available() {
        assert!(super::windows_build_number().unwrap().unwrap() > 0);
    }
}
