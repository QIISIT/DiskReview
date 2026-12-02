use crate::{AppWindow, update};
use diskreview_core::state::State;
use slint::{ComponentHandle as _, Timer, TimerMode};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

type Handoff = Rc<RefCell<Option<(update::Prepared, bool)>>>;

enum ResultEvent {
    Checked(Result<update::CheckedRelease, String>),
    Downloaded(Result<update::Prepared, String>),
}

struct Updates {
    target: Option<update::Target>,
    preferences: Option<State>,
    auto: bool,
    next_check: Instant,
    release: Option<update::Release>,
    prepared: Option<update::Prepared>,
    work: Option<Receiver<ResultEvent>>,
    restart_when_ready: bool,
    handoff: Handoff,
    timer: Timer,
}

pub fn connect(window: &AppWindow) -> Handoff {
    let target = update::target();
    let preferences = State::open().ok();
    let supported = target.is_some() && preferences.is_some();
    let auto = supported
        && preferences
            .as_ref()
            .is_some_and(|state| state.auto_update().unwrap_or(false));
    let notice = update::take_notice();
    window.set_update_version(update::CURRENT.into());
    if update::publisher_disabled() {
        window.set_update_disabled_message(update::disabled_message().into());
    }
    let weak = window.as_weak();
    window.on_update_open_releases(move || {
        if let Some(window) = weak.upgrade()
            && update::open_releases().is_err()
        {
            window.set_update_status(
                diskreview_core::i18n::text("Не удалось открыть страницу выпусков GitHub.").into(),
            );
        }
    });
    window.set_update_auto_available(supported);
    window.set_update_auto(auto);
    window.set_update_status(
        notice
            .unwrap_or(if target.is_some() {
                diskreview_core::i18n::text("Автоматическая проверка использует открытые релизы GitHub без входа в аккаунт.")
            } else {
                diskreview_core::i18n::text("Для установки из приложения нужна официальная сборка DiskReview.")
            })
            .into(),
    );
    if let Some(notice) = notice {
        window.set_status(notice.into());
    }

    let handoff = Handoff::default();
    let state = Rc::new(RefCell::new(Updates {
        target,
        preferences,
        auto,
        next_check: Instant::now() + Duration::from_secs(20),
        release: None,
        prepared: None,
        work: None,
        restart_when_ready: false,
        handoff: handoff.clone(),
        timer: Timer::default(),
    }));

    let weak_state = Rc::downgrade(&state);
    let weak_window = window.as_weak();
    state
        .borrow()
        .timer
        .start(TimerMode::Repeated, Duration::from_millis(200), move || {
            if let (Some(state), Some(window)) = (weak_state.upgrade(), weak_window.upgrade()) {
                state.borrow_mut().poll(&window);
            }
        });

    let updates = state.clone();
    let weak = window.as_weak();
    window.on_update_check(move || {
        if let Some(window) = weak.upgrade() {
            updates.borrow_mut().check(&window);
        }
    });

    let updates = state.clone();
    let weak = window.as_weak();
    window.on_update_auto_changed(move |enable| {
        if let Some(window) = weak.upgrade() {
            let mut state = updates.borrow_mut();
            if !state
                .preferences
                .as_ref()
                .is_some_and(|prefs| prefs.set_auto_update(enable).is_ok())
            {
                window.set_update_auto(state.auto);
                window.set_update_status(
                    diskreview_core::i18n::text("Не удалось сохранить настройку.").into(),
                );
                return;
            }
            state.auto = enable;
            if enable {
                state.next_check = Instant::now();
                if state
                    .release
                    .as_ref()
                    .is_some_and(update::Release::installable)
                    && state.prepared.is_none()
                    && state.work.is_none()
                {
                    state.download(&window, false);
                }
            }
            if state.prepared.is_some() {
                state.ready(&window);
            }
        }
    });

    let updates = state.clone();
    let weak = window.as_weak();
    window.on_update_install(move || {
        if let Some(window) = weak.upgrade() {
            let mut state = updates.borrow_mut();
            if window.get_busy() || state.work.is_some() {
                return;
            }
            if state.prepared.is_some() {
                state.restart();
            } else {
                state.download(&window, true);
            }
        }
    });

    window.on_update_closing(move || {
        let mut state = state.borrow_mut();
        if state.auto || state.restart_when_ready {
            let restart = state.restart_when_ready;
            if let Some(prepared) = state.prepared.take() {
                *state.handoff.borrow_mut() = Some((prepared, restart));
            }
        }
    });
    handoff
}

impl Updates {
    fn start(
        &mut self,
        window: &AppWindow,
        message: &str,
        task: impl FnOnce() -> ResultEvent + Send + 'static,
    ) {
        let (send, receive) = mpsc::channel();
        if thread::Builder::new()
            .name("diskreview-update".into())
            .spawn(move || {
                let _ = send.send(task());
            })
            .is_err()
        {
            self.restart_when_ready = false;
            window.set_update_status(
                diskreview_core::i18n::text("Не удалось запустить проверку обновлений.").into(),
            );
            return;
        }
        self.work = Some(receive);
        window.set_update_busy(true);
        window.set_update_status(message.into());
    }

    fn check(&mut self, window: &AppWindow) {
        if self.work.is_some() {
            return;
        }
        if self.prepared.is_some() {
            self.ready(window);
            return;
        }
        self.next_check = Instant::now() + Duration::from_secs(6 * 60 * 60);
        let target = self.target.clone();
        self.start(
            window,
            diskreview_core::i18n::text("Проверяем GitHub…"),
            move || ResultEvent::Checked(update::check(target.as_ref())),
        );
    }

    fn download(&mut self, window: &AppWindow, restart: bool) {
        if let Some(target) = self.target.clone()
            && let Some(release) = self.release.clone().filter(update::Release::installable)
        {
            self.restart_when_ready = restart;
            self.start(
                window,
                diskreview_core::i18n::text("Скачиваем обновление и проверяем SHA‑256…"),
                move || ResultEvent::Downloaded(update::download(target, release)),
            );
        }
    }

    fn ready(&self, window: &AppWindow) {
        window.set_update_installable(true);
        window.set_update_status(
            if self.auto {
                diskreview_core::i18n::text(
                    "Обновление проверено. Оно установится при выходе из DiskReview.",
                )
            } else {
                diskreview_core::i18n::text("Обновление проверено и готово к установке.")
            }
            .into(),
        );
    }

    fn restart(&mut self) {
        if let Some(prepared) = self.prepared.take() {
            *self.handoff.borrow_mut() = Some((prepared, true));
            let _ = slint::quit_event_loop();
        }
    }

    fn poll(&mut self, window: &AppWindow) {
        if let Some(work) = &self.work {
            let result = match work.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => ResultEvent::Downloaded(Err(
                    diskreview_core::i18n::text("Проверка обновления прервалась.").into(),
                )),
            };
            self.work = None;
            window.set_update_busy(false);
            match result {
                ResultEvent::Checked(Ok(checked)) => {
                    window.set_update_checksums(slint::ModelRc::new(slint::VecModel::from(
                        checked
                            .checksums
                            .into_iter()
                            .map(|(name, digest)| format!("{name}\n{digest}").into())
                            .collect::<Vec<_>>(),
                    )));
                    self.release = checked.newer;
                    let installable = self
                        .release
                        .as_ref()
                        .is_some_and(update::Release::installable);
                    window.set_update_installable(installable);
                    if let Some(release) = &self.release {
                        if installable {
                            window.set_update_status(
                                diskreview_core::localized_format!(
                                    "Доступен DiskReview {}.",
                                    release.version
                                )
                                .into(),
                            );
                            if self.auto {
                                self.download(window, false);
                            }
                        } else {
                            window.set_update_status(diskreview_core::localized_format!("Доступен DiskReview {}. Для этой установки загрузите пакет со страницы релизов GitHub.", release.version).into());
                        }
                    } else {
                        window.set_update_status(
                            diskreview_core::i18n::text("Установлена последняя версия.").into(),
                        );
                    }
                }
                ResultEvent::Downloaded(Ok(prepared)) => {
                    self.prepared = Some(prepared);
                    self.ready(window);
                }
                ResultEvent::Checked(Err(error)) | ResultEvent::Downloaded(Err(error)) => {
                    self.restart_when_ready = false;
                    window.set_update_status(error.into());
                }
            }
        }
        if self.restart_when_ready && self.prepared.is_some() && !window.get_busy() {
            self.restart();
        } else if self.auto
            && self.work.is_none()
            && self.prepared.is_none()
            && Instant::now() >= self.next_check
        {
            self.check(window);
        }
    }
}
