#[cfg(target_os = "linux")]
#[path = "schedule/linux.rs"]
mod platform;
#[cfg(target_os = "windows")]
#[path = "schedule/windows.rs"]
mod platform;

use crate::AppWindow;
use diskreview_core::{
    scan,
    state::{Schedule, State},
};
use slint::{ComponentHandle as _, Timer, TimerMode};
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::Path;
use std::rc::Rc;
use std::sync::{atomic::AtomicBool, mpsc};
use std::time::Duration;

pub fn connect(window: &AppWindow) {
    let saved = State::open().and_then(|state| state.schedule());
    let available = saved.is_ok();
    show(window, saved.unwrap_or_default());
    window.set_schedule_available(available);
    window.set_schedule_status(
        if available {
            "Проверка запускается по местному времени. Результат открывается из уведомления."
        } else {
            "Не удалось прочитать настройки расписания."
        }
        .into(),
    );

    let worker = Rc::new(RefCell::new((
        None::<mpsc::Receiver<Result<Schedule, String>>>,
        Timer::default(),
    )));
    let weak = window.as_weak();
    let running = Rc::downgrade(&worker);
    worker
        .borrow()
        .1
        .start(TimerMode::Repeated, Duration::from_millis(250), move || {
            let (Some(window), Some(running)) = (weak.upgrade(), running.upgrade()) else {
                return;
            };
            let mut running = running.borrow_mut();
            let result = match running.0.as_ref().map(mpsc::Receiver::try_recv) {
                Some(Ok(result)) => result,
                Some(Err(mpsc::TryRecvError::Disconnected)) => {
                    Err("Процесс регистрации расписания прервался.".into())
                }
                _ => return,
            };
            running.0 = None;
            window.set_schedule_saving(false);
            match result {
                Ok(schedule) => {
                    show(&window, schedule);
                    window.set_schedule_status(
                        if schedule.enabled {
                            "Расписание включено."
                        } else {
                            "Расписание выключено."
                        }
                        .into(),
                    );
                }
                Err(error) => window.set_schedule_status(error.into()),
            }
        });

    let weak = window.as_weak();
    window.on_schedule_apply(move |enabled, weekly, time| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        if worker.borrow().0.is_some() {
            return;
        }
        let Some(next) = parse(enabled, weekly == 1, time.as_str()) else {
            window.set_schedule_status(
                "Введите местное время в формате ЧЧ:ММ, например 18:00.".into(),
            );
            return;
        };
        let (send, receive) = mpsc::channel();
        window.set_schedule_saving(true);
        window.set_schedule_status("Сохраняем расписание…".into());
        worker.borrow_mut().0 = Some(receive);
        std::thread::spawn(move || {
            let _ = send.send(apply(next));
        });
    });
}

fn apply(next: Schedule) -> Result<Schedule, String> {
    let state = State::open().map_err(|e| e.to_string())?;
    let previous = state.schedule().map_err(|e| e.to_string())?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    if let Err(error) = platform::configure(&exe, next).and_then(|()| {
        state
            .set_schedule(next)
            .map_err(|error| std::io::Error::other(error.to_string()))
    }) {
        let recovery = platform::configure(&exe, previous);
        return Err(match recovery {
            Ok(()) => {
                format!("Расписание не обновлено. Сохранённые настройки восстановлены. {error}")
            }
            Err(recovery) => format!(
                "Расписание не обновлено. Не удалось восстановить регистрацию в системе. {error}. {recovery}"
            ),
        });
    }
    Ok(next)
}

fn show(window: &AppWindow, schedule: Schedule) {
    window.set_schedule_enabled(schedule.enabled);
    window.set_schedule_frequency(i32::from(schedule.weekly));
    window.set_schedule_time(schedule.time().into());
}

fn parse(enabled: bool, weekly: bool, time: &str) -> Option<Schedule> {
    let (hour, minute) = time.trim().split_once(':')?;
    let digits = |part: &str| part.len() == 2 && part.bytes().all(|b| b.is_ascii_digit());
    if !digits(hour) || !digits(minute) {
        return None;
    }
    let hour = hour.parse().ok()?;
    let minute = minute.parse().ok()?;
    (hour < 24 && minute < 60).then_some(Schedule {
        enabled,
        weekly,
        hour,
        minute,
    })
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let Some(exclusions) = State::scheduled_scan_inputs()? else {
        return Ok(());
    };
    let report = scan::cleanup_scan(
        scan::Depth::Quick,
        &exclusions,
        &AtomicBool::new(false),
        |_, _| {},
    );
    if State::scheduled_scan_inputs()?.is_none() {
        return Ok(());
    }
    let mut seen = HashSet::new();
    let bytes = report
        .rows
        .iter()
        .filter_map(scan::Row::candidate)
        .filter(|candidate| seen.insert(candidate.path()))
        .fold(0u64, |total, candidate| {
            total.saturating_add(candidate.size())
        });
    if let Some(message) = notification_text(bytes, report.limited) {
        platform::notify(&std::env::current_exe()?, &message)?;
    }

    Ok(())
}

fn notification_text(bytes: u64, limited: bool) -> Option<String> {
    if bytes == 0 {
        return limited.then(|| {
            "Достигнут предел проверки. Откройте DiskReview для просмотра результатов.".into()
        });
    }
    let amount = crate::controller::size_text(bytes);
    let estimate = if limited { "не менее " } else { "" };
    Some(format!(
        "Доступно для проверки: {estimate}{amount}. Откройте результаты, чтобы выбрать файлы."
    ))
}

fn review(exe: &Path) -> std::io::Result<()> {
    std::process::Command::new(exe)
        .arg("--review-scheduled")
        .spawn()
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn notifications_keep_small_sizes_and_distinguish_incomplete_results() {
        let small = notification_text(53, false).unwrap();
        assert!(small.contains(&crate::controller::size_text(53)));
        assert!(notification_text(0, false).is_none());
        assert!(notification_text(0, true).unwrap().contains("предел"));
        assert!(notification_text(1024, true).unwrap().contains("не менее"));
    }

    #[test]
    fn accepts_local_time_and_rejects_invalid_schedule_input() {
        assert_eq!(parse(true, true, "00:03").unwrap().time(), "00:03");
        for invalid in ["24:00", "12:60", "8:00", "01:2", "-1:01", "12:30:00"] {
            assert!(parse(true, false, invalid).is_none(), "{invalid}");
        }
    }
}
