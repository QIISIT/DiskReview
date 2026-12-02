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

fn valid_pin(value: Option<&str>) -> Option<&str> {
    value
        .map(str::trim)
        .filter(|pin| pin.len() == 64 && pin.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

fn publisher_pin() -> Option<&'static str> {
    valid_pin(option_env!("DISKREVIEW_WINDOWS_PUBLISHER_SHA256"))
}

pub fn publisher_disabled() -> bool {
    publisher_pin().is_none()
}

fn verify_with(
    pin: Option<&str>,
    signer: impl FnOnce() -> io::Result<Option<String>>,
) -> io::Result<()> {
    let pin = valid_pin(pin).ok_or_else(|| io::Error::other(super::disabled_message()))?;
    if signer()?.is_some_and(|fingerprint| pin.eq_ignore_ascii_case(fingerprint.trim())) {
        return Ok(());
    }
    Err(io::Error::other(diskreview_core::i18n::text(
        "Подпись обновления недействительна или издатель не совпадает.",
    )))
}

pub fn verify_publisher(payload: &Path) -> io::Result<()> {
    verify_with(publisher_pin(), || {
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
        // publisher.ps1 emits a fingerprint only for a Valid Authenticode signature.
        Ok(result
            .status
            .success()
            .then(|| String::from_utf8_lossy(&result.stdout).into_owned()))
    })
}

pub fn open_releases() -> io::Result<()> {
    let explorer = diskreview_core::maintenance::system_dir()?
        .parent()
        .ok_or_else(|| io::Error::other("Windows directory is unavailable"))?
        .join("explorer.exe");
    Command::new(explorer).arg(super::RELEASES_PAGE).spawn()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_missing_empty_and_malformed_pins_before_calling_verifier() {
        for pin in [None, Some(""), Some("  "), Some("short")] {
            assert!(verify_with(pin, || panic!("verifier must not run")).is_err());
        }
    }

    #[test]
    fn requires_a_valid_signature_and_the_exact_sha256_certificate_fingerprint() {
        let pin = "ab".repeat(32);
        assert!(verify_with(Some(&pin), || Ok(None)).is_err());
        assert!(verify_with(Some(&pin), || Ok(Some("cd".repeat(32)))).is_err());
        assert!(verify_with(Some(&pin), || Ok(Some(format!("other {pin}")))).is_err());
        assert!(
            verify_with(Some(&pin), || Ok(Some(format!(
                "{}\r\n",
                pin.to_uppercase()
            ))))
            .is_ok()
        );
    }
}

pub fn apply(prepared: Prepared, restart: bool) -> io::Result<()> {
    verify_publisher(&prepared.payload)?;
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
