use super::{MAX_PACKAGE, Package, Prepared};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::windows::{ffi::OsStringExt, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use winreg::{RegKey, enums::HKEY_CURRENT_USER};

pub fn tool(name: &str) -> Option<PathBuf> {
    let mut buffer = [0u16; 1024];
    let size = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if size == 0 || size >= buffer.len() {
        return None;
    }
    let folder = PathBuf::from(OsString::from_wide(&buffer[..size]));
    let path = folder.join(format!("{name}.exe"));
    path.is_file().then_some(path)
}

pub fn background(exe: &Path) -> Command {
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    let mut command = Command::new(exe);
    command.creation_flags(CREATE_NO_WINDOW);
    command
}

pub fn package(exe: &Path) -> Option<Package> {
    let folder = exe.parent()?;
    if !exe
        .file_name()?
        .to_str()?
        .eq_ignore_ascii_case("DiskReview.exe")
    {
        return None;
    }
    let registry = RegKey::predef(HKEY_CURRENT_USER);
    let installed = registry
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\DiskReview")
        .and_then(|key| key.get_value::<String, _>("InstallLocation"))
        .ok()
        .and_then(|value| Path::new(&value).canonicalize().ok());
    if installed.is_some_and(|path| folder.canonicalize().ok().as_ref() == Some(&path)) {
        return Some(Package::Setup);
    }
    (!folder.join("Uninstall.exe").exists() && folder.join("LICENSE-Lucide.txt").is_file())
        .then_some(Package::Zip)
}

pub fn prepare(archive: &Path, kind: Package) -> io::Result<PathBuf> {
    let payload = archive.with_file_name("payload.exe");
    match kind {
        Package::Setup => fs::rename(archive, &payload)?,
        Package::Zip => {
            let tar = tool("tar").ok_or_else(|| {
                io::Error::other(diskreview_core::i18n::text("не найден системный tar.exe"))
            })?;
            let mut child = background(&tar)
                .arg("-xOf")
                .arg(archive)
                .arg("DiskReview/DiskReview.exe")
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()?;
            let stdout = child.stdout.take().unwrap();
            let written = io::copy(
                &mut stdout.take(MAX_PACKAGE + 1),
                &mut File::create(&payload)?,
            );
            if !matches!(&written, Ok(size) if *size <= MAX_PACKAGE) {
                let _ = child.kill();
            }
            let status = child.wait()?;
            if !status.success() || written? > MAX_PACKAGE {
                return Err(io::Error::other(diskreview_core::i18n::text(
                    "не удалось извлечь программу из ZIP",
                )));
            }
            fs::remove_file(archive)?;
        }
    }
    let mut magic = [0; 2];
    File::open(&payload)?.read_exact(&mut magic)?;
    if &magic != b"MZ" {
        return Err(io::Error::other(diskreview_core::i18n::text(
            "пакет не содержит исполняемый файл Windows",
        )));
    }
    Ok(payload)
}

fn publisher_matches(expected: &str, actual: &str) -> bool {
    let expected = expected.trim();
    expected.len() == 64
        && expected.bytes().all(|byte| byte.is_ascii_hexdigit())
        && expected.eq_ignore_ascii_case(actual.trim())
}

pub fn verify_publisher(payload: &Path) -> io::Result<()> {
    let Some(pin) =
        option_env!("DISKREVIEW_WINDOWS_PUBLISHER_SHA256").filter(|pin| !pin.trim().is_empty())
    else {
        return Ok(());
    };
    let shell = tool(r"WindowsPowerShell\v1.0\powershell").ok_or_else(|| {
        io::Error::other(diskreview_core::i18n::text(
            "Не найден системный PowerShell для проверки подписи.",
        ))
    })?;
    let result = background(&shell)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            include_str!("publisher.ps1"),
        ])
        .env("DISKREVIEW_VERIFY_FILE", payload)
        .output()?;
    if !result.status.success() || !publisher_matches(pin, &String::from_utf8_lossy(&result.stdout))
    {
        return Err(io::Error::other(diskreview_core::i18n::text(
            "Подпись обновления недействительна или издатель не совпадает.",
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn publisher_pin_requires_an_exact_sha256_fingerprint() {
        let digest = "aB".repeat(32);
        assert!(super::publisher_matches(
            &digest,
            &format!("{}\r\n", digest.to_uppercase())
        ));
        assert!(!super::publisher_matches(&digest, &"bb".repeat(32)));
        assert!(!super::publisher_matches("short", "short"));
        assert!(!super::publisher_matches(
            &digest,
            &format!("other {digest}")
        ));
    }
}

pub fn apply(prepared: Prepared, restart: bool) -> io::Result<()> {
    let shell = tool(r"WindowsPowerShell\v1.0\powershell").ok_or_else(|| {
        io::Error::other(diskreview_core::i18n::text(
            "не найден системный PowerShell",
        ))
    })?;
    background(&shell)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            include_str!("apply.ps1"),
        ])
        .env("DISKREVIEW_UPDATE_EXE", &prepared.target.exe)
        .env("DISKREVIEW_UPDATE_PACKAGE", &prepared.payload)
        .env("DISKREVIEW_UPDATE_HASH", &prepared.digest)
        .env("DISKREVIEW_UPDATE_ORIGINAL", &prepared.original_digest)
        .env("DISKREVIEW_UPDATE_PID", std::process::id().to_string())
        .env("DISKREVIEW_UPDATE_RESTART", if restart { "1" } else { "0" })
        .env(
            "DISKREVIEW_UPDATE_KIND",
            if matches!(prepared.target.package, Package::Setup) {
                "setup"
            } else {
                "portable"
            },
        )
        .spawn()?;
    let _ = prepared.dir.keep();
    Ok(())
}
