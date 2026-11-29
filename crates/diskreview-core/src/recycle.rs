use std::io;
use std::path::Path;

#[cfg(target_os = "linux")]
pub fn put(path: &Path) -> io::Result<()> {
    put_with(&mut std::process::Command::new("gio"), path)
}

#[cfg(target_os = "linux")]
fn put_with(command: &mut std::process::Command, path: &Path) -> io::Result<()> {
    let result = command.args(["trash", "--"]).arg(path).output()?;
    if result.status.success() {
        return Ok(());
    }
    let message = String::from_utf8_lossy(&result.stderr);
    Err(io::Error::other(message.trim().to_owned()))
}

#[cfg(target_os = "windows")]
pub fn put(path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Component, Prefix};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    };
    use windows::Win32::UI::Shell::{
        FOF_ALLOWUNDO, FOF_NO_UI, FOF_WANTNUKEWARNING, FOFX_RECYCLEONDELETE, FileOperation,
        IFileOperation, IShellItem, SHCreateItemFromParsingName,
    };
    use windows::core::PCWSTR;

    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() }
        }
    }
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED)
            .ok()
            .map_err(io::Error::other)?;
        let _apartment = Apartment;
        // Rust file APIs accept both separators in ordinary drive paths. The
        // Shell parser rejects the mixed paths produced by cache discovery.
        let normalize = matches!(
            path.components().next(),
            Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_))
        );
        let name: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .map(|unit| {
                if normalize && unit == u16::from(b'/') {
                    u16::from(b'\\')
                } else {
                    unit
                }
            })
            .chain([0])
            .collect();
        let item: IShellItem =
            SHCreateItemFromParsingName(PCWSTR(name.as_ptr()), None).map_err(io::Error::other)?;
        let operation: IFileOperation =
            CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)
                .map_err(io::Error::other)?;
        operation
            .SetOperationFlags(
                FOFX_RECYCLEONDELETE | FOF_ALLOWUNDO | FOF_WANTNUKEWARNING | FOF_NO_UI,
            )
            .map_err(io::Error::other)?;
        operation
            .DeleteItem(&item, None)
            .map_err(io::Error::other)?;
        operation.PerformOperations().map_err(io::Error::other)?;
        if operation
            .GetAnyOperationsAborted()
            .map_err(io::Error::other)?
            .as_bool()
        {
            return Err(io::Error::other("Windows не приняла объект в корзину"));
        }
    }
    Ok(())
}

#[cfg(all(test, target_os = "windows"))]
pub(crate) fn bin_counts(root: &Path) -> io::Result<(i64, i64)> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::UI::Shell::{SHQUERYRBINFO, SHQueryRecycleBinW};
    use windows::core::PCWSTR;

    let name: Vec<_> = root.as_os_str().encode_wide().chain([0]).collect();
    let mut info = SHQUERYRBINFO {
        cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32,
        ..Default::default()
    };
    unsafe { SHQueryRecycleBinW(PCWSTR(name.as_ptr()), &mut info) }.map_err(io::Error::other)?;
    Ok((info.i64NumItems, info.i64Size))
}

pub fn open() -> io::Result<()> {
    #[cfg(target_os = "linux")]
    let result = std::process::Command::new("gio")
        .args(["open", "trash:///"])
        .output()?;
    #[cfg(target_os = "windows")]
    let result = std::process::Command::new(crate::maintenance::windows::explorer()?)
        .arg("shell:RecycleBinFolder")
        .spawn()?;
    #[cfg(target_os = "linux")]
    if !result.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&result.stderr).trim().to_owned(),
        ));
    }
    #[cfg(target_os = "windows")]
    drop(result);
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    #[test]
    fn gio_moves_fixture_and_restores_with_desktop_backend() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let path = temp.path().join("cache-sample");
        fs::create_dir(&data).unwrap();
        fs::write(&path, b"original cache fixture").unwrap();
        let mut command = Command::new("gio");
        command.env("XDG_DATA_HOME", &data);
        put_with(&mut command, &path).unwrap();
        let trashed = data.join("Trash/files/cache-sample");
        assert_eq!(fs::read(&trashed).unwrap(), b"original cache fixture");
        assert!(!path.exists());

        if std::env::var_os("DISKREVIEW_TEST_GVFS").is_none() {
            return;
        }

        fs::write(&path, b"existing replacement").unwrap();
        let restore = || {
            Command::new("dbus-run-session")
                .env("XDG_DATA_HOME", &data)
                .args(["--", "gio", "trash", "--restore", "trash:///cache-sample"])
                .output()
                .unwrap()
        };
        assert!(!restore().status.success());
        assert_eq!(fs::read(&path).unwrap(), b"existing replacement");
        assert!(trashed.exists());
        fs::remove_file(&path).unwrap();
        let result = restore();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(fs::read(&path).unwrap(), b"original cache fixture");
    }
}
