#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

mod controller;
mod instance;
#[cfg(windows)]
mod restore_history;
mod schedule;
mod session;
#[cfg(windows)]
mod startup_ui;
mod tray;
mod update;
mod update_ui;
mod window_geometry;

use diskreview_core::{scan, state::State};
use std::error::Error;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

slint::include_modules!();

fn main() -> Result<(), Box<dyn Error>> {
    diskreview_core::i18n::set_english(State::read_english().unwrap_or(false));
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        #[cfg(windows)]
        [flag, id, payload] if flag == "--registry-shared-dlls" => {
            diskreview_core::registry_cleanup::machine_action(
                id.to_str()
                    .ok_or(diskreview_core::i18n::text("Некорректная сессия"))?,
                payload
                    .to_str()
                    .ok_or(diskreview_core::i18n::text("Некорректное действие"))?,
            )?;
        }
        [] => launch_window(false, false)?,
        [flag] if flag == "--start-minimized" => launch_window(false, true)?,
        [flag] if flag == "--scheduled-scan" => schedule::run()?,
        [flag, id] if flag == "--review-scheduled" => {
            State::open()?.request_plan(
                id.to_str()
                    .ok_or(diskreview_core::i18n::text("Код плана недоступен"))?
                    .parse()?,
            )?;
            launch_window(false, false)?;
        }
        [flag] if flag == "--review-scheduled" => launch_window(true, false)?,
        [flag] if flag == "--help" => {
            println!(
                "DiskReview\n  diskreview\n  diskreview --version\n  diskreview --licenses\n  diskreview --scan-json [--folder АБСОЛЮТНЫЙ_ПУТЬ]"
            );
        }
        [flag] if flag == "--version" => println!("{}", update::CURRENT),
        [flag] if flag == "--licenses" => {
            println!("{}", include_str!("../../../LICENSE"));
            print!("{}", include_str!("../ui/icons/LICENSE-Lucide.txt"));
        }
        [flag] if flag == "--scan-json" => scan_json(None)?,
        [flag, folder_option, folder] if flag == "--scan-json" && folder_option == "--folder" => {
            scan_json(Some(PathBuf::from(folder)))?;
        }
        _ => {
            return Err(diskreview_core::i18n::text(
                "используйте diskreview --help для просмотра команд",
            )
            .into());
        }
    }
    Ok(())
}

fn launch_window(scheduled_review: bool, start_hidden: bool) -> Result<(), Box<dyn Error>> {
    if let Err(message) = session::require_display() {
        session::show_message(&message);
        return Err(message.into());
    }
    if scheduled_review {
        State::open()?.request_scheduled_review()?;
    }
    let instance = match instance::Launch::claim() {
        Ok(instance::Launch::Primary(instance)) => instance,
        Ok(instance::Launch::AlreadyRunning) => {
            if !scheduled_review && !start_hidden {
                already_running();
            }
            return Ok(());
        }
        Err(error) => {
            let message = diskreview_core::localized_format!(
                "Не удалось проверить, запущена ли программа: {error}",
                error = error
            );
            session::show_message(&message);
            return Err(message.into());
        }
    };
    let launched = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_window(instance, start_hidden)
    }));
    match launched {
        Ok(result) => result,
        Err(payload) => {
            let message = session::humanize_panic(&payload);
            session::show_message(&message);
            Err(message.into())
        }
    }
}

fn already_running() {
    const MESSAGE: &str = "DiskReview уже запущен. Открыто существующее окно.";
    let message = diskreview_core::i18n::text(MESSAGE);
    if let Some(path) = std::env::var_os("DISKREVIEW_INSTANCE_NOTICE") {
        let _ = std::fs::write(path, message);
    }
    eprintln!("DiskReview: {message}");
    #[cfg(target_os = "windows")]
    if std::env::var_os("DISKREVIEW_INSTANCE_NOTICE").is_none() {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            MB_ICONINFORMATION, MB_OK, MB_SETFOREGROUND, MessageBoxW,
        };
        let wide = |text: &str| {
            OsStr::new(text)
                .encode_wide()
                .chain([0])
                .collect::<Vec<u16>>()
        };
        let text = wide(message);
        let title = wide("DiskReview");
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND,
            );
        }
    }
}

fn run_window(instance: instance::Instance, start_hidden: bool) -> Result<(), Box<dyn Error>> {
    let app = AppWindow::new()?;
    use slint::ComponentHandle as _;
    app.global::<Locale>()
        .on_text(|msg| diskreview_core::i18n::text(msg.as_str()).into());
    app.global::<Locale>()
        .set_preferred_english(diskreview_core::i18n::english());
    let weak = app.as_weak();
    app.global::<Locale>().on_set_language(move |english| {
        if let Some(app) = weak.upgrade() {
            match State::open().and_then(|s| s.set_english(english)) {
                Ok(()) => app.global::<Locale>().set_preferred_english(english),
                Err(e) => app.set_status(e.to_string().into()),
            }
        }
    });
    controller::connect(&app, instance);
    schedule::connect(&app);
    #[cfg(windows)]
    startup_ui::connect(&app);
    let handoff = update_ui::connect(&app);
    let _tray = tray::connect(&app, start_hidden)?;
    let _geometry = window_geometry::connect(&app);
    slint::run_event_loop_until_quit()?;
    if let Some((prepared, restart)) = handoff.borrow_mut().take() {
        update::finish(prepared, restart);
    }
    Ok(())
}

fn scan_json(folder: Option<PathBuf>) -> Result<(), Box<dyn Error>> {
    let exclusions = State::read_saved_exclusions()?;
    let report = scan::run(folder, &exclusions, &AtomicBool::new(false), |_, _| {});
    serde_json::to_writer_pretty(io::stdout().lock(), &report)?;
    println!();
    Ok(())
}
