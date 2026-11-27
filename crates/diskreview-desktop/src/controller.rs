use crate::{AppWindow, DisplayRow};
use diskreview_core::{
    scan::{self, Report, Row, Status},
    state::State,
};
use slint::{ComponentHandle as _, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

const PAGE: usize = 80;

enum Event {
    Progress(String, usize),
    Finished(Report),
}

struct Job {
    stop: Arc<AtomicBool>,
    events: mpsc::Receiver<Event>,
}

#[derive(Default)]
struct Controller {
    state: Option<State>,
    exclusions: Vec<PathBuf>,
    report: Option<Report>,
    selected: Option<usize>,
    page: usize,
    job: Option<Job>,
    _timer: Timer,
}

pub fn connect(window: &AppWindow) {
    let mut controller = Controller::default();
    let preferences = State::open().and_then(|state| {
        let light = state.light()?;
        let exclusions = state.exclusions()?;
        Ok((state, light, exclusions))
    });
    match preferences {
        Ok((state, light, exclusions)) => {
            controller.state = Some(state);
            controller.exclusions = exclusions;
            window.set_light(light);
        }
        Err(error) => window.set_status(format!("Настройки недоступны: {error}").into()),
    }
    window.set_os_name(
        if cfg!(target_os = "windows") {
            "Windows"
        } else {
            "Linux"
        }
        .into(),
    );
    window.set_profile_index(if cfg!(target_os = "windows") { 0 } else { 1 });
    controller.refresh_exclusions(window);
    controller.refresh_results(window);

    let shared = Rc::new(RefCell::new(controller));
    let weak = window.as_weak();
    let weak_controller = Rc::downgrade(&shared);
    shared
        .borrow()
        ._timer
        .start(TimerMode::Repeated, Duration::from_millis(60), move || {
            if let (Some(window), Some(controller)) = (weak.upgrade(), weak_controller.upgrade()) {
                controller.borrow_mut().poll(&window);
            }
        });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_scan_requested(move |folder| {
        if let Some(window) = weak.upgrade() {
            app.borrow_mut().start(&window, folder.as_str());
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_stop_requested(move || {
        if let (Some(window), Some(job)) = (weak.upgrade(), app.borrow().job.as_ref()) {
            job.stop.store(true, Ordering::Relaxed);
            window.set_status("Останавливаем проверку…".into());
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_theme_requested(move |light| {
        if let Some(window) = weak.upgrade() {
            window.set_light(light);
            if let Some(state) = &app.borrow().state
                && let Err(error) = state.set_light(light)
            {
                window.set_status(format!("Тема не сохранена: {error}").into());
            }
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_filters_changed(move || {
        if let Some(window) = weak.upgrade() {
            let mut controller = app.borrow_mut();
            controller.page = 0;
            controller.refresh_results(&window);
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_section_requested(move |section| {
        if let Some(window) = weak.upgrade() {
            window.set_section(section);
            let mut controller = app.borrow_mut();
            controller.page = 0;
            controller.refresh_results(&window);
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_page_requested(move |direction| {
        if let Some(window) = weak.upgrade() {
            let mut controller = app.borrow_mut();
            controller.page = controller.page.saturating_add_signed(direction as isize);
            controller.refresh_results(&window);
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_row_selected(move |id| {
        if let Some(window) = weak.upgrade() {
            let mut controller = app.borrow_mut();
            controller.selected = usize::try_from(id).ok();
            controller.refresh_detail(&window);
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_protect_selected(move || {
        if let Some(window) = weak.upgrade() {
            let mut controller = app.borrow_mut();
            if let Some(path) = controller.selected_row().map(|row| row.path.clone()) {
                controller.change_exclusion(&window, &path, true);
            }
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_add_exclusion(move |path| {
        weak.upgrade().is_some_and(|window| {
            app.borrow_mut()
                .change_exclusion(&window, Path::new(path.as_str()), true)
        })
    });

    let weak = window.as_weak();
    window.on_remove_exclusion(move |path| {
        if let Some(window) = weak.upgrade() {
            shared
                .borrow_mut()
                .change_exclusion(&window, Path::new(path.as_str()), false);
        }
    });
}

impl Controller {
    fn start(&mut self, window: &AppWindow, folder: &str) {
        if self.job.is_some() {
            return;
        }
        let folder = (!folder.is_empty()).then(|| PathBuf::from(folder));
        let exclusions = self.exclusions.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let (send, events) = mpsc::sync_channel(16);
        if let Err(error) = thread::Builder::new()
            .name("diskreview-scan".into())
            .spawn(move || {
                let report = scan::run(folder, &exclusions, &worker_stop, |source, entries| {
                    let _ = send.try_send(Event::Progress(source.to_owned(), entries));
                });
                let _ = send.send(Event::Finished(report));
            })
        {
            window.set_status(format!("Не удалось запустить проверку: {error}").into());
            return;
        }
        self.job = Some(Job { stop, events });
        window.set_busy(true);
        window.set_status("Начинаем проверку…".into());
    }

    fn poll(&mut self, window: &AppWindow) {
        let Some(job) = &self.job else {
            return;
        };
        loop {
            match job.events.try_recv() {
                Ok(Event::Progress(source, entries)) => {
                    if !job.stop.load(Ordering::Relaxed) {
                        window
                            .set_status(format!("Проверяем {source} · записей: {entries}").into());
                    }
                }
                Ok(Event::Finished(mut report)) => {
                    report
                        .rows
                        .sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path)));
                    let label = if report.stopped {
                        "Проверка остановлена · частичный отчёт"
                    } else if report.limited
                        || report.skipped_entries > 0
                        || !report.notes.is_empty()
                    {
                        "Проверка завершена · подробности в журнале"
                    } else {
                        "Проверка завершена"
                    };
                    window.set_status(
                        format!("{label} · источников: {}", report.sources_scanned).into(),
                    );
                    window.set_notes(model(report.notes.iter().map(|note| note.as_str().into())));
                    window.set_scanned(report.scanned_entries.to_string().into());
                    window.set_has_report(true);
                    self.job = None;
                    self.report = Some(report);
                    self.page = 0;
                    self.selected = None;
                    window.set_busy(false);
                    window.set_section(1);
                    self.refresh_results(window);
                    return;
                }
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.job = None;
                    window.set_busy(false);
                    window.set_status("Проверка прервана из-за ошибки.".into());
                    return;
                }
            }
        }
    }

    fn change_exclusion(&mut self, window: &AppWindow, path: &Path, add: bool) -> bool {
        if self.job.is_some() {
            return false;
        }
        let Some(state) = &self.state else {
            window.set_status("Хранилище исключений недоступно.".into());
            return false;
        };
        let change = if add {
            state.add_exclusion(path)
        } else {
            state.remove_exclusion(&path.to_string_lossy())
        };
        match change.and_then(|()| state.exclusions()) {
            Ok(exclusions) => {
                self.exclusions = exclusions;
                self.refresh_exclusions(window);
                self.refresh_results(window);
                window.set_status(
                    if add {
                        "Исключение сохранено."
                    } else {
                        "Исключение убрано. Обновите проверку."
                    }
                    .into(),
                );
                true
            }
            Err(error) => {
                window.set_status(format!("Исключение не обновлено: {error}").into());
                false
            }
        }
    }

    fn refresh_exclusions(&self, window: &AppWindow) {
        window.set_exclusions(model(
            self.exclusions
                .iter()
                .map(|path| path.to_string_lossy().as_ref().into()),
        ));
    }

    fn refresh_results(&mut self, window: &AppWindow) {
        let rows = self
            .report
            .as_ref()
            .map(|report| report.rows.as_slice())
            .unwrap_or_default();
        let query = window.get_query().trim().to_lowercase();
        let filter = if window.get_section() == 2 {
            2
        } else {
            window.get_filter()
        };
        let mut matches = Vec::new();
        let mut cache = 0u64;
        let mut protected = 0;
        for (id, row) in rows.iter().enumerate() {
            let kind = self.status(row);
            if kind == Status::Cache {
                cache = cache.saturating_add(row.size);
            }
            if kind == Status::Protected {
                protected += 1;
            }
            if (filter == 0 || filter == kind_id(kind))
                && (query.is_empty() || row.path.to_string_lossy().to_lowercase().contains(&query))
            {
                matches.push((id, row, kind));
            }
        }
        if self.report.is_some() {
            window.set_cache_size(size_text(cache).into());
            window.set_protected_count(protected.to_string().into());
        }
        let pages = matches.len().div_ceil(PAGE).max(1);
        self.page = self.page.min(pages - 1);
        let visible = matches.iter().skip(self.page * PAGE).take(PAGE);
        if self
            .selected
            .is_some_and(|id| !visible.clone().any(|(row_id, _, _)| *row_id == id))
        {
            self.selected = None;
        }
        window.set_results(model(visible.map(|&(id, row, kind)| DisplayRow {
            id: id as i32,
            name: display_name(row).into(),
            size: size_text(row.size).into(),
            source: row.source.into(),
            status: kind.label().into(),
            kind: kind_id(kind),
        })));
        window.set_page_label(if self.report.is_some() {
            format!("{} / {pages} · строк: {}", self.page + 1, matches.len()).into()
        } else {
            SharedString::default()
        });
        window.set_has_previous(self.page > 0);
        window.set_has_next(self.page + 1 < pages);
        self.refresh_detail(window);
    }

    fn selected_row(&self) -> Option<&Row> {
        self.report.as_ref()?.rows.get(self.selected?)
    }

    fn status(&self, row: &Row) -> Status {
        if scan::is_excluded(&row.path, &self.exclusions) {
            Status::Protected
        } else {
            row.status
        }
    }

    fn refresh_detail(&self, window: &AppWindow) {
        let Some(row) = self.selected_row() else {
            window.set_detail_id(-1);
            window.set_can_protect(false);
            return;
        };
        let excluded = scan::is_excluded(&row.path, &self.exclusions);
        window.set_detail_id(self.selected.unwrap() as i32);
        window.set_detail_name(display_name(row).into());
        window.set_detail_path(row.path.to_string_lossy().as_ref().into());
        let status = self.status(row);
        window.set_detail_status(status.label().into());
        window.set_detail_kind(kind_id(status));
        window.set_detail_reason(
            if excluded {
                "Путь входит в пользовательские исключения."
            } else {
                &row.reason
            }
            .into(),
        );
        window.set_detail_rule(
            row.rule
                .as_deref()
                .filter(|_| !excluded)
                .unwrap_or_default()
                .into(),
        );
        window.set_can_protect(!excluded && self.state.is_some());
    }
}

fn kind_id(status: Status) -> i32 {
    match status {
        Status::Cache => 1,
        Status::Protected => 2,
        Status::Skipped => 3,
    }
}

fn model<T: Clone + 'static>(rows: impl Iterator<Item = T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(rows.collect::<Vec<_>>()))
}

fn display_name(row: &Row) -> &str {
    row.path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("Имя с нестандартной кодировкой")
}

fn size_text(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} Б");
    }
    let mut value = bytes as f64 / 1024.;
    for units in ["КиБ", "МиБ", "ГиБ", "ТиБ"] {
        if value < 1024. || units == "ТиБ" {
            return format!("{value:.1} {units}").replace('.', ",");
        }
        value /= 1024.;
    }
    unreachable!()
}
