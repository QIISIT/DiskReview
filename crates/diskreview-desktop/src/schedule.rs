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
use std::path::Path;
use std::rc::Rc;
use std::sync::{atomic::AtomicBool, mpsc};
use std::time::Duration;

pub fn connect(window: &AppWindow) {
    window.set_schedule_auto_safe(State::open().and_then(|s| s.auto_safe()).unwrap_or(false));
    let weak = window.as_weak();
    window.on_schedule_auto_change(move |on| {
        if let Some(w) = weak.upgrade() {
            match State::open().and_then(|s| s.set_auto_safe(on)) {
                Ok(()) => w.set_schedule_auto_safe(on),
                Err(e) => w.set_schedule_status(e.to_string().into()),
            }
        }
    });
    let saved = State::open().and_then(|state| state.schedule());
    let available = saved.is_ok();
    show(window, saved.unwrap_or_default());
    window.set_schedule_available(available);
    window.set_schedule_status(
        if available {
            diskreview_core::i18n::text(
                "Проверка запускается по местному времени. Результат открывается из уведомления.",
            )
        } else {
            diskreview_core::i18n::text("Не удалось прочитать настройки расписания.")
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
                Some(Err(mpsc::TryRecvError::Disconnected)) => Err(diskreview_core::i18n::text(
                    "Процесс регистрации расписания прервался.",
                )
                .into()),
                _ => return,
            };
            running.0 = None;
            window.set_schedule_saving(false);
            match result {
                Ok(schedule) => {
                    show(&window, schedule);
                    window.set_schedule_status(
                        if schedule.enabled {
                            diskreview_core::i18n::text("Расписание включено.")
                        } else {
                            diskreview_core::i18n::text("Расписание выключено.")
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
                diskreview_core::i18n::text(
                    "Введите местное время в формате ЧЧ:ММ, например 18:00.",
                )
                .into(),
            );
            return;
        };
        let (send, receive) = mpsc::channel();
        window.set_schedule_saving(true);
        window.set_schedule_status(diskreview_core::i18n::text("Сохраняем расписание…").into());
        worker.borrow_mut().0 = Some(receive);
        std::thread::spawn(move || {
            let _ = send.send(apply(next));
        });
    });
}

fn apply(next: Schedule) -> Result<Schedule, String> {
    let state = State::open().map_err(|e| e.to_string())?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    state
        .configure_schedule(next, |schedule| platform::configure(&exe, schedule))
        .map_err(|error| error.to_string())?;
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
    notify_scan(&exclusions, true)
}

pub(crate) fn run_on_demand() -> Result<(), String> {
    let exclusions = State::read_saved_exclusions().map_err(|error| error.to_string())?;
    notify_scan(&exclusions, false).map_err(|error| error.to_string())
}

fn notify_scan(
    exclusions: &[std::path::PathBuf],
    scheduled: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut report = scan::cleanup_scan(
        scan::Depth::Quick,
        exclusions,
        &AtomicBool::new(false),
        |_, _| {},
    );
    if scheduled && State::scheduled_scan_inputs()?.is_none() {
        return Ok(());
    }
    let mut state = State::open()?;
    let mut moved = 0;
    if scheduled && state.auto_safe()? {
        let result = diskreview_core::operations::clean_scheduled(&report)?;
        let done = result
            .items
            .iter()
            .filter(|i| i.outcome == diskreview_core::operations::Outcome::Moved)
            .map(|i| &i.path)
            .collect::<std::collections::BTreeSet<_>>();
        moved = done.len();
        report.rows.retain(|r| !done.contains(&r.path));
    }
    let plan = scan::ReadyPlan::from_report(&report);
    let (count, bytes, limited) = plan.summary();
    let id = state.save_ready_plan(&plan)?;
    let message = notification_text(count, bytes, limited).or_else(|| {
        if moved > 0 {
            return Some(diskreview_core::localized_format!(
                "По расписанию перенесено в корзину: {moved}. См. журнал.",
                moved = moved
            ));
        }
        (!scheduled).then(|| {
            diskreview_core::i18n::text("Быстрая проверка завершена. Файлы для очистки не найдены.")
                .into()
        })
    });
    if let Some(message) = message {
        platform::notify(&std::env::current_exe()?, &message, id)?;
    }

    Ok(())
}

fn notification_text(count: usize, bytes: u64, limited: bool) -> Option<String> {
    if count == 0 {
        return limited.then(|| {
            diskreview_core::i18n::text(
                "Достигнут предел проверки. Откройте DiskReview для просмотра результатов.",
            )
            .into()
        });
    }
    let amount = crate::controller::size_text(bytes);
    let estimate = if limited {
        diskreview_core::i18n::text("не менее ")
    } else {
        ""
    };
    Some(diskreview_core::localized_format!(
        "Готово к проверке: {count} файлов, {estimate}{amount}. Откройте план.",
        count = count,
        estimate = estimate,
        amount = amount
    ))
}

fn review(exe: &Path, id: i64) -> std::io::Result<()> {
    std::process::Command::new(exe)
        .arg("--review-scheduled")
        .arg(id.to_string())
        .spawn()
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn notifications_keep_small_sizes_and_distinguish_incomplete_results() {
        let small = notification_text(1, 53, false).unwrap();
        assert!(small.contains(&crate::controller::size_text(53)));
        assert!(notification_text(0, 0, false).is_none());
        assert!(notification_text(0, 0, true).unwrap().contains("предел"));
        assert!(
            notification_text(2, 1024, true)
                .unwrap()
                .contains("не менее")
        );
    }

    #[test]
    fn accepts_local_time_and_rejects_invalid_schedule_input() {
        assert_eq!(parse(true, true, "00:03").unwrap().time(), "00:03");
        for invalid in ["24:00", "12:60", "8:00", "01:2", "-1:01", "12:30:00"] {
            assert!(parse(true, false, invalid).is_none(), "{invalid}");
        }
    }
}
