use crate::{AppWindow, StartupRow};
use diskreview_core::startup::{self, Change, Report};
use slint::{ComponentHandle as _, ModelRc, Timer, TimerMode, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

type ResultWork = (Report, Option<Result<(), String>>);

#[derive(Default)]
struct StartupUi {
    report: Report,
    worker: Option<Receiver<ResultWork>>,
    timer: Timer,
}

pub fn connect(window: &AppWindow) {
    let state = Rc::new(RefCell::new(StartupUi::default()));
    let weak = window.as_weak();
    let timer_state = Rc::downgrade(&state);
    state
        .borrow()
        .timer
        .start(TimerMode::Repeated, Duration::from_millis(200), move || {
            if let (Some(window), Some(state)) = (weak.upgrade(), timer_state.upgrade()) {
                state.borrow_mut().poll(&window);
            }
        });

    let refresh = state.clone();
    let weak = window.as_weak();
    window.on_startup_refresh(move || {
        if let Some(window) = weak.upgrade() {
            refresh.borrow_mut().start(&window, || None);
        }
    });
    let weak = window.as_weak();
    window.on_startup_change(move |id, change| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let Ok(id) = usize::try_from(id) else {
            return;
        };
        let mut state = state.borrow_mut();
        if change == 3 {
            let Some(backup) = state.report.backups.get(id).cloned() else {
                return;
            };
            state.start(&window, move || Some(startup::restore(&backup.path)));
        } else {
            let Some(entry) = state.report.entries.get(id).cloned() else {
                return;
            };
            let action = match change {
                0 => Change::Disable,
                1 => Change::Enable,
                2 => Change::Delay,
                _ => return,
            };
            state.start(&window, move || Some(startup::apply(&entry, action)));
        }
    });
}

impl StartupUi {
    fn start(
        &mut self,
        window: &AppWindow,
        action: impl FnOnce() -> Option<Result<(), String>> + Send + 'static,
    ) {
        if self.worker.is_some() {
            return;
        }
        let (send, receive) = mpsc::channel();
        self.worker = Some(receive);
        window.set_startup_busy(true);
        window.set_startup_status(
            diskreview_core::i18n::text("Проверяем данные автозапуска…").into(),
        );
        std::thread::spawn(move || {
            let operation = action();
            let _ = send.send((startup::scan(), operation));
        });
    }

    fn poll(&mut self, window: &AppWindow) {
        let Some(result) = self.worker.as_ref().map(Receiver::try_recv) else {
            return;
        };
        match result {
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => window.set_startup_status(
                diskreview_core::i18n::text("Проверка автозапуска прервалась.").into(),
            ),
            Ok((report, operation)) => {
                self.report = report;
                self.show(window);
                let mut status = match operation {
                    Some(Ok(())) => {
                        diskreview_core::i18n::text("Готово. Изменение записано в Windows.")
                            .to_owned()
                    }
                    Some(Err(error)) => diskreview_core::localized_format!(
                        "Не удалось завершить изменение. Проверьте состояние записи. {error}",
                        error = error
                    ),
                    None if self.report.entries.is_empty() => {
                        diskreview_core::i18n::text("Записи автозапуска не найдены.").into()
                    }
                    None => diskreview_core::localized_format!(
                        "Записей автозапуска: {}.",
                        self.report.entries.len()
                    ),
                };
                if !self.report.notes.is_empty() {
                    status.push_str(&diskreview_core::localized_format!(
                        " Часть источников недоступна. {}",
                        self.report.notes[0]
                    ));
                }
                window.set_startup_status(status.into());
            }
        }
        self.worker = None;
        window.set_startup_busy(false);
    }

    fn show(&self, window: &AppWindow) {
        let rows: Vec<_> = self
            .report
            .entries
            .iter()
            .enumerate()
            .map(|(id, entry)| StartupRow {
                id: id as i32,
                name: entry.name.as_str().into(),
                location: entry.location.as_str().into(),
                target: entry.target.as_str().into(),
                mode: if entry.enabled {
                    diskreview_core::i18n::text("Включено")
                } else {
                    diskreview_core::i18n::text("Выключено")
                }
                .into(),
                can_toggle: entry.editable,
                enabled: entry.enabled,
                can_delay: entry.delay.as_deref().is_some_and(|delay| delay != "PT2M"),
            })
            .collect();
        let backups: Vec<_> = self
            .report
            .backups
            .iter()
            .enumerate()
            .map(|(id, backup)| StartupRow {
                id: id as i32,
                name: backup.name.as_str().into(),
                location: diskreview_core::i18n::text("Резервная копия автозапуска").into(),
                target: backup.path.to_string_lossy().as_ref().into(),
                ..Default::default()
            })
            .collect();
        window.set_startup_entries(ModelRc::new(VecModel::from(rows)));
        window.set_startup_backups(ModelRc::new(VecModel::from(backups)));
    }
}
