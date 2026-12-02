use super::{Action, startup_error};
use base64::Engine as _;
use std::io::{self, BufRead, BufReader};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, Sender};

fn powershell(script: &str) -> io::Result<Command> {
    let executable =
        diskreview_core::maintenance::system_dir()?.join(r"WindowsPowerShell\v1.0\powershell.exe");
    let encoded: Vec<_> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut command = Command::new(executable);
    command
        .creation_flags(0x08000000)
        .stdin(Stdio::null())
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-STA",
            "-EncodedCommand",
            &base64::engine::general_purpose::STANDARD.encode(encoded),
        ]);
    Ok(command)
}

pub(super) fn run(actions: Sender<Action>, _stop: Receiver<()>) -> io::Result<()> {
    let mut child = powershell(include_str!("notification-area.ps1"))?
        .env(
            "DISKREVIEW_TRAY_OPEN",
            diskreview_core::i18n::text("Открыть DiskReview"),
        )
        .env(
            "DISKREVIEW_TRAY_SCAN",
            diskreview_core::i18n::text("Проверить сейчас"),
        )
        .env("DISKREVIEW_TRAY_QUIT", diskreview_core::i18n::text("Выход"))
        .env("DISKREVIEW_PARENT_PID", std::process::id().to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let output = child.stdout.take().ok_or_else(startup_error)?;
    for line in BufReader::new(output).lines() {
        let action = match line?.trim() {
            "ready" => Action::Ready,
            "open" => Action::Open,
            "scan" => Action::Scan,
            "quit" => Action::Quit,
            _ => continue,
        };
        if actions.send(action).is_err() {
            break;
        }
    }
    let _ = child.wait();
    Err(startup_error())
}

pub(super) fn configure_startup(exe: &Path, enabled: bool) -> io::Result<()> {
    let status = powershell(include_str!("startup.ps1"))?
        .env("DISKREVIEW_EXE", exe)
        .env("DISKREVIEW_ENABLED", if enabled { "1" } else { "0" })
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if !status.success() {
        return Err(startup_error());
    }
    Ok(())
}
