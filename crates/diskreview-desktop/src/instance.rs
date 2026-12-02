use std::io;
use std::path::{Path, PathBuf};

pub enum Launch {
    Primary(Instance),
    AlreadyRunning,
}

pub struct Instance {
    /// Held open so the exclusive flock stays alive for this process.
    #[cfg(target_os = "linux")]
    #[allow(dead_code)]
    lock: std::fs::File,
    #[cfg(target_os = "linux")]
    listener: std::os::unix::net::UnixListener,
    #[cfg(target_os = "linux")]
    socket_path: PathBuf,
    #[cfg(target_os = "windows")]
    mutex: windows_sys::Win32::Foundation::HANDLE,
}

impl Launch {
    pub fn claim() -> io::Result<Self> {
        #[cfg(target_os = "linux")]
        {
            claim_at(&runtime_dir())
        }
        #[cfg(target_os = "windows")]
        {
            claim_windows()
        }
    }
}

impl Instance {
    pub fn take_raise_request(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            let mut raised = false;
            loop {
                match self.listener.accept() {
                    Ok((mut stream, _)) => {
                        use std::io::Read;
                        let mut buffer = [0u8; 16];
                        let _ = stream.read(&mut buffer);
                        raised = true;
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => break,
                }
            }
            raised
        }
        #[cfg(target_os = "windows")]
        {
            let _ = self.mutex;
            false
        }
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        {
            let _ = std::fs::remove_file(&self.socket_path);
        }
        #[cfg(target_os = "windows")]
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.mutex);
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn claim_at(dir: &Path) -> io::Result<Launch> {
    std::fs::create_dir_all(dir)?;
    let lock_path = dir.join("instance.lock");
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)?;
    if !flock_exclusive(&lock)? {
        let _ = notify(dir);
        return Ok(Launch::AlreadyRunning);
    }
    let socket_path = dir.join("instance.sock");
    let _ = std::fs::remove_file(&socket_path);
    let listener = std::os::unix::net::UnixListener::bind(&socket_path)?;
    listener.set_nonblocking(true)?;
    Ok(Launch::Primary(Instance {
        lock,
        listener,
        socket_path,
    }))
}

#[cfg(target_os = "linux")]
fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(|dir| PathBuf::from(dir).join("diskreview"))
        .unwrap_or_else(|| {
            std::env::temp_dir().join(format!("diskreview-{}", unsafe { libc::geteuid() }))
        })
}

#[cfg(target_os = "linux")]
fn flock_exclusive(file: &std::fs::File) -> io::Result<bool> {
    use std::os::unix::io::AsRawFd;
    let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if result == 0 {
        Ok(true)
    } else {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::WouldBlock
            || error.raw_os_error() == Some(libc::EWOULDBLOCK)
        {
            Ok(false)
        } else {
            Err(error)
        }
    }
}

#[cfg(target_os = "linux")]
fn notify(dir: &Path) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;
    let mut stream = UnixStream::connect(dir.join("instance.sock"))?;
    stream.set_write_timeout(Some(Duration::from_secs(1)))?;
    stream.write_all(b"raise\n")?;
    Ok(())
}

#[cfg(target_os = "windows")]
fn claim_windows() -> io::Result<Launch> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
    use windows_sys::Win32::System::Threading::CreateMutexW;

    let name: Vec<u16> = OsStr::new(r"Local\DiskReviewWindow")
        .encode_wide()
        .chain([0])
        .collect();
    let mutex = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    if mutex.is_null() {
        return Err(io::Error::last_os_error());
    }
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe { CloseHandle(mutex) };
        focus_existing();
        return Ok(Launch::AlreadyRunning);
    }
    Ok(Launch::Primary(Instance { mutex }))
}

#[cfg(target_os = "windows")]
fn focus_existing() {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowW, FlashWindow, SW_RESTORE, SetForegroundWindow, ShowWindow,
    };

    let title: Vec<u16> = OsStr::new(diskreview_core::i18n::text("Обзор диска"))
        .encode_wide()
        .chain([0])
        .collect();
    let window = unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) };
    if window.is_null() {
        return;
    }
    unsafe {
        ShowWindow(window, SW_RESTORE);
        SetForegroundWindow(window);
        FlashWindow(window, 1);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn second_claim_notifies_the_first_instance() {
        let dir = tempfile::tempdir().unwrap();
        let Launch::Primary(first) = claim_at(dir.path()).unwrap() else {
            panic!("first launch must own the instance");
        };
        assert!(!first.take_raise_request());
        let second = claim_at(dir.path()).unwrap();
        assert!(matches!(second, Launch::AlreadyRunning));
        assert!(first.take_raise_request());
        drop(first);
        let Launch::Primary(_) = claim_at(dir.path()).unwrap() else {
            panic!("lock must be free after the first instance exits");
        };
    }
}

#[cfg(all(test, target_os = "windows"))]
mod windows_tests {
    use super::*;

    #[test]
    fn second_claim_is_already_running() {
        let Launch::Primary(first) = Launch::claim().unwrap() else {
            panic!("first launch must own the window mutex");
        };
        let second = Launch::claim().unwrap();
        assert!(matches!(second, Launch::AlreadyRunning));
        drop(first);
        let Launch::Primary(_) = Launch::claim().unwrap() else {
            panic!("mutex must be free after the first instance exits");
        };
    }
}
