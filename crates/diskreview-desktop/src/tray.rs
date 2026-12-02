#[cfg(target_os = "linux")]
#[path = "tray/linux.rs"]
mod platform;
#[cfg(windows)]
#[path = "tray/windows.rs"]
mod platform;

use crate::{AppWindow, controller::raise_window};
use diskreview_core::state::State;
use slint::winit_030::WinitWindowAccessor as _;
use slint::{CloseRequestResponse, ComponentHandle as _, Timer, TimerMode};
use std::cell::RefCell;
use std::io;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

const PREFERENCE: &str = "tray.behavior";

#[derive(Clone, Copy)]
struct Settings {
    hide: bool,
    startup: bool,
}

impl Settings {
    fn parse(value: Option<&str>) -> Self {
        Self {
            hide: !matches!(value, Some("0,0" | "0,1")),
            startup: matches!(value, Some("0,1" | "1,1")),
        }
    }

    fn encode(self) -> String {
        format!("{},{}", u8::from(self.hide), u8::from(self.startup))
    }
}

#[derive(Clone, Copy)]
enum Action {
    Open,
    Scan,
    Quit,
    Ready,
    Unavailable,
}

#[cfg(any(target_os = "linux", test))]
fn named_action(id: i32) -> Option<Action> {
    match id {
        1 => Some(Action::Open),
        2 => Some(Action::Scan),
        3 => Some(Action::Quit),
        _ => None,
    }
}

struct Session {
    settings: Settings,
    ready: bool,
    startup_deadline: Option<Instant>,
    actions: Receiver<Action>,
    save: Option<Receiver<Result<Settings, String>>>,
    scan: Option<Receiver<Result<(), String>>>,
}

pub struct Tray {
    _timer: Timer,
    _stop: Sender<()>,
}

pub fn connect(window: &AppWindow, start_hidden: bool) -> Result<Tray, slint::PlatformError> {
    let settings = Settings::parse(
        State::open()
            .and_then(|state| state.preference(PREFERENCE))
            .ok()
            .flatten()
            .as_deref(),
    );
    window.set_tray_hide(settings.hide);
    window.set_tray_startup(settings.startup);

    let (send, actions) = mpsc::channel();
    let (shutdown, stop) = mpsc::channel();
    let initial_actions = send.clone();
    std::thread::spawn(move || {
        if platform::run(send, stop).is_err() {
            let _ = initial_actions.send(Action::Unavailable);
        }
    });
    if !start_hidden {
        window.show()?;
    }
    let session = Rc::new(RefCell::new(Session {
        settings,
        ready: false,
        startup_deadline: start_hidden.then(|| Instant::now() + Duration::from_secs(8)),
        actions,
        save: None,
        scan: None,
    }));

    let ui = session.clone();
    let weak = window.as_weak();
    window.window().on_close_requested(move || {
        let Some(window) = weak.upgrade() else {
            return CloseRequestResponse::HideWindow;
        };
        if prevent_busy_exit(&window) {
            return CloseRequestResponse::KeepWindowShown;
        }
        let current = ui.borrow();
        if current.ready && current.settings.hide {
            return CloseRequestResponse::HideWindow;
        }
        window.invoke_update_closing();
        let _ = slint::quit_event_loop();
        CloseRequestResponse::HideWindow
    });

    let ui = session.clone();
    let weak = window.as_weak();
    window.on_tray_save(move |hide, startup| {
        let Some(window) = weak.upgrade() else { return };
        let mut session = ui.borrow_mut();
        if session.save.is_some() {
            return;
        }
        let next = Settings { hide, startup };
        let old = session.settings;
        let (send, recv) = mpsc::channel();
        session.save = Some(recv);
        window.set_tray_saving(true);
        std::thread::spawn(move || {
            let _ = send.send(save(old, next));
        });
    });

    let timer = Timer::default();
    let weak = window.as_weak();
    timer.start(TimerMode::Repeated, Duration::from_millis(200), move || {
        if let Some(window) = weak.upgrade() {
            session.borrow_mut().poll(&window);
        }
    });
    Ok(Tray {
        _timer: timer,
        _stop: shutdown,
    })
}

fn prevent_busy_exit(window: &AppWindow) -> bool {
    if !window.get_busy() {
        return false;
    }
    if window.get_cancelable() {
        window.invoke_stop_requested();
    } else {
        window.set_status("Дождитесь завершения текущей операции.".into());
    }
    true
}

fn save(old: Settings, next: Settings) -> Result<Settings, String> {
    let state = State::open().map_err(|error| error.to_string())?;
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    if old.startup != next.startup {
        platform::configure_startup(&exe, next.startup).map_err(|error| error.to_string())?;
    }
    if let Err(error) = state.set_preference(PREFERENCE, Some(&next.encode())) {
        if old.startup != next.startup {
            platform::configure_startup(&exe, old.startup)
                .map_err(|rollback| format!("Параметры не сохранены. Не удалось восстановить автозапуск. {error}. {rollback}"))?;
        }
        return Err(error.to_string());
    }
    Ok(next)
}

impl Session {
    fn poll(&mut self, window: &AppWindow) {
        while let Ok(action) = self.actions.try_recv() {
            match action {
                Action::Ready => {
                    self.ready = true;
                    self.startup_deadline = None;
                    window.set_tray_status("Значок доступен в области уведомлений.".into());
                }
                Action::Unavailable => {
                    self.ready = false;
                    self.startup_deadline = None;
                    let _ = window.show();
                    window.set_tray_status(
                        "Область уведомлений недоступна. Окно можно закрыть обычным способом."
                            .into(),
                    );
                }
                Action::Open => {
                    self.startup_deadline = None;
                    raise_window(window);
                }
                Action::Scan if self.scan.is_none() => {
                    let (send, recv) = mpsc::channel();
                    self.scan = Some(recv);
                    std::thread::spawn(move || {
                        let _ = send.send(crate::schedule::run_on_demand());
                    });
                }
                Action::Quit => {
                    if prevent_busy_exit(window) {
                        raise_window(window);
                        continue;
                    }
                    window.invoke_update_closing();
                    let _ = slint::quit_event_loop();
                }
                Action::Scan => (),
            }
        }
        if self.startup_deadline.is_some_and(|at| Instant::now() >= at) {
            self.startup_deadline = None;
            let _ = window.show();
        }
        if let Some(receiver) = &self.save {
            let result = match receiver.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err("Сохранение фонового режима прервалось.".into()))
                }
                Err(mpsc::TryRecvError::Empty) => None,
            };
            if let Some(result) = result {
                self.save = None;
                window.set_tray_saving(false);
                let message = match result {
                    Ok(settings) => {
                        self.settings = settings;
                        "Фоновый режим обновлён.".into()
                    }
                    Err(error) => error,
                };
                window.set_tray_hide(self.settings.hide);
                window.set_tray_startup(self.settings.startup);
                window.set_tray_status(message.into());
            }
        }
        if let Some(receiver) = &self.scan {
            match receiver.try_recv() {
                Ok(result) => {
                    self.scan = None;
                    if let Err(error) = result {
                        window.set_tray_status(error.into());
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => self.scan = None,
                Err(mpsc::TryRecvError::Empty) => (),
            }
        }
        if self.ready
            && self.startup_deadline.is_none()
            && self.settings.hide
            && !window.get_busy()
            && window
                .window()
                .with_winit_window(|winit| winit.is_minimized() == Some(true))
                .unwrap_or_default()
        {
            window.window().set_minimized(false);
            let _ = window.hide();
        }
    }
}

fn startup_error() -> io::Error {
    io::Error::other("Регистрация запуска при входе недоступна.")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn closing_to_tray_defaults_on_and_login_defaults_off() {
        let defaults = Settings::parse(None);
        assert!(defaults.hide);
        assert!(!defaults.startup);
        for hide in [true, false] {
            for startup in [true, false] {
                let original = Settings { hide, startup };
                let restored = Settings::parse(Some(&original.encode()));
                assert_eq!(restored.hide, hide);
                assert_eq!(restored.startup, startup);
            }
        }
    }

    #[test]
    fn the_menu_only_exposes_open_scan_and_quit() {
        assert!(matches!(named_action(1), Some(Action::Open)));
        assert!(matches!(named_action(2), Some(Action::Scan)));
        assert!(matches!(named_action(3), Some(Action::Quit)));
        assert!(named_action(4).is_none());
    }
}
