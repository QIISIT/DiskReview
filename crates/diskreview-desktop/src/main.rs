#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

mod controller;
mod instance;
mod session;
mod update;
mod update_ui;

use diskreview_core::{scan, state::State};
use slint::ComponentHandle as _;
use std::error::Error;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

slint::include_modules!();

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [] => launch_window()?,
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
        _ => return Err("используйте diskreview --help для просмотра команд".into()),
    }
    Ok(())
}

fn launch_window() -> Result<(), Box<dyn Error>> {
    if let Err(message) = session::require_display() {
        session::show_message(&message);
        return Err(message.into());
    }
    let instance = match instance::Launch::claim() {
        Ok(instance::Launch::Primary(instance)) => instance,
        Ok(instance::Launch::AlreadyRunning) => {
            eprintln!("DiskReview: DiskReview уже запущен. Открыто существующее окно.");
            return Ok(());
        }
        Err(error) => {
            let message = format!("Не удалось проверить, запущена ли программа: {error}");
            session::show_message(&message);
            return Err(message.into());
        }
    };
    let launched = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_window(instance)));
    match launched {
        Ok(result) => result,
        Err(payload) => {
            let message = session::humanize_panic(&payload);
            session::show_message(&message);
            Err(message.into())
        }
    }
}

fn run_window(instance: instance::Instance) -> Result<(), Box<dyn Error>> {
    let app = AppWindow::new()?;
    controller::connect(&app, instance);
    let handoff = update_ui::connect(&app);
    app.run()?;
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
