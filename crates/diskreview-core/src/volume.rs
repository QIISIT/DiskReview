//! Capacity of the local filesystem containing the current profile.
use std::io;
use std::path::Path;

pub fn profile_usage() -> io::Result<(u64, u64)> {
    let dirs =
        directories::BaseDirs::new().ok_or_else(|| io::Error::other("Профиль недоступен."))?;
    usage(dirs.home_dir())
}

#[cfg(target_os = "linux")]
fn usage(path: &Path) -> io::Result<(u64, u64)> {
    use std::ffi::CString;
    use std::mem::MaybeUninit;
    use std::os::unix::ffi::OsStrExt;
    let path = CString::new(path.as_os_str().as_bytes())?;
    let mut stat = MaybeUninit::<libc::statvfs>::uninit();
    if unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let stat = unsafe { stat.assume_init() };
    let unit = u128::from(stat.f_frsize);
    let bytes = |blocks| u64::try_from(u128::from(blocks) * unit).unwrap_or(u64::MAX);
    Ok((
        bytes(stat.f_blocks.saturating_sub(stat.f_bfree)),
        bytes(stat.f_blocks),
    ))
}

#[cfg(windows)]
fn usage(path: &Path) -> io::Result<(u64, u64)> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let (mut total, mut free) = (0, 0);
    if unsafe { GetDiskFreeSpaceExW(path.as_ptr(), std::ptr::null_mut(), &mut total, &mut free) }
        == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok((total.saturating_sub(free), total))
}
#[cfg(test)]
mod tests {
    #[test]
    fn reports_capacity_for_existing_volume() {
        let (used, total) = super::usage(&std::env::current_dir().unwrap()).unwrap();
        assert!(total > 0 && used <= total);
    }
}
