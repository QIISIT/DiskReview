use std::ffi::{OsStr, c_void};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::FreeLibrary;
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};

#[link(name = "netapi32")]
unsafe extern "system" {
    fn NetGetJoinInformation(server: *const u16, name: *mut *mut u16, status: *mut i32) -> u32;
    fn NetApiBufferFree(buffer: *mut c_void) -> u32;
    fn NetGetAadJoinInformation(tenant: *const u16, info: *mut *mut c_void) -> i32;
    fn NetFreeAadJoinInformation(info: *mut c_void);
}

fn domain_joined() -> Option<bool> {
    let mut status = 0;
    let mut name = null_mut();
    let result = unsafe { NetGetJoinInformation(null(), &mut name, &mut status) };
    if !name.is_null() {
        unsafe { NetApiBufferFree(name.cast()) };
    }
    match (result, status) {
        (0, 3) => Some(true),      // NetSetupDomainName
        (0, 1 | 2) => Some(false), // NetSetupUnjoined or NetSetupWorkgroupName
        _ => None,
    }
}

fn entra_joined() -> Option<bool> {
    let mut info = null_mut();
    let result = unsafe { NetGetAadJoinInformation(null(), &mut info) };
    let joined = !info.is_null();
    if joined {
        unsafe { NetFreeAadJoinInformation(info) };
    }
    (result == 0).then_some(joined)
}

fn mdm_registered() -> Option<bool> {
    // Windows Server may omit this DLL. Resolve it only in the system directory.
    let module = unsafe {
        LoadLibraryExW(
            super::wide(OsStr::new("MDMRegistration.dll")).as_ptr(),
            null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if module.is_null() {
        return None;
    }
    let address = c"IsDeviceRegisteredWithManagement";
    let registration = unsafe { GetProcAddress(module, address.as_ptr().cast()) };
    let result = registration.and_then(|function| {
        let query: unsafe extern "system" fn(*mut i32, u32, *mut u16) -> i32 =
            unsafe { std::mem::transmute(function) };
        let mut registered = 0;
        let result = unsafe { query(&mut registered, 0, null_mut()) };
        (result == 0).then_some(registered != 0)
    });
    unsafe { FreeLibrary(module) };
    result
}

fn warning(signals: [Option<bool>; 3]) -> &'static str {
    if signals.contains(&Some(true)) {
        crate::i18n::text(
            "Windows обнаружила домен, рабочую регистрацию или управление Intune/MDM. Согласуйте изменение с администратором. Политика организации может восстановить режим службы.",
        )
    } else if signals.contains(&None) {
        crate::i18n::text(
            "Windows не смогла полностью проверить управление устройством. Если ПК входит в домен или управляется через Intune/MDM, согласуйте изменение с администратором.",
        )
    } else {
        crate::i18n::text(
            "Если ПК входит в домен или управляется через Intune/MDM, согласуйте изменение с администратором.",
        )
    }
}

pub(super) fn management_warning() -> &'static str {
    warning([domain_joined(), entra_joined(), mdm_registered()])
}

#[cfg(test)]
mod tests {
    #[test]
    fn any_management_signal_gets_the_explicit_warning() {
        for index in 0..3 {
            let mut signals = [Some(false); 3];
            signals[index] = Some(true);
            assert!(super::warning(signals).contains("обнаружила"));
        }
        assert!(super::warning([None; 3]).contains("не смогла"));
    }
}
