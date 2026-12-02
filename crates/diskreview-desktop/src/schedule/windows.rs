use base64::Engine as _;
use diskreview_core::state::Schedule;
use std::io;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

fn powershell(script: &str) -> io::Result<Command> {
    let executable =
        diskreview_core::maintenance::system_dir()?.join(r"WindowsPowerShell\v1.0\powershell.exe");
    let encoded: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut command = Command::new(executable);
    command
        .creation_flags(0x08000000)
        .stdin(Stdio::null())
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-EncodedCommand",
            &base64::engine::general_purpose::STANDARD.encode(encoded),
        ]);
    Ok(command)
}

pub(super) fn configure(exe: &Path, schedule: Schedule) -> io::Result<()> {
    let output = powershell(include_str!("task.ps1"))?
        .env("DISKREVIEW_EXE", exe)
        .env("DISKREVIEW_TIME", schedule.time())
        .env("DISKREVIEW_WEEKLY", if schedule.weekly { "1" } else { "0" })
        .env(
            "DISKREVIEW_ENABLED",
            if schedule.enabled { "1" } else { "0" },
        )
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(diskreview_core::localized_format!(
            "Планировщик заданий Windows не принял настройки (код {}).",
            output.status.code().unwrap_or_default(),
        )));
    }
    Ok(())
}

pub(super) fn notify(exe: &Path, message: &str, plan: i64) -> io::Result<()> {
    let status = powershell(include_str!("notify.ps1"))?
        .env("DISKREVIEW_MESSAGE", message)
        .status()?;
    match status.code() {
        Some(0) => Ok(()),
        Some(2) => super::review(exe, plan),
        _ => Err(io::Error::other(diskreview_core::i18n::text(
            "Windows не показала уведомление DiskReview.",
        ))),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn executable_is_resolved_from_the_windows_system_directory() {
        let expected = diskreview_core::maintenance::system_dir()
            .unwrap()
            .join(r"WindowsPowerShell\v1.0\powershell.exe");
        assert_eq!(
            super::powershell("").unwrap().get_program(),
            expected.as_os_str()
        );
    }
}
