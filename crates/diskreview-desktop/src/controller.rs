use crate::{
    AppWindow, CleanupCategoryRow, DisplayRow, JournalRow, LeftoverRow, MapRow, MapTile, PlanRow,
    RegistryRow, ServiceRow, SystemRow,
};
#[cfg(windows)]
use crate::{EditorRow, InstallRow};
use diskreview_core::{
    custom_rules::CustomRule,
    inventory::{self, Inventory},
    maintenance::{self, Action, Component, Mode, Scenario, Service, ServiceList},
    operations::{self, Batch, Outcome, RemovalMode},
    registry_cleanup::{self, Category as RegistryCategory, RegistryEntry},
    scan::{self, Candidate, Category, Depth, Report, Row, Status},
    space_map as space,
    state::{Appearance, JournalDecision, JournalEntry, State},
};
#[cfg(windows)]
use diskreview_core::{
    install_monitor as install, privacy, registry_editor as editor, registry_snapshot as snapshots,
};
use slint::{Color, ComponentHandle as _, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

const PAGE: usize = 80;
type RegistryScan = Result<Vec<RegistryEntry>, String>;

enum Event {
    #[cfg(windows)]
    RestoreList(Vec<crate::restore_history::Backup>, Vec<String>),
    PlanExpired,
    #[cfg(windows)]
    ServicingScan(Result<Vec<maintenance::update_leftovers::Estimate>, String>),
    #[cfg(windows)]
    ServicingDone(Result<String, String>),
    Progress(String),
    Scanned(Report, Depth, Option<RegistryScan>),
    RegistryScanned(RegistryScan),
    MapScanned(std::io::Result<space::Tree>),
    MapReviewed(space::Review),
    MapCleaned(Result<Batch, String>),
    #[cfg(windows)]
    PrivacyScanned(Result<privacy::Plan, String>),
    #[cfg(windows)]
    PrivacyApplied(Result<(String, Vec<String>), String>),
    #[cfg(windows)]
    SnapshotsListed(
        Result<Vec<snapshots::SavedSnapshot>, String>,
        Option<String>,
    ),
    #[cfg(windows)]
    SnapshotsCompared(Result<snapshots::Difference, String>),
    #[cfg(windows)]
    SnapshotExported(Result<(), String>),
    #[cfg(windows)]
    EditorSearched(Result<editor::Matches, String>),
    #[cfg(windows)]
    EditorBackups(Result<Vec<editor::Backup>, String>, String),
    #[cfg(windows)]
    InstallStarted(Result<install::Watch, String>),
    #[cfg(windows)]
    InstallFinished(Result<install::Report, String>),
    #[cfg(windows)]
    InstallLoaded(
        Result<Option<install::Report>, String>,
        Result<Vec<PathBuf>, String>,
    ),
    #[cfg(windows)]
    InstallApplied(
        Result<String, String>,
        Result<Vec<PathBuf>, String>,
        Option<usize>,
    ),
    RegistryApplied(Result<String, String>, RegistryScan),
    InventoryUpdated(Inventory),
    Services(Result<ServiceList, String>),
    MaintenanceResult(
        Result<maintenance::Outcome, maintenance::Failure>,
        Option<String>,
    ),
    Maintained(Option<Inventory>),
    Cleaned(Result<Batch, String>),
}

type RemovalWork =
    Box<dyn FnOnce(RemovalMode, &AtomicBool, &mpsc::SyncSender<Event>) -> Event + Send>;
struct PendingRemoval {
    work: RemovalWork,
    section: i32,
    expires: Instant,
    paths: Vec<PathBuf>,
    reviewing_paths: bool,
}

impl PendingRemoval {
    fn current_for(&self, section: i32, now: Instant) -> bool {
        self.section == section && now < self.expires
    }

    fn confirmed_mode(&self) -> Option<RemovalMode> {
        if self.paths.is_empty() {
            Some(RemovalMode::Permanent)
        } else if self.reviewing_paths {
            Some(RemovalMode::PermanentReviewed)
        } else {
            None
        }
    }
}

struct Job {
    stop: Arc<AtomicBool>,
    events: mpsc::Receiver<Event>,
}

type FileGroup = (Category, &'static str);

#[derive(Default)]
struct Controller {
    #[cfg(windows)]
    servicing: Vec<maintenance::update_leftovers::Estimate>,
    state: Option<State>,
    #[cfg(windows)]
    restore_entries: Vec<crate::restore_history::Backup>,
    exclusions: Vec<PathBuf>,
    report: Option<Report>,
    selected: Option<usize>,
    marked: BTreeSet<usize>,
    inventory: Option<Inventory>,
    inventory_selected: Option<usize>,
    services: Option<ServiceList>,
    map_tree: Option<Arc<space::Tree>>,
    map_folder: usize,
    map_selected: Option<usize>,
    map_page: usize,
    map_review: Option<space::Review>,
    cleanup_groups: Vec<FileGroup>,
    result_group: Option<FileGroup>,
    registry_entries: Vec<RegistryEntry>,
    registry_categories: BTreeSet<RegistryCategory>,
    registry_marked: BTreeSet<usize>,
    registry_backups: Vec<PathBuf>,
    #[cfg(windows)]
    privacy_plan: Option<privacy::Plan>,
    #[cfg(windows)]
    privacy_backups: Vec<PathBuf>,
    #[cfg(windows)]
    snapshots: Vec<snapshots::SavedSnapshot>,
    #[cfg(windows)]
    snapshot_diff: Option<Arc<snapshots::Difference>>,
    #[cfg(windows)]
    editor_entries: Vec<editor::Entry>,
    #[cfg(windows)]
    editor_backups: Vec<editor::Backup>,
    #[cfg(windows)]
    install_watch: Option<Arc<install::Watch>>,
    #[cfg(windows)]
    install_report: Option<install::Report>,
    #[cfg(windows)]
    install_backups: Vec<PathBuf>,
    #[cfg(windows)]
    install_cleaned: BTreeSet<usize>,
    pending: Option<Action>,
    pending_removal: Option<PendingRemoval>,
    retry_component: Option<Component>,
    pending_personal: Option<operations::PersonalFile>,
    maintenance_notes: Vec<String>,
    leftovers: Option<maintenance::LeftoverReport>,
    page: usize,
    job: Option<Job>,
    instance: Option<crate::instance::Instance>,
    last_schedule_poll: Option<Instant>,
    _timer: Timer,
}

fn selected_service_scenario(window: &AppWindow) -> Option<Scenario> {
    let index = usize::try_from(window.get_service_scenario())
        .ok()?
        .checked_sub(1)?;
    Scenario::ALL.get(index).copied()
}

pub fn connect(window: &AppWindow, instance: crate::instance::Instance) {
    let mut controller = Controller {
        instance: Some(instance),
        ..Controller::default()
    };
    let preferences = State::open().and_then(|state| {
        let light = state.light()?;
        let retry = state.retry_msi()?;
        let exclusions = state.exclusions()?;
        let appearance = state.appearance()?;
        Ok((state, light, retry, exclusions, appearance))
    });
    match preferences {
        Ok((state, light, retry, exclusions, appearance)) => {
            window.set_permanent_deletion(state.permanent_deletion().unwrap_or(false));
            controller.state = Some(state);
            controller.exclusions = exclusions;
            window.set_light(light);
            window.set_retry_msi(retry);
            show_appearance(window, appearance);
        }
        Err(error) => window.set_status(
            diskreview_core::localized_format!("Настройки недоступны: {error}", error = error)
                .into(),
        ),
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
    controller.refresh_overview(window);
    controller.refresh_exclusions(window);
    window.set_service_scenarios(model(
        std::iter::once(diskreview_core::i18n::text("Все службы"))
            .chain(Scenario::ALL.iter().map(|scenario| scenario.label()))
            .map(SharedString::from),
    ));
    window.set_component_names(model(
        Component::ALL.into_iter().map(|item| item.label().into()),
    ));
    window.set_component_effects(model(
        Component::ALL.into_iter().map(|item| item.effect().into()),
    ));
    window.set_inventory_selected(SystemRow {
        id: -1,
        ..Default::default()
    });
    controller.refresh_results(window);
    controller.reconcile_journal(window);
    controller.refresh_journal(window);
    controller.refresh_registry(window);

    let shared = Rc::new(RefCell::new(controller));
    let weak = window.as_weak();
    let app = shared.clone();
    let owner = window.as_weak();
    window.on_set_removal_mode(move |enabled| {
        let Some(window) = owner.upgrade() else {
            return;
        };
        let controller = app.borrow();
        if controller.job.is_some() || controller.pending_removal.is_some() {
            return;
        }
        if let Some(state) = &controller.state {
            match state.set_permanent_deletion(enabled) {
                Ok(()) => {
                    window.set_permanent_deletion(enabled);
                }
                Err(error) => window.set_status(error.to_string().into()),
            }
        }
    });
    let app = shared.clone();
    let owner = window.as_weak();
    window.on_confirm_disposition(move |confirmed| {
        let Some(window) = owner.upgrade() else {
            return;
        };
        let mut controller = app.borrow_mut();
        if !confirmed {
            controller.pending_personal = None;
        }
        let Some(mut pending) = controller.pending_removal.take() else {
            return;
        };
        if confirmed
            && controller.job.is_none()
            && pending.current_for(window.get_section(), Instant::now())
            && window.get_permanent_deletion()
            && window.get_native_profile()
        {
            if let Some(mode) = pending.confirmed_mode() {
                controller.run_removal(&window, mode, pending.work);
            } else {
                pending.reviewing_paths = true;
                window.set_disposition_paths(model(
                    pending.paths.iter().map(|path| path_text(Some(path))),
                ));
                controller.pending_removal = Some(pending);
                window.invoke_show_path_disposition();
            }
        }
    });
    let weak_controller = Rc::downgrade(&shared);
    shared
        .borrow()
        ._timer
        .start(TimerMode::Repeated, Duration::from_millis(60), move || {
            if let (Some(window), Some(controller)) = (weak.upgrade(), weak_controller.upgrade()) {
                controller.borrow_mut().poll(&window);
            }
        });

    refresh_custom_rules(window, shared.borrow().state.as_ref());
    let app = shared.clone();
    let owner = window.as_weak();
    window.on_open_ready_plan(move || {
        let Some(window) = owner.upgrade() else {
            return;
        };
        if window.get_section() != 0 || window.get_busy() {
            return;
        }
        if let Ok(id) = window.get_overview_plan_id().parse::<i64>() {
            if let Some(state) = &app.borrow().state
                && let Err(error) = state.request_plan(id)
            {
                window.set_status(error.to_string().into());
            }
        } else if !app.borrow().marked.is_empty() {
            window.invoke_section_requested(5);
        }
    });
    #[cfg(windows)]
    {
        let app = shared.clone();
        let owner = window.as_weak();
        window.on_restore_selected(move |index| {
            let Some(window) = owner.upgrade() else {
                return;
            };
            let mut ctrl = app.borrow_mut();
            if window.get_section() != 22 || !window.get_native_windows() || ctrl.job.is_some() {
                return;
            }
            let Some(backup) = usize::try_from(index)
                .ok()
                .and_then(|i| ctrl.restore_entries.get(i))
                .cloned()
            else {
                return;
            };
            ctrl.launch(
                &window,
                diskreview_core::i18n::text("Восстановление…"),
                move |_, _| {
                    let result = backup.restore().unwrap_or_else(|e| e);
                    let (rows, mut notes) = crate::restore_history::list();
                    notes.insert(0, result);
                    Event::RestoreList(rows, notes)
                },
            );
            window.set_cancelable(false);
        });
    }
    let app = shared.clone();
    let weak = window.as_weak();
    window.on_custom_rule_add(move |folder, masks| {
        let Some(window) = weak.upgrade() else {
            return false;
        };
        let controller = app.borrow();
        let result = controller
            .state
            .as_ref()
            .ok_or_else(|| diskreview_core::i18n::text("Профиль недоступен.").to_owned())
            .and_then(|state| {
                CustomRule::new(PathBuf::from(folder.as_str().trim()), masks.as_str())
                    .map_err(|error| error.to_string())
                    .and_then(|rule| {
                        state
                            .add_custom_rule(rule)
                            .map_err(|error| error.to_string())
                    })
            });
        match result {
            Ok(()) => {
                refresh_custom_rules(&window, controller.state.as_ref());
                window.set_custom_rule_status(
                    diskreview_core::i18n::text("Правило сохранено. Запустите глубокую проверку.")
                        .into(),
                );
                true
            }
            Err(error) => {
                window.set_custom_rule_status(error.into());
                false
            }
        }
    });
    let app = shared.clone();
    let weak = window.as_weak();
    window.on_custom_rule_remove(move |folder| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let controller = app.borrow();
        let Some(state) = &controller.state else {
            return;
        };
        match state.remove_custom_rule(Path::new(folder.as_str())) {
            Ok(()) => {
                refresh_custom_rules(&window, Some(state));
                window.set_custom_rule_status(
                    diskreview_core::i18n::text(
                        "Правило удалено. Найденные ранее файлы по нему не будут перемещены.",
                    )
                    .into(),
                );
            }
            Err(error) => window.set_custom_rule_status(error.to_string().into()),
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_scan_requested(move |deep| {
        if let Some(window) = weak.upgrade() {
            let mode = if deep { Depth::Deep } else { Depth::Quick };
            app.borrow_mut().start(&window, mode);
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_inventory_requested(move || {
        if let Some(window) = weak.upgrade() {
            app.borrow_mut().start_inventory(&window);
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_stop_requested(move || {
        if let (Some(window), Some(job)) = (weak.upgrade(), app.borrow().job.as_ref()) {
            job.stop.store(true, Ordering::Relaxed);
            window.set_status(diskreview_core::i18n::text("Останавливаем операцию…").into());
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
                window.set_status(
                    diskreview_core::localized_format!("Тема не сохранена: {error}", error = error)
                        .into(),
                );
            }
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_appearance_requested(move |accent, background, dim| {
        weak.upgrade().is_some_and(|window| {
            app.borrow().save_appearance(
                &window,
                Appearance {
                    accent: Some(rgb(accent)),
                    background: Some(rgb(background)),
                    dim,
                },
            )
        })
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_reset_appearance(move || {
        weak.upgrade()
            .is_some_and(|window| app.borrow().save_appearance(&window, Appearance::default()))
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
            let mut controller = app.borrow_mut();
            controller.clear_confirmation(&window);
            if controller.job.is_some() {
                return;
            }
            let previous = window.get_section();
            if section == 3 && previous != 3 {
                window.set_settings_tab(0);
            }

            if section != previous {
                controller.inventory_selected = None;
                #[cfg(windows)]
                if section == 11 || previous == 11 {
                    controller.reset_privacy(&window);
                    if section == 11 {
                        controller.refresh_privacy_backups(&window);
                    }
                }
            }
            if !matches!(section, 1 | 5) {
                controller.result_group = None;
            }
            window.set_section(section);
            if !matches!((previous, section), (1, 5) | (5, 1)) {
                controller.page = 0;
            }
            if section == 5 {
                window.set_cleanup_message("".into());
            }
            controller.refresh_results(&window);
            match section {
                0 => controller.refresh_overview(&window),
                16 => controller.start_services(&window),
                #[cfg(windows)]
                17 => window.invoke_startup_refresh(),
                4 => controller.refresh_journal(&window),
                #[cfg(windows)]
                22 if window.get_native_windows() => {
                    controller.launch(
                        &window,
                        diskreview_core::i18n::text("Загружаем копии…"),
                        |_, _| {
                            let (rows, notes) = crate::restore_history::list();
                            Event::RestoreList(rows, notes)
                        },
                    );
                    window.set_cancelable(false);
                }
                6 | 7 => controller.refresh_inventory(&window),
                9 => controller.refresh_registry(&window),
                #[cfg(windows)]
                14 if controller.job.is_none()
                    && controller.install_report.is_none()
                    && controller.install_watch.is_none() =>
                {
                    controller.launch(
                        &window,
                        diskreview_core::i18n::text("Загружаем последний отчёт…"),
                        |_, _| Event::InstallLoaded(install::latest(), install::backups()),
                    );
                    window.set_cancelable(false);
                }
                #[cfg(windows)]
                13 if controller.job.is_none() => {
                    controller.clear_editor(&window);
                    controller.launch(
                        &window,
                        diskreview_core::i18n::text("Загружаем копии реестра…"),
                        |_, _| {
                            Event::EditorBackups(
                                editor::backups(),
                                diskreview_core::i18n::text("Введите путь раздела и запрос.")
                                    .into(),
                            )
                        },
                    );
                    window.set_cancelable(false);
                }
                #[cfg(windows)]
                12 if controller.job.is_none() => {
                    controller.clear_snapshot_diff(&window);
                    controller.launch(
                        &window,
                        diskreview_core::i18n::text("Загружаем снимки…"),
                        |_, _| Event::SnapshotsListed(snapshots::list(), None),
                    );
                    window.set_cancelable(false);
                }
                _ => {}
            }
        }
    });

    if let Some(base) = directories::BaseDirs::new() {
        window.set_map_path(path_text(Some(base.home_dir())));
    }
    bind_map(window, &shared);

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_cleanup_category_mark(move |id, chosen| {
        if let (Some(window), Ok(id)) = (weak.upgrade(), usize::try_from(id)) {
            let mut ctrl = app.borrow_mut();
            ctrl.cancel_pending_removal(&window);
            if ctrl.job.is_none()
                && let Some(&group) = ctrl.cleanup_groups.get(id)
            {
                ctrl.mark_candidates(Some(group), chosen);
                ctrl.refresh_results(&window);
            }
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_cleanup_category_files(move |id| {
        if let (Some(window), Ok(id)) = (weak.upgrade(), usize::try_from(id)) {
            let mut ctrl = app.borrow_mut();
            if let Some(&group) = ctrl.cleanup_groups.get(id) {
                ctrl.result_group = Some(group);
                ctrl.page = 0;
                window.set_query("".into());
                window.set_filter(1);
                window.set_cleanup_files(true);
                ctrl.refresh_results(&window);
            }
        }
    });

    #[cfg(windows)]
    {
        let app = shared.clone();
        let weak = window.as_weak();
        window.on_servicing_scan(move || {
            let Some(window) = weak.upgrade() else { return };
            let mut c = app.borrow_mut();
            if c.job.is_some() || window.get_section() != 15 {
                return;
            }
            c.servicing.clear();
            window.set_servicing_rows(Default::default());
            c.launch(
                &window,
                diskreview_core::i18n::text("Оцениваем размеры…"),
                |stop, send| {
                    Event::ServicingScan(
                        maintenance::update_leftovers::scan(&stop, |name| {
                            let _ = send.try_send(Event::Progress(name.into()));
                        })
                        .map_err(|e| e.to_string()),
                    )
                },
            );
        });
        let app = shared.clone();
        let weak = window.as_weak();
        window.on_servicing_apply(move |i| {
            let Some(window) = weak.upgrade() else { return };
            let mut c = app.borrow_mut();
            if c.job.is_some() || window.get_section() != 15 {
                return;
            }
            let Some(e) = usize::try_from(i).ok().and_then(|i| c.servicing.get(i)) else {
                return;
            };
            if !e.present && !e.partial {
                return;
            }
            let source = e.source;
            c.launch(
                &window,
                diskreview_core::i18n::text("Запускаем средство обслуживания Windows…"),
                move |_, _| Event::ServicingDone(maintenance::update_leftovers::apply(source)),
            );
            window.set_cancelable(false);
        });
    }

    #[cfg(windows)]
    bind_privacy(window, &shared);
    #[cfg(windows)]
    bind_snapshots(window, &shared);
    #[cfg(windows)]
    bind_editor(window, &shared);
    #[cfg(windows)]
    bind_install(window, &shared);

    shared.borrow_mut().registry_categories = RegistryCategory::ALL
        .into_iter()
        .filter(|c| !c.advanced())
        .collect();
    let app = shared.clone();
    let weak = window.as_weak();
    window.on_registry_filter(move |id, enabled| {
        let (Some(window), Some(category)) = (
            weak.upgrade(),
            usize::try_from(id)
                .ok()
                .and_then(|i| RegistryCategory::ALL.get(i))
                .copied(),
        ) else {
            return;
        };
        let mut ctrl = app.borrow_mut();
        if ctrl.job.is_some() {
            return;
        }
        if enabled {
            ctrl.registry_categories.insert(category);
        } else {
            ctrl.registry_categories.remove(&category);
            let controller = &mut *ctrl;
            controller
                .registry_marked
                .retain(|i| controller.registry_entries[*i].category() != category);
        }
        ctrl.render_registry(&window);
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_registry_scan(move || {
        if let Some(window) = weak.upgrade() {
            let mut ctrl = app.borrow_mut();
            if ctrl.job.is_none() && window.get_native_windows() && window.get_section() == 9 {
                ctrl.launch(
                    &window,
                    diskreview_core::i18n::text("Проверяем записи запуска и удаления…"),
                    |stop, _| Event::RegistryScanned(registry_cleanup::scan_with_stop(stop)),
                );
            }
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_registry_mark(move |id, chosen| {
        if let (Some(window), Ok(id)) = (weak.upgrade(), usize::try_from(id)) {
            let mut ctrl = app.borrow_mut();
            if ctrl.job.is_none()
                && ctrl
                    .registry_entries
                    .get(id)
                    .is_some_and(|e| ctrl.registry_categories.contains(&e.category()))
            {
                if chosen {
                    ctrl.registry_marked.insert(id);
                } else {
                    ctrl.registry_marked.remove(&id);
                }
                ctrl.render_registry(&window);
            }
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_registry_apply(move |restore| {
        if let Some(window) = weak.upgrade() {
            app.borrow_mut().apply_registry(&window, restore);
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_clear_map_group(move || {
        if let Some(window) = weak.upgrade() {
            let mut ctrl = app.borrow_mut();
            ctrl.result_group = None;
            ctrl.page = 0;
            window.set_query("".into());
            window.set_filter(0);
            ctrl.refresh_results(&window);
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

    let weak = window.as_weak();
    window.on_result_step(move |fallback, delta| {
        use slint::Model;
        let Some(w) = weak.upgrade() else { return };
        let rows = w.get_results();
        let current = w.get_detail_id();
        let i = rows
            .iter()
            .position(|r| r.id == current)
            .or_else(|| rows.iter().position(|r| r.id == fallback));
        if let Some(i) = i.and_then(|i| i.checked_add_signed(delta as isize))
            && let Some(row) = rows.row_data(i)
        {
            w.set_keyboard_row(row.id);
            w.invoke_row_selected(row.id);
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

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_mark_requested(move |id, chosen| {
        if let (Some(window), Ok(id)) = (weak.upgrade(), usize::try_from(id)) {
            let mut ctrl = app.borrow_mut();
            ctrl.cancel_pending_removal(&window);
            if ctrl.job.is_none() && ctrl.candidate(id).is_some() {
                if chosen {
                    ctrl.marked.insert(id);
                } else {
                    ctrl.marked.remove(&id);
                }
                ctrl.refresh_results(&window);
            }
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_mark_all(move |chosen| {
        if let Some(window) = weak.upgrade() {
            let mut ctrl = app.borrow_mut();
            ctrl.cancel_pending_removal(&window);
            if ctrl.job.is_none() {
                let group = ctrl.result_group.filter(|_| window.get_cleanup_files());
                ctrl.mark_candidates(group, chosen);
                ctrl.refresh_results(&window);
            }
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_unprotect_selected(move || {
        if let Some(window) = weak.upgrade() {
            let mut ctrl = app.borrow_mut();
            let path = ctrl
                .selected_row()
                .and_then(|row| ctrl.exact_exclusion(&row.path))
                .cloned();
            if let Some(path) = path {
                ctrl.change_exclusion(&window, &path, false);
            }
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_file_location_requested(move || {
        if let Some(window) = weak.upgrade() {
            let ctrl = app.borrow();
            if let Some(row) = ctrl.selected_row()
                && let Err(error) = inventory::open_location(&row.path)
            {
                window.set_status(
                    diskreview_core::localized_format!(
                        "Расположение недоступно: {error}",
                        error = error
                    )
                    .into(),
                );
            }
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_prepare_personal_deletion(move || {
        weak.upgrade()
            .is_some_and(|window| app.borrow_mut().prepare_personal_deletion(&window))
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_finish_personal_deletion(move |confirm| {
        if let Some(window) = weak.upgrade() {
            let mut ctrl = app.borrow_mut();
            if let Some(file) = ctrl.pending_personal.take()
                && confirm
                && ctrl.job.is_none()
                && matches!(window.get_section(), 1 | 2)
                && window.get_native_profile()
            {
                ctrl.request_removal(
                    &window,
                    (1, file.size()),
                    vec![file.path().to_owned()],
                    move |mode, stop, _| {
                        Event::Cleaned(operations::remove_personal_file(&file, stop, mode))
                    },
                );
            }
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_cleanup_requested(move || {
        if let Some(window) = weak.upgrade() {
            app.borrow_mut().start_cleanup(&window);
        }
    });

    let weak = window.as_weak();
    window.on_trash_requested(move || {
        if let Some(window) = weak.upgrade()
            && let Err(error) = operations::open_trash()
        {
            window.set_status(
                diskreview_core::localized_format!("Корзина недоступна: {error}", error = error)
                    .into(),
            );
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_journal_recheck(move |id| {
        if let Some(window) = weak.upgrade() {
            app.borrow_mut()
                .resolve_journal(&window, &id, JournalDecision::Recheck);
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_journal_acknowledge(move |id| {
        if let Some(window) = weak.upgrade() {
            app.borrow_mut()
                .resolve_journal(&window, &id, JournalDecision::Acknowledge);
        }
    });

    bind_system(window, &shared);

    let weak = window.as_weak();
    window.on_remove_exclusion(move |path| {
        if let Some(window) = weak.upgrade() {
            shared
                .borrow_mut()
                .change_exclusion(&window, Path::new(path.as_str()), false);
        }
    });
}

#[cfg(windows)]
fn bind_privacy(window: &AppWindow, shared: &Rc<RefCell<Controller>>) {
    use privacy::Category::{Cookies, Explorer, History, JumpLists, Recent, Thumbnails};

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_privacy_reset(move || {
        if let Some(window) = weak.upgrade() {
            app.borrow_mut().reset_privacy(&window);
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_privacy_scan(move |recent, jumps, explorer, thumbs, history, cookies| {
        let Some(window) = weak.upgrade() else { return };
        let mut controller = app.borrow_mut();
        if controller.job.is_some() || window.get_section() != 11 || !window.get_native_windows() {
            return;
        }
        let selected: Vec<_> = [
            (recent, Recent),
            (jumps, JumpLists),
            (explorer, Explorer),
            (thumbs, Thumbnails),
            (history, History),
            (cookies, Cookies),
        ]
        .into_iter()
        .filter_map(|(checked, kind)| checked.then_some(kind))
        .collect();
        if selected.is_empty() {
            return;
        }
        controller.reset_privacy(&window);
        controller.launch(
            &window,
            diskreview_core::i18n::text("Проверяем выбранные следы…"),
            move |stop, _| Event::PrivacyScanned(privacy::scan(&selected, stop)),
        );
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_privacy_apply(move || {
        let Some(window) = weak.upgrade() else { return };
        let mut controller = app.borrow_mut();
        if controller.job.is_some() || window.get_section() != 11 || !window.get_native_windows() {
            return;
        }
        let Some(plan) = controller.privacy_plan.take() else {
            return;
        };
        controller.reset_privacy(&window);
        controller.request_removal(
            &window,
            plan.file_totals(),
            plan.paths_requiring_confirmation(),
            move |mode, stop, _| {
                Event::PrivacyApplied(privacy::clean(plan, stop, mode).map(|report| {
                    (
                        diskreview_core::localized_format!(
                            "Обработано файлов: {}. Очищено параметров реестра: {}. Пропущено: {}.",
                            report.moved,
                            report.registry_values,
                            report.skipped
                        ),
                        report.notes,
                    )
                }))
            },
        );
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_privacy_restore(move |id| {
        let (Some(window), Ok(id)) = (weak.upgrade(), usize::try_from(id)) else {
            return;
        };
        let mut controller = app.borrow_mut();
        if controller.job.is_some() || window.get_section() != 11 || !window.get_native_windows() {
            return;
        }
        let Some(path) = controller.privacy_backups.get(id).cloned() else {
            return;
        };
        controller.reset_privacy(&window);
        controller.launch(
            &window,
            diskreview_core::i18n::text("Восстанавливаем параметры из копии…"),
            move |_, _| {
                Event::PrivacyApplied(privacy::restore(&path).map(|count| {
                    (
                        diskreview_core::localized_format!(
                            "Восстановлено параметров реестра: {count}.",
                            count = count
                        ),
                        Vec::new(),
                    )
                }))
            },
        );
        window.set_cancelable(false);
    });
}

#[cfg(windows)]
fn bind_snapshots(window: &AppWindow, shared: &Rc<RefCell<Controller>>) {
    let app = shared.clone();
    let weak = window.as_weak();
    window.on_snapshot_clear_diff(move || {
        if let Some(window) = weak.upgrade() {
            app.borrow_mut().clear_snapshot_diff(&window);
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_snapshot_capture(move |branches| {
        let Some(window) = weak.upgrade() else { return };
        let mut controller = app.borrow_mut();
        if controller.job.is_some() || window.get_section() != 12 || !window.get_native_windows() {
            return;
        }
        controller.clear_snapshot_diff(&window);
        let branches = branches.to_string();
        controller.launch(
            &window,
            diskreview_core::i18n::text("Читаем выбранные разделы…"),
            move |stop, _| {
                let result = snapshots::capture(&branches, stop);
                let message = match result {
                    Ok(_) => diskreview_core::i18n::text("Снимок сохранён.").into(),
                    Err(error) => error,
                };
                Event::SnapshotsListed(snapshots::list(), Some(message))
            },
        );
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_snapshot_compare(move |older, newer| {
        let Some(window) = weak.upgrade() else { return };
        let mut controller = app.borrow_mut();
        if controller.job.is_some() || window.get_section() != 12 || older == newer {
            return;
        }
        let (Some(older), Some(newer)) = (
            controller.snapshots.get(older as usize).cloned(),
            controller.snapshots.get(newer as usize).cloned(),
        ) else {
            return;
        };
        controller.clear_snapshot_diff(&window);
        controller.launch(
            &window,
            diskreview_core::i18n::text("Сравниваем снимки…"),
            move |_, _| Event::SnapshotsCompared(snapshots::compare(&older, &newer)),
        );
        window.set_cancelable(false);
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_snapshot_export(move |index, destination| {
        let Some(window) = weak.upgrade() else { return };
        let mut controller = app.borrow_mut();
        if controller.job.is_some() || window.get_section() != 12 {
            return;
        }
        let path = PathBuf::from(destination.trim());
        let saved = controller.snapshots.get(index as usize).cloned();
        let diff = controller.snapshot_diff.clone();
        if saved.is_none() && (index != -1 || diff.is_none()) {
            return;
        }
        controller.launch(
            &window,
            diskreview_core::i18n::text("Сохраняем экспорт…"),
            move |_, _| {
                let result = match (saved, diff) {
                    (Some(saved), _) => snapshots::export_snapshot(&saved, &path),
                    (None, Some(diff)) => snapshots::export_difference(&diff, &path),
                    _ => Err(diskreview_core::i18n::text("Выберите данные для экспорта.").into()),
                };
                Event::SnapshotExported(result)
            },
        );
        window.set_cancelable(false);
    });
}

#[cfg(windows)]
fn bind_editor(window: &AppWindow, shared: &Rc<RefCell<Controller>>) {
    let app = shared.clone();
    let weak = window.as_weak();
    window.on_editor_search(move |branch, query| {
        let Some(window) = weak.upgrade() else { return };
        let mut controller = app.borrow_mut();
        if controller.job.is_some() || window.get_section() != 13 || !window.get_native_windows() {
            return;
        }
        controller.clear_editor(&window);
        let branch = branch.to_string();
        let query = query.to_string();
        controller.launch(
            &window,
            diskreview_core::i18n::text("Ищем параметры в выбранном разделе…"),
            move |stop, _| Event::EditorSearched(editor::search(&branch, &query, stop)),
        );
    });
    let app = shared.clone();
    let weak = window.as_weak();
    window.on_editor_write(move |id, input| {
        let Some(window) = weak.upgrade() else { return };
        let mut controller = app.borrow_mut();
        if controller.job.is_some() || window.get_section() != 13 {
            return;
        }
        let Some(entry) = controller.editor_entries.get(id as usize).cloned() else {
            return;
        };
        controller.clear_editor(&window);
        let input = input.to_string();
        controller.launch(
            &window,
            diskreview_core::i18n::text("Сохраняем копию и изменение…"),
            move |_, _| {
                let message = editor::write(&entry, &input)
                    .map(|()| diskreview_core::i18n::text("Значение изменено.").to_owned())
                    .unwrap_or_else(|error| error);
                Event::EditorBackups(editor::backups(), message)
            },
        );
        window.set_cancelable(false);
    });
    let app = shared.clone();
    let weak = window.as_weak();
    window.on_editor_undo(move |id| {
        let Some(window) = weak.upgrade() else { return };
        let mut controller = app.borrow_mut();
        if controller.job.is_some() || window.get_section() != 13 {
            return;
        }
        let Some(backup) = controller.editor_backups.get(id as usize).cloned() else {
            return;
        };
        controller.clear_editor(&window);
        controller.launch(
            &window,
            diskreview_core::i18n::text("Восстанавливаем прежнее значение…"),
            move |_, _| {
                let message = editor::undo(&backup)
                    .map(|()| {
                        diskreview_core::i18n::text("Прежнее значение восстановлено.").to_owned()
                    })
                    .unwrap_or_else(|error| error);
                Event::EditorBackups(editor::backups(), message)
            },
        );
        window.set_cancelable(false);
    });
}

#[cfg(windows)]
fn bind_install(window: &AppWindow, shared: &Rc<RefCell<Controller>>) {
    let app = shared.clone();
    let weak = window.as_weak();
    window.on_install_start(move |folder, branch, dedicated| {
        let Some(window) = weak.upgrade() else { return };
        let mut controller = app.borrow_mut();
        if controller.job.is_some()
            || controller.install_watch.is_some()
            || window.get_section() != 14
            || !window.get_native_windows()
        {
            return;
        }
        window.set_install_selected(-1);
        let folder = folder.to_string();
        let branch = branch.to_string();
        controller.launch(
            &window,
            diskreview_core::i18n::text("Создаём исходный снимок установки…"),
            move |stop, _| Event::InstallStarted(install::start(&folder, &branch, dedicated, stop)),
        );
    });
    let app = shared.clone();
    let weak = window.as_weak();
    window.on_install_finish(move || {
        let Some(window) = weak.upgrade() else { return };
        let mut controller = app.borrow_mut();
        if controller.job.is_some() || window.get_section() != 14 {
            return;
        }
        let Some(watch) = controller.install_watch.clone() else {
            return;
        };
        controller.launch(
            &window,
            diskreview_core::i18n::text("Сравниваем файлы и параметры…"),
            move |stop, _| Event::InstallFinished(install::finish(&watch, stop)),
        );
    });
    let app = shared.clone();
    let weak = window.as_weak();
    window.on_install_discard(move || {
        let Some(window) = weak.upgrade() else { return };
        let mut controller = app.borrow_mut();
        if controller.job.is_none() && window.get_section() == 14 {
            controller.install_watch = None;
            window.set_install_watching(false);
            window.set_install_status(diskreview_core::i18n::text("Наблюдение отменено.").into());
            controller.render_install(&window);
        }
    });
    let app = shared.clone();
    let weak = window.as_weak();
    window.on_install_clean(move |id| {
        let Some(window) = weak.upgrade() else { return };
        let mut controller = app.borrow_mut();
        if controller.job.is_some()
            || controller.install_watch.is_some()
            || window.get_section() != 14
        {
            return;
        }
        let index = id as usize;
        if controller.install_cleaned.contains(&index) {
            return;
        }
        let Some(review) = controller
            .install_report
            .as_ref()
            .and_then(|report| install::prepare(report, index))
        else {
            return;
        };
        controller.request_removal(
            &window,
            review.file_totals(),
            review.paths_requiring_confirmation(),
            move |mode, stop, _| {
                Event::InstallApplied(
                    install::clean(review, stop, mode),
                    install::backups(),
                    Some(index),
                )
            },
        );
    });
    let app = shared.clone();
    let weak = window.as_weak();
    window.on_install_restore(move |id| {
        let Some(window) = weak.upgrade() else { return };
        let mut controller = app.borrow_mut();
        if controller.job.is_some()
            || controller.install_watch.is_some()
            || window.get_section() != 14
        {
            return;
        }
        let Some(backup) = controller.install_backups.get(id as usize).cloned() else {
            return;
        };
        controller.launch(
            &window,
            diskreview_core::i18n::text("Восстанавливаем параметр реестра…"),
            move |_, _| Event::InstallApplied(install::restore(&backup), install::backups(), None),
        );
        window.set_cancelable(false);
    });
}

fn bind_map(window: &AppWindow, shared: &Rc<RefCell<Controller>>) {
    let app = shared.clone();
    let weak = window.as_weak();
    window.on_map_scan(move |path| {
        let Some(window) = weak.upgrade() else { return };
        let mut controller = app.borrow_mut();
        if !controller.map_available(&window) {
            return;
        }
        let path = PathBuf::from(path.trim());
        controller.launch(
            &window,
            diskreview_core::i18n::text("Измеряем размеры папок…"),
            move |stop, send| {
                Event::MapScanned(space::read(&path, stop, |count| {
                    let _ = send.try_send(Event::Progress(diskreview_core::localized_format!(
                        "Проверено записей: {count}.",
                        count = count
                    )));
                }))
            },
        );
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_map_pick(move |id| {
        let (Some(window), Ok(id)) = (weak.upgrade(), usize::try_from(id)) else {
            return;
        };
        let mut controller = app.borrow_mut();
        controller.cancel_pending_removal(&window);
        if !controller.map_available(&window) {
            return;
        }
        let valid = match &controller.map_review {
            Some(review) => id < review.files.len(),
            None => controller
                .map_tree
                .as_ref()
                .and_then(|tree| tree.node(id))
                .is_some_and(|entry| entry.parent == Some(controller.map_folder)),
        };
        if valid {
            controller.map_selected = Some(id);
            controller.render_map(&window);
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_map_navigate(move |action| {
        let Some(window) = weak.upgrade() else { return };
        let mut controller = app.borrow_mut();
        controller.cancel_pending_removal(&window);
        if !controller.map_available(&window) || controller.map_review.is_some() {
            return;
        }
        let Some(tree) = controller.map_tree.as_ref() else {
            return;
        };
        let Some(folder) = tree.node(controller.map_folder) else {
            return;
        };
        match action {
            0 => {
                let Some(parent) = folder.parent else { return };
                controller.map_folder = parent;
            }
            1 => {
                let Some(id) = controller
                    .map_selected
                    .filter(|&id| tree.node(id).is_some_and(|node| node.is_dir))
                else {
                    return;
                };
                controller.map_folder = id;
            }
            2 => controller.map_page = controller.map_page.saturating_sub(1),
            3 if (controller.map_page + 1) * PAGE < folder.children.len() => {
                controller.map_page += 1
            }
            _ => return,
        }
        controller.map_selected = None;
        if action <= 1 {
            controller.map_page = 0;
        }
        controller.render_map(&window);
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_map_open(move || {
        let Some(window) = weak.upgrade() else { return };
        let controller = app.borrow();
        if !controller.map_available(&window) || controller.map_review.is_some() {
            return;
        }
        if let Some(tree) = &controller.map_tree
            && let Some(node) = tree.node(controller.map_selected.unwrap_or(controller.map_folder))
            && let Err(error) = inventory::open_location(&node.path)
        {
            window.set_map_note(
                diskreview_core::localized_format!(
                    "Расположение недоступно. {error}",
                    error = error
                )
                .into(),
            );
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_map_prepare_review(move || {
        let Some(window) = weak.upgrade() else { return };
        let mut controller = app.borrow_mut();
        if !controller.map_available(&window) || controller.map_review.is_some() {
            return;
        }
        let Some(tree) = controller.map_tree.clone() else {
            return;
        };
        let id = controller.map_selected.unwrap_or(controller.map_folder);
        controller.launch(
            &window,
            diskreview_core::i18n::text("Подготавливаем выбранные файлы к проверке…"),
            move |stop, _| Event::MapReviewed(space::review(&tree, id, stop)),
        );
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_map_back(move || {
        let Some(window) = weak.upgrade() else { return };
        let mut controller = app.borrow_mut();
        controller.cancel_pending_removal(&window);
        if !controller.map_available(&window) {
            return;
        }
        controller.map_review = None;
        controller.map_selected = None;
        window.set_map_note(
            diskreview_core::i18n::text("Размеры на карте соответствуют последнему сканированию.")
                .into(),
        );
        controller.render_map(&window);
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_map_clean(move || {
        let Some(window) = weak.upgrade() else { return };
        let mut controller = app.borrow_mut();
        if !controller.map_available(&window) || controller.state.is_none() {
            return;
        }
        let Some(id) = controller.map_selected else {
            return;
        };
        let Some(review) = controller.map_review.as_mut() else {
            return;
        };
        if id >= review.files.len() {
            return;
        }
        let file = review.files.remove(id);
        controller.map_selected = None;
        controller.render_map(&window);
        controller.request_removal(
            &window,
            (1, file.bytes()),
            vec![file.path.clone()],
            move |mode, stop, _| Event::MapCleaned(file.clean(stop, mode)),
        );
    });
}

fn bind_system(window: &AppWindow, shared: &Rc<RefCell<Controller>>) {
    let app = shared.clone();
    let weak = window.as_weak();
    window.on_inventory_filtered(move || {
        if let Some(window) = weak.upgrade() {
            app.borrow_mut().refresh_inventory(&window);
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_inventory_selected_row(move |id| {
        if let Some(window) = weak.upgrade() {
            let mut ctrl = app.borrow_mut();
            ctrl.inventory_selected = usize::try_from(id).ok();
            ctrl.refresh_inventory(&window);
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_inventory_location(move || {
        if let Some(window) = weak.upgrade() {
            let ctrl = app.borrow();
            if let Some(path) = ctrl.inventory_path(window.get_section())
                && let Err(error) = inventory::open_location(path)
            {
                window.set_status(
                    diskreview_core::localized_format!(
                        "Расположение недоступно: {error}",
                        error = error
                    )
                    .into(),
                );
            }
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_leftover_location(move |id| {
        let (Some(window), Ok(id)) = (weak.upgrade(), usize::try_from(id)) else {
            return;
        };
        let controller = app.borrow();
        if let Some(maintenance::Leftover::Folder(path)) = controller
            .leftovers
            .as_ref()
            .and_then(|report| report.entries.get(id))
            && let Err(error) = maintenance::open_leftover_folder(path)
        {
            window.set_status(
                diskreview_core::localized_format!("Папка недоступна: {error}", error = error)
                    .into(),
            );
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_inventory_uninstall(move || {
        if let Some(window) = weak.upgrade() {
            let mut ctrl = app.borrow_mut();
            if !window.get_native_windows() || ctrl.job.is_some() { return; }
            let selected = ctrl.inventory_selected
                .and_then(|id| ctrl.inventory.as_ref()?.apps.get(id))
                .and_then(|item| Some((item.name.clone(), item.msi_product()?.clone())));
            if let Some((name, product)) = selected {
                let retry = window.get_retry_msi();
                let detail = if retry {
                    diskreview_core::i18n::text("При подтверждённой блокировке приложение получит запрос закрытия. Сохраните документы. После закрытия возможен один повтор.")
                } else { diskreview_core::i18n::text("Удаление выполнит Windows Installer. Дополнительный повтор выключен.") };
                ctrl.confirm(&window, Action::Uninstall { product, retry },
                    diskreview_core::localized_format!("Удалить {name} через MSI?", name = name), detail, diskreview_core::i18n::text("Запустить удаление"));
            }
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_retry_changed(move |retry| {
        if let Some(window) = weak.upgrade() {
            let ctrl = app.borrow();
            let saved = ctrl
                .state
                .as_ref()
                .is_some_and(|state| state.set_retry_msi(retry).is_ok());
            if !saved {
                window.set_retry_msi(!retry);
            }
            window.set_status(
                if saved {
                    diskreview_core::i18n::text("Параметр MSI сохранён.")
                } else {
                    diskreview_core::i18n::text("Параметр MSI не сохранён.")
                }
                .into(),
            );
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_settings_requested(move |tab| {
        if let Some(window) = weak.upgrade() {
            let mut ctrl = app.borrow_mut();
            ctrl.clear_confirmation(&window);
            window.set_settings_tab(tab);
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_services_requested(move || {
        if let Some(window) = weak.upgrade() {
            app.borrow_mut().start_services(&window);
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_services_filtered(move || {
        if let Some(window) = weak.upgrade() {
            app.borrow().render_services(&window);
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_service_requested(move |id, restore| {
        if let Some(window) = weak.upgrade()
            && let Some(&service) = usize::try_from(id)
                .ok()
                .and_then(|index| Service::ALL.get(index))
        {
            let mut ctrl = app.borrow_mut();
            let Some(list) = ctrl.services.as_ref() else {
                return;
            };
            let Some(row) = list.rows.iter().find(|row| row.changeable == Some(service)) else {
                return;
            };
            if restore {
                if row.saved.is_some() && ctrl.pending.is_none() {
                    ctrl.start_maintenance(&window, Action::Service { service, restore });
                }
                return;
            }
            let recommendation = service.recommendation();
            if !row.can_apply || selected_service_scenario(&window) != Some(recommendation.scenario)
            {
                return;
            }
            let title = format!(
                "{} ({}) · {}",
                row.name,
                row.key,
                recommendation.target.label()
            );
            let mut detail = recommendation.detail();
            detail.push_str(diskreview_core::i18n::text(
                "\nРежим действует при следующем запуске службы.",
            ));
            if let Some(warning) = list.management_warning {
                detail.push('\n');
                detail.push_str(warning);
            }
            let label = match recommendation.target {
                Mode::Manual => diskreview_core::i18n::text("Подтвердить ручной запуск"),
                _ => diskreview_core::i18n::text("Подтвердить отключение"),
            };
            ctrl.confirm(
                &window,
                Action::Service { service, restore },
                title,
                &detail,
                label,
            );
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_component_requested(move |id| {
        if let Some(window) = weak.upgrade()
            && let Some(&component) = usize::try_from(id)
                .ok()
                .and_then(|index| Component::ALL.get(index))
        {
            app.borrow_mut().confirm(
                &window,
                Action::Component {
                    component,
                    elevated: false,
                },
                diskreview_core::localized_format!("Удалить {}?", component.label()),
                component.effect(),
                diskreview_core::i18n::text("Подтвердить удаление"),
            );
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_operation_retry(move || {
        if let Some(window) = weak.upgrade() {
            let mut ctrl = app.borrow_mut();
            if ctrl.job.is_none()
                && let Some(component) = ctrl.retry_component.take()
            {
                ctrl.start_maintenance(
                    &window,
                    Action::Component {
                        component,
                        elevated: true,
                    },
                );
            }
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_system_requested(move |id| {
        if let Some(window) = weak.upgrade() {
            let actions = [
                Action::InstalledApps,
                Action::SystemProtection,
                Action::Storage,
                Action::DiskCleanup,
            ];
            if let Some(action) = usize::try_from(id)
                .ok()
                .and_then(|index| actions.into_iter().nth(index))
            {
                app.borrow_mut().start_maintenance(&window, action);
            }
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_confirm_maintenance(move || {
        if let Some(window) = weak.upgrade() {
            let mut ctrl = app.borrow_mut();
            if ctrl.job.is_none()
                && let Some(action) = ctrl.pending.take()
            {
                ctrl.clear_confirmation(&window);
                ctrl.start_maintenance(&window, action);
            }
        }
    });

    let app = shared.clone();
    let weak = window.as_weak();
    window.on_cancel_maintenance(move || {
        if let Some(window) = weak.upgrade() {
            app.borrow_mut().clear_confirmation(&window);
        }
    });
}

impl Controller {
    fn save_appearance(&self, window: &AppWindow, appearance: Appearance) -> bool {
        let Some(state) = &self.state else {
            window
                .set_status(diskreview_core::i18n::text("Хранилище оформления недоступно.").into());
            return false;
        };
        if let Err(error) = state.set_appearance(appearance) {
            window.set_status(
                diskreview_core::localized_format!(
                    "Оформление не сохранено. {error}",
                    error = error
                )
                .into(),
            );
            return false;
        }
        show_appearance(window, appearance);
        window.set_status(diskreview_core::i18n::text("Оформление сохранено.").into());
        true
    }

    fn start(&mut self, window: &AppWindow, depth: Depth) {
        if self.job.is_some() || !window.get_native_profile() {
            return;
        }
        self.clear_confirmation(window);
        let exclusions = match &self.state {
            Some(state) => match state.exclusions() {
                Ok(exclusions) => exclusions,
                Err(error) => {
                    window.set_status(
                        diskreview_core::localized_format!(
                            "Не удалось прочитать исключения: {error}",
                            error = error
                        )
                        .into(),
                    );
                    return;
                }
            },
            None => Vec::new(),
        };
        let custom = match (&self.state, depth) {
            (Some(state), Depth::Deep) => match state.custom_rules() {
                Ok(rules) => rules,
                Err(error) => {
                    window.set_status(
                        diskreview_core::localized_format!(
                            "Не удалось прочитать свои правила: {error}",
                            error = error
                        )
                        .into(),
                    );
                    return;
                }
            },
            _ => Vec::new(),
        };
        self.exclusions = exclusions.clone();
        self.refresh_exclusions(window);
        self.launch(
            window,
            diskreview_core::i18n::text("Ищем файлы для очистки…"),
            move |stop, send| {
                let report = scan::cleanup_scan_with_rules(
                    depth,
                    &exclusions,
                    &custom,
                    stop,
                    |source, entries| {
                        let _ = send.try_send(Event::Progress(diskreview_core::localized_format!(
                            "Проверяем {source} · записей: {entries}",
                            source = source,
                            entries = entries
                        )));
                    },
                );
                let registry = (cfg!(target_os = "windows")
                    && depth == Depth::Deep
                    && !stop.load(Ordering::Relaxed))
                .then(|| registry_cleanup::scan_with_stop(stop));
                Event::Scanned(report, depth, registry)
            },
        );
    }

    fn start_inventory(&mut self, window: &AppWindow) {
        if self.job.is_some() || !window.get_native_profile() {
            return;
        }
        self.clear_confirmation(window);
        self.launch(
            window,
            diskreview_core::i18n::text("Обновляем сведения…"),
            move |stop, send| {
                Event::InventoryUpdated(inventory::read(stop, |message| {
                    let _ = send.try_send(Event::Progress(message.into()));
                }))
            },
        );
    }

    #[cfg(windows)]
    fn reset_privacy(&mut self, window: &AppWindow) {
        self.privacy_plan = None;
        window.set_privacy_rows(ModelRc::default());
        window.set_privacy_notes(ModelRc::default());
        window.set_privacy_status(
            diskreview_core::i18n::text("Выберите категории для проверки.").into(),
        );
    }

    #[cfg(windows)]
    fn refresh_privacy_backups(&mut self, window: &AppWindow) {
        match privacy::backups() {
            Ok(backups) => {
                self.privacy_backups = backups;
                window.set_privacy_backups(model(self.privacy_backups.iter().map(|path| {
                    path.file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .as_ref()
                        .into()
                })));
            }
            Err(error) => {
                self.privacy_backups.clear();
                window.set_privacy_backups(ModelRc::default());
                window.set_privacy_status(
                    diskreview_core::localized_format!(
                        "Не удалось прочитать список копий. {error}",
                        error = error
                    )
                    .into(),
                );
            }
        }
    }

    #[cfg(windows)]
    fn clear_snapshot_diff(&mut self, window: &AppWindow) {
        self.snapshot_diff = None;
        window.set_snapshot_lines(ModelRc::default());
        window.set_snapshot_has_diff(false);
    }

    #[cfg(windows)]
    fn clear_editor(&mut self, window: &AppWindow) {
        self.editor_entries.clear();
        window.set_editor_selected(-1);
        window.set_editor_entries(ModelRc::default());
    }

    #[cfg(windows)]
    fn render_install(&self, window: &AppWindow) {
        window.set_install_selected(-1);
        let rows = self
            .install_report
            .as_ref()
            .into_iter()
            .flat_map(|report| &report.changes)
            .enumerate()
            .map(|(id, change)| InstallRow {
                id: id as i32,
                label: change.label().into(),
                can_clean: change.can_clean() && !self.install_cleaned.contains(&id),
            });
        window.set_install_changes(model(rows));
    }

    #[cfg(windows)]
    fn show_install_backups(
        &mut self,
        window: &AppWindow,
        backups: Result<Vec<PathBuf>, String>,
        status: &mut String,
    ) {
        self.install_backups = match backups {
            Ok(backups) => backups,
            Err(error) => {
                status.push_str(&diskreview_core::localized_format!(
                    " Не удалось загрузить копии. {error}",
                    error = error
                ));
                Vec::new()
            }
        };
        window.set_install_backups(model(self.install_backups.iter().map(|path| {
            path.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .as_ref()
                .into()
        })));
    }

    fn apply_registry(&mut self, window: &AppWindow, backup_index: i32) {
        if self.job.is_some() || !window.get_native_windows() || window.get_section() != 9 {
            return;
        }
        let selected: Vec<_> = self
            .registry_marked
            .iter()
            .filter_map(|&index| self.registry_entries.get(index).cloned())
            .collect();
        let backup = usize::try_from(backup_index)
            .ok()
            .and_then(|id| self.registry_backups.get(id))
            .cloned();
        if (backup_index >= 0 && backup.is_none()) || (backup_index < 0 && selected.is_empty()) {
            return;
        }
        self.launch(
            window,
            diskreview_core::i18n::text("Выполняем операцию с реестром…"),
            move |_, _| {
                let result = if let Some(path) = backup {
                    registry_cleanup::restore(&path).map(|result| {
                        registry_summary(
                            diskreview_core::localized_format!(
                                "Восстановлено: {} · пропущено: {}",
                                result.restored,
                                result.skipped
                            ),
                            result.notes,
                        )
                    })
                } else {
                    registry_cleanup::clean(&selected).map(|result| {
                        registry_summary(
                            diskreview_core::localized_format!(
                                "Удалено: {} · пропущено: {}",
                                result.removed,
                                result.skipped
                            ),
                            result.notes,
                        )
                    })
                };
                Event::RegistryApplied(result, registry_cleanup::scan())
            },
        );
        window.set_cancelable(false);
    }

    fn accept_registry(&mut self, window: &AppWindow, result: RegistryScan) {
        self.registry_marked.clear();
        self.registry_entries.clear();
        let message = match result {
            Ok(entries) => {
                self.registry_entries = entries;
                if self.registry_entries.is_empty() {
                    diskreview_core::i18n::text(
                        "Устаревшие записи в проверенных категориях не найдены.",
                    )
                    .to_owned()
                } else {
                    diskreview_core::localized_format!(
                        "Записей к проверке: {}. Отметьте нужные позиции.",
                        self.registry_entries.len()
                    )
                }
            }
            Err(error) => diskreview_core::localized_format!(
                "Реестр не удалось прочитать. {error}",
                error = error
            ),
        };
        window.set_registry_message(message.into());
        self.refresh_registry(window);
    }

    fn refresh_registry(&mut self, window: &AppWindow) {
        if window.get_native_windows() {
            let backups = registry_cleanup::list_backups().unwrap_or_default();
            if backups != self.registry_backups {
                self.registry_backups = backups;
                window.set_registry_backups(model(self.registry_backups.iter().map(|path| {
                    path.file_name().map_or_else(SharedString::default, |name| {
                        name.to_string_lossy().as_ref().into()
                    })
                })));
                window.set_registry_backup_index(if self.registry_backups.is_empty() {
                    -1
                } else {
                    0
                });
            }
            self.render_registry(window);
        }
    }

    fn render_registry(&self, window: &AppWindow) {
        window.set_registry_categories(model(RegistryCategory::ALL.into_iter().enumerate().map(
            |(i, c)| {
                CleanupCategoryRow {
                    id: i as i32,
                    name: c
                        .title()
                        .split_once(" · ")
                        .map_or(c.title(), |(name, _)| name)
                        .into(),
                    risk: if c.advanced() {
                        2
                    } else if matches!(c, RegistryCategory::TypedPaths | RegistryCategory::Mui) {
                        0
                    } else {
                        1
                    },
                    chosen: self.registry_categories.contains(&c),
                    summary: Default::default(),
                }
            },
        )));
        window.set_registry_count(self.registry_marked.len() as i32);
        window.set_registry_total(self.registry_entries.len() as i32);
        window.set_registry_rows(model(
            self.registry_entries
                .iter()
                .enumerate()
                .filter(|(_, e)| self.registry_categories.contains(&e.category()))
                .map(|(id, row)| RegistryRow {
                    id: id as i32,
                    name: row.label().into(),
                    path: path_text(Some(&row.path)),
                    chosen: self.registry_marked.contains(&id),
                }),
        ));
    }

    fn refresh_overview(&self, window: &AppWindow) {
        let foreground = !self.marked.is_empty();
        window.set_overview_plan_id("".into());
        window.set_ready_available(foreground);
        window.set_ready_summary(if foreground {
            window.get_plan_size()
        } else {
            "—".into()
        });
        let owner = window.as_weak();
        std::thread::spawn(move || {
            let usage = diskreview_core::volume::profile_usage().ok();
            let state = State::open().ok();
            let last = state.as_ref().and_then(|s| s.last_scan().ok().flatten());
            let saved = state.as_ref().and_then(|s| {
                let id = s.latest_plan_id().ok()??;
                let (count, bytes, _) = s.ready_plan(id).ok()?.summary();
                (count > 0).then_some((id, count, bytes))
            });
            let _ = owner.upgrade_in_event_loop(move |window| {
                if window.get_section() != 0 {
                    return;
                }
                if let Some((used, total)) = usage {
                    window.set_volume_summary(
                        format!("{} / {}", size_text(used), size_text(total)).into(),
                    );
                }
                window.set_last_scan(last.unwrap_or_else(|| "—".into()).into());
                if let Some((id, count, bytes)) = saved {
                    window.set_ready_available(true);
                    window.set_ready_summary(format!("{count} · {}", size_text(bytes)).into());
                    window.set_overview_plan_id(id.to_string().into());
                }
            });
        });
    }

    fn start_services(&mut self, window: &AppWindow) {
        if self.job.is_some() || !window.get_native_profile() {
            return;
        }
        self.clear_confirmation(window);
        self.launch(
            window,
            diskreview_core::i18n::text("Читаем список служб…"),
            |_, _| Event::Services(maintenance::services()),
        );
        if self.job.is_some() {
            window.set_service_message(diskreview_core::i18n::text("Читаем список служб…").into());
        }
    }

    fn prepare_personal_deletion(&mut self, window: &AppWindow) -> bool {
        if self.job.is_some()
            || !matches!(window.get_section(), 1 | 2)
            || !window.get_native_profile()
        {
            return false;
        }
        let Some(row) = self
            .selected_row()
            .filter(|row| self.can_trash_personal(row))
        else {
            return false;
        };
        match operations::prepare_personal_file(&row.path) {
            Ok(file) => {
                window.set_trash_warning(file.is_personal());
                window.set_trash_path(row.path.to_string_lossy().as_ref().into());
                self.pending_personal = Some(file);
                true
            }
            Err(error) => {
                Self::show_trash_error(
                    window,
                    diskreview_core::localized_format!(
                        "Файл остался на месте. {error}",
                        error = error
                    ),
                );
                false
            }
        }
    }

    fn can_trash_personal(&self, row: &Row) -> bool {
        self.state.is_some()
            && (row.status == Status::Protected || row.status == Status::Skipped && row.manual)
            && !scan::is_excluded(&row.path, &self.exclusions)
    }

    fn start_cleanup(&mut self, window: &AppWindow) {
        if self.job.is_some() || window.get_section() != 5 || !window.get_native_profile() {
            return;
        }
        let plan: Vec<_> = self
            .marked
            .iter()
            .filter_map(|&id| self.candidate(id).cloned())
            .collect();
        if plan.is_empty() {
            return;
        }
        window.set_cleanup_message("".into());
        self.request_removal(
            window,
            (
                plan.len(),
                plan.iter()
                    .fold(0u64, |sum, file| sum.saturating_add(file.size())),
            ),
            plan.iter()
                .filter(|candidate| candidate.needs_path_confirmation())
                .map(|candidate| candidate.path().to_owned())
                .collect(),
            move |mode, stop, send| {
                Event::Cleaned(operations::clean_confirmed(
                    &plan,
                    stop,
                    mode,
                    |index, total| {
                        let _ = send.try_send(Event::Progress(diskreview_core::localized_format!(
                            "Очистка · {index} / {total}",
                            index = index,
                            total = total
                        )));
                    },
                ))
            },
        );
    }

    fn show_trash_error(window: &AppWindow, message: String) {
        window.set_status(message.as_str().into());
        if window.get_section() == 5 {
            window.set_cleanup_message(message.into());
        } else {
            window.set_operation_has_leftovers(false);
            window.set_operation_title(diskreview_core::i18n::text("Перенос в корзину").into());
            window.set_operation_message(message.into());
            window.set_operation_can_retry(false);
            window.invoke_show_operation_result();
        }
    }

    fn start_maintenance(&mut self, window: &AppWindow, action: Action) {
        if self.job.is_some() || !window.get_native_windows() {
            return;
        }
        self.launch(
            window,
            diskreview_core::i18n::text("Ожидаем результат Windows…"),
            move |stop, send| {
                let refresh =
                    matches!(&action, Action::Uninstall { .. } | Action::Component { .. });
                let title = match &action {
                    Action::Component { component, .. } => Some(
                        diskreview_core::localized_format!("Удаление {}", component.label()),
                    ),
                    Action::Uninstall { .. } => {
                        Some(diskreview_core::i18n::text("Удаление программы").into())
                    }
                    Action::Service { .. } => {
                        Some(diskreview_core::i18n::text("Изменение службы").into())
                    }
                    _ => None,
                };
                let result = maintenance::perform_with_review(action, stop, |message| {
                    let _ = send.try_send(Event::Progress(message.into()));
                });
                let refresh = refresh && result.is_ok() && !stop.load(Ordering::Relaxed);
                let _ = send.send(Event::MaintenanceResult(result, title));
                Event::Maintained(refresh.then(|| inventory::read(stop, |_| {})))
            },
        );
    }

    fn show_leftovers(window: &AppWindow, report: &maintenance::LeftoverReport) {
        window.set_has_leftover_report(true);
        window.set_leftover_app(report.name.as_str().into());
        window.set_leftover_notes(report.notes.join("\n").into());
        window.set_leftover_entries(model(report.entries.iter().enumerate().map(
            |(id, entry)| {
                let (location, is_folder) = match entry {
                    maintenance::Leftover::Folder(path) => (path_text(Some(path)), true),
                    maintenance::Leftover::Registry(key) => (key.as_str().into(), false),
                };
                LeftoverRow {
                    id: id as i32,
                    location,
                    is_folder,
                }
            },
        )));
    }

    fn confirm(
        &mut self,
        window: &AppWindow,
        action: Action,
        title: String,
        detail: &str,
        label: &str,
    ) {
        if self.job.is_some() || !window.get_native_windows() {
            return;
        }
        self.pending = Some(action);
        window.set_confirm_title(title.into());
        window.set_confirm_detail(detail.into());
        window.set_confirm_label(label.into());
    }

    fn cancel_pending_removal(&mut self, window: &AppWindow) {
        let personal = self.pending_personal.take().is_some();
        if self.pending_removal.take().is_some() || personal {
            window.invoke_dismiss_disposition();
        }
    }

    fn clear_confirmation(&mut self, window: &AppWindow) {
        self.cancel_pending_removal(window);
        self.pending = None;
        window.set_confirm_title("".into());
    }

    fn request_removal(
        &mut self,
        window: &AppWindow,
        totals: (usize, u64),
        paths: Vec<PathBuf>,
        work: impl FnOnce(RemovalMode, &AtomicBool, &mpsc::SyncSender<Event>) -> Event + Send + 'static,
    ) {
        if self.job.is_some() || self.pending_removal.is_some() {
            return;
        }
        if totals.0 == 0 || !window.get_permanent_deletion() {
            self.run_removal(window, RemovalMode::Trash, Box::new(work));
        } else {
            self.pending_removal = Some(PendingRemoval {
                work: Box::new(work),
                section: window.get_section(),
                expires: Instant::now() + Duration::from_secs(120),
                paths,
                reviewing_paths: false,
            });
            window.set_disposition_totals(
                diskreview_core::localized_format!("Файлов: {} · {} Б", totals.0, totals.1).into(),
            );
            window.invoke_show_disposition();
        }
    }
    fn run_removal(&mut self, window: &AppWindow, mode: RemovalMode, work: RemovalWork) {
        self.launch(
            window,
            diskreview_core::i18n::text("Перепроверяем выбранные объекты…"),
            move |stop, send| work(mode, stop, send),
        );
    }

    fn launch(
        &mut self,
        window: &AppWindow,
        label: &str,
        run: impl FnOnce(&AtomicBool, &mpsc::SyncSender<Event>) -> Event + Send + 'static,
    ) {
        self.cancel_pending_removal(window);
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let (send, events) = mpsc::sync_channel(16);
        if let Err(error) = thread::Builder::new()
            .name("diskreview-worker".into())
            .spawn(move || {
                let mut event = run(&worker_stop, &send);
                if let Event::Scanned(report, _, _) = &mut event {
                    report.rows.sort_unstable_by(|a, b| {
                        b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path))
                    });
                }
                let _ = send.send(event);
            })
        {
            window.set_status(
                diskreview_core::localized_format!(
                    "Не удалось запустить операцию: {error}",
                    error = error
                )
                .into(),
            );
            return;
        }
        self.job = Some(Job { stop, events });
        window.set_cancelable(true);
        window.set_busy(true);
        window.set_status(label.into());
    }

    fn poll(&mut self, window: &AppWindow) {
        if self.pending_removal.as_ref().is_some_and(|pending| {
            !pending.current_for(window.get_section(), Instant::now())
                || !window.get_native_profile()
        }) {
            self.cancel_pending_removal(window);
        }
        if self
            .instance
            .as_ref()
            .is_some_and(|instance| instance.take_raise_request())
        {
            raise_window(window);
        }
        if self.job.is_none()
            && window.get_native_profile()
            && window.get_section() != 5
            && self.pending.is_none()
            && self.pending_personal.is_none()
            && self.pending_removal.is_none()
            && self
                .last_schedule_poll
                .is_none_or(|last| last.elapsed() >= Duration::from_secs(1))
        {
            self.last_schedule_poll = Some(Instant::now());
            let request = self
                .state
                .as_ref()
                .and_then(|s| s.take_plan_request().ok().flatten());
            if let Some(id) = request {
                raise_window(window);
                self.launch(
                    window,
                    diskreview_core::i18n::text("Открываем сохранённый план…"),
                    move |stop, _| {
                        let saved =
                            State::open().and_then(|s| Ok((s.ready_plan(id)?, s.exclusions()?)));
                        match saved {
                            Ok((plan, exclusions)) => Event::Scanned(
                                plan.review(scan::cleanup_scan(
                                    Depth::Quick,
                                    &exclusions,
                                    stop,
                                    |_, _| {},
                                )),
                                Depth::Quick,
                                None,
                            ),
                            Err(_) => Event::PlanExpired,
                        }
                    },
                );
                return;
            }
            if self
                .state
                .as_ref()
                .is_some_and(|state| state.take_scheduled_review().unwrap_or(false))
            {
                if self.marked.is_empty() {
                    window.set_section(1);
                    self.start(window, Depth::Quick);
                } else {
                    window.set_section(1);
                    window.set_status(
                        diskreview_core::i18n::text("Открыт текущий выбор. Для нового результата запустите быструю очистку.")
                            .into(),
                    );
                }
            }
        }
        let Some(job) = &self.job else {
            return;
        };
        loop {
            match job.events.try_recv() {
                #[cfg(windows)]
                Ok(Event::RestoreList(rows, notes)) => {
                    self.job = None;
                    window.set_busy(false);
                    window.set_restore_labels(model(rows.iter().map(|b| b.label().into())));
                    window.set_restore_note(notes.join("\n").into());
                    self.restore_entries = rows;
                    window.set_restore_index(-1);
                    return;
                }
                Ok(Event::Progress(message)) => {
                    if !job.stop.load(Ordering::Relaxed) {
                        window.set_status(message.into());
                    }
                }
                Ok(Event::PlanExpired) => {
                    self.job = None;
                    window.set_busy(false);
                    window.set_status(
                        diskreview_core::i18n::text(
                            "Сохранённый план больше недоступен. Запустите проверку повторно.",
                        )
                        .into(),
                    );
                    return;
                }
                Ok(Event::Scanned(report, depth, registry)) => {
                    let partial = report.stopped || job.stop.load(Ordering::Relaxed);
                    let attention =
                        report.limited || report.skipped_entries > 0 || !report.notes.is_empty();
                    let scanned = report.scanned_entries;
                    let sources = report.sources_scanned;
                    self.job = None;
                    self.report = Some(report);
                    self.page = 0;
                    self.selected = None;
                    self.result_group = None;
                    self.marked.clear();
                    if !partial {
                        self.mark_default_plan();
                    }
                    let count = self.report.as_ref().map_or(0, |report| {
                        (0..report.rows.len())
                            .filter(|&id| self.candidate(id).is_some())
                            .count()
                    });
                    if let Some(registry) = registry {
                        self.accept_registry(window, registry);
                    }
                    let mode = if depth == Depth::Quick {
                        diskreview_core::i18n::text("Быстрая очистка")
                    } else {
                        diskreview_core::i18n::text("Глубокая очистка")
                    };
                    window.set_status(
                        diskreview_core::localized_format!(
                            "{mode} · {} · источников: {sources}{}",
                            if partial {
                                diskreview_core::i18n::text("Проверка остановлена").into()
                            } else if count == 0 {
                                diskreview_core::i18n::text("Нет файлов, доступных для переноса")
                                    .into()
                            } else {
                                diskreview_core::localized_format!(
                                    "Готово к переносу: {count}",
                                    count = count
                                )
                            },
                            if attention {
                                diskreview_core::i18n::text(" · подробности в журнале")
                            } else {
                                ""
                            },
                            mode = mode,
                            sources = sources
                        )
                        .into(),
                    );
                    window.set_scanned(scanned.to_string().into());
                    if let Some(state) = &self.state {
                        let _ = state.record_scan();
                    }
                    window.set_has_report(true);
                    window.set_query("".into());
                    window.set_filter(if count > 0 { 1 } else { 0 });
                    window.set_busy(false);
                    window.set_section(1);
                    window.set_cleanup_files(false);
                    self.refresh_journal(window);
                    self.refresh_results(window);
                    return;
                }
                #[cfg(windows)]
                Ok(Event::PrivacyScanned(result)) => {
                    let cancelled = job.stop.load(Ordering::Relaxed);
                    self.job = None;
                    window.set_busy(false);
                    if window.get_section() == 11 {
                        let status = match result {
                            Ok(plan) if !cancelled && !plan.stopped => {
                                let rows: Vec<SharedString> = plan
                                    .rows()
                                    .map(|(category, path)| {
                                        format!("{} · {path}", category.label()).into()
                                    })
                                    .collect();
                                let count = rows.len();
                                window.set_privacy_rows(ModelRc::new(VecModel::from(rows)));
                                window.set_privacy_notes(model(
                                    plan.notes.iter().map(|note| note.as_str().into()),
                                ));
                                self.privacy_plan = (count > 0).then_some(plan);
                                diskreview_core::localized_format!(
                                    "Записей в плане: {count}.",
                                    count = count
                                )
                            }
                            Ok(_) => {
                                diskreview_core::i18n::text("Проверка остановлена.").to_owned()
                            }
                            Err(error) => error,
                        };
                        window.set_privacy_status(status.as_str().into());
                        window.set_status(status.into());
                    } else {
                        window.set_status(
                            diskreview_core::i18n::text("Проверка следов завершилась.").into(),
                        );
                    }
                    return;
                }
                #[cfg(windows)]
                Ok(Event::PrivacyApplied(result)) => {
                    self.job = None;
                    window.set_busy(false);
                    let (status, notes) = result.unwrap_or_else(|error| (error, Vec::new()));
                    self.refresh_privacy_backups(window);
                    window.set_privacy_status(status.as_str().into());
                    window.set_privacy_notes(model(notes.iter().map(|note| note.as_str().into())));
                    self.maintenance_notes.push(status.clone());
                    self.refresh_journal(window);
                    window.set_status(status.into());
                    return;
                }
                #[cfg(windows)]
                Ok(Event::SnapshotsListed(result, message)) => {
                    self.job = None;
                    window.set_busy(false);
                    self.clear_snapshot_diff(window);
                    let status = match result {
                        Ok(snapshots) => {
                            self.snapshots = snapshots;
                            window.set_snapshot_list(model(
                                self.snapshots
                                    .iter()
                                    .map(|saved| saved.label.as_str().into()),
                            ));
                            message.unwrap_or_else(|| {
                                diskreview_core::localized_format!(
                                    "Снимков: {}.",
                                    self.snapshots.len()
                                )
                            })
                        }
                        Err(error) => diskreview_core::localized_format!(
                            "Не удалось прочитать список снимков. {error}",
                            error = error
                        ),
                    };
                    window.set_snapshot_status(status.as_str().into());
                    window.set_status(status.into());
                    return;
                }
                #[cfg(windows)]
                Ok(Event::SnapshotsCompared(result)) => {
                    self.job = None;
                    window.set_busy(false);
                    let status = match result {
                        Ok(diff) => {
                            let lines = diff.lines();
                            window.set_snapshot_lines(model(
                                lines.iter().map(|line| line.as_str().into()),
                            ));
                            window.set_snapshot_has_diff(true);
                            let status = if lines.is_empty() {
                                diskreview_core::i18n::text("Изменений нет.").into()
                            } else {
                                diskreview_core::localized_format!(
                                    "Строк в сравнении: {}.",
                                    lines.len()
                                )
                            };
                            self.snapshot_diff = Some(Arc::new(diff));
                            status
                        }
                        Err(error) => error,
                    };
                    window.set_snapshot_status(status.as_str().into());
                    window.set_status(status.into());
                    return;
                }
                #[cfg(windows)]
                Ok(Event::SnapshotExported(result)) => {
                    self.job = None;
                    window.set_busy(false);
                    let status = result
                        .map(|()| diskreview_core::i18n::text("Файл сохранён.").to_owned())
                        .unwrap_or_else(|error| error);
                    window.set_snapshot_status(status.as_str().into());
                    window.set_status(status.into());
                    return;
                }
                #[cfg(windows)]
                Ok(Event::EditorSearched(result)) => {
                    self.job = None;
                    window.set_busy(false);
                    let status = match result {
                        Ok(result) => {
                            self.editor_entries = result.entries;
                            window.set_editor_entries(model(
                                self.editor_entries.iter().enumerate().map(|(id, entry)| {
                                    let data = entry.editable_text();
                                    EditorRow {
                                        id: id as i32,
                                        label: entry.label().into(),
                                        details: entry.details().into(),
                                        editable: data.is_some(),
                                        data: data.unwrap_or_default().into(),
                                    }
                                }),
                            ));
                            let limit = if result.limited {
                                diskreview_core::i18n::text(
                                    " Показаны первые результаты. Уточните запрос.",
                                )
                            } else {
                                ""
                            };
                            diskreview_core::localized_format!(
                                "Результатов: {}.{limit}",
                                self.editor_entries.len(),
                                limit = limit
                            )
                        }
                        Err(error) => error,
                    };
                    window.set_editor_status(status.as_str().into());
                    window.set_status(status.into());
                    return;
                }
                #[cfg(windows)]
                Ok(Event::EditorBackups(result, mut status)) => {
                    self.job = None;
                    window.set_busy(false);
                    self.editor_backups = match result {
                        Ok(backups) => backups,
                        Err(error) => {
                            status.push_str(&diskreview_core::localized_format!(
                                " Список копий недоступен. {error}",
                                error = error
                            ));
                            Vec::new()
                        }
                    };
                    window.set_editor_backups(model(
                        self.editor_backups
                            .iter()
                            .map(|backup| backup.label.as_str().into()),
                    ));
                    window.set_editor_status(status.as_str().into());
                    window.set_status(status.into());
                    return;
                }
                #[cfg(windows)]
                Ok(Event::InstallStarted(result)) => {
                    let cancelled = job.stop.load(Ordering::Relaxed);
                    self.job = None;
                    window.set_busy(false);
                    let status = match result {
                        Ok(watch) if !cancelled => {
                            self.install_watch = Some(Arc::new(watch));
                            window.set_install_watching(true);
                            diskreview_core::i18n::text("Исходный снимок готов. Запустите установщик. По завершении нажмите «Завершить и сравнить».").to_owned()
                        }
                        Ok(_) => {
                            diskreview_core::i18n::text("Исходная проверка остановлена.").into()
                        }
                        Err(error) => error,
                    };
                    window.set_install_status(status.as_str().into());
                    window.set_status(status.into());
                    return;
                }
                #[cfg(windows)]
                Ok(Event::InstallFinished(result)) => {
                    self.job = None;
                    window.set_busy(false);
                    let status = match result {
                        Ok(report) => {
                            self.install_watch = None;
                            window.set_install_watching(false);
                            let status = report.status();
                            self.install_report = Some(report);
                            self.install_cleaned.clear();
                            self.render_install(window);
                            status
                        }
                        Err(error) => error,
                    };
                    window.set_install_status(status.as_str().into());
                    window.set_status(status.into());
                    return;
                }
                #[cfg(windows)]
                Ok(Event::InstallLoaded(result, backups)) => {
                    self.job = None;
                    window.set_busy(false);
                    let mut status = match result {
                        Ok(report) => {
                            let status = report.as_ref().map_or_else(
                                || {
                                    diskreview_core::i18n::text("Сохранённых отчётов пока нет.")
                                        .into()
                                },
                                install::Report::status,
                            );
                            self.install_report = report;
                            self.render_install(window);
                            status
                        }
                        Err(error) => error,
                    };
                    self.show_install_backups(window, backups, &mut status);
                    window.set_install_status(status.as_str().into());
                    window.set_status(status.into());
                    return;
                }
                #[cfg(windows)]
                Ok(Event::InstallApplied(result, backups, index)) => {
                    self.job = None;
                    window.set_busy(false);
                    if result.is_ok()
                        && let Some(index) = index
                    {
                        self.install_cleaned.insert(index);
                    }
                    let mut status = result.unwrap_or_else(|error| error);
                    self.show_install_backups(window, backups, &mut status);
                    self.render_install(window);
                    self.refresh_journal(window);
                    window.set_install_status(status.as_str().into());
                    window.set_status(status.into());
                    return;
                }
                Ok(Event::MapScanned(result)) => {
                    self.job = None;
                    window.set_busy(false);
                    let status = match result {
                        Ok(tree) => {
                            let result = if tree.stopped {
                                diskreview_core::i18n::text(
                                    "Сканирование остановлено, показана часть данных.",
                                )
                            } else if tree.limited {
                                diskreview_core::i18n::text(
                                    "Достигнут предел сканирования, показана часть данных.",
                                )
                            } else {
                                diskreview_core::i18n::text("Сканирование завершено.")
                            };
                            let status = diskreview_core::localized_format!(
                                "{result} Записей: {}. Пропущено: {}.",
                                tree.entries,
                                tree.skipped,
                                result = result
                            );
                            self.map_tree = Some(Arc::new(tree));
                            self.map_folder = 0;
                            self.map_page = 0;
                            self.map_selected = None;
                            self.map_review = None;
                            self.render_map(window);
                            status
                        }
                        Err(error) => diskreview_core::localized_format!(
                            "Не удалось открыть папку. {error}",
                            error = error
                        ),
                    };
                    window.set_map_note(status.as_str().into());
                    window.set_status(status.into());
                    return;
                }
                Ok(Event::MapReviewed(review)) => {
                    let stopped = job.stop.load(Ordering::Relaxed);
                    self.job = None;
                    window.set_busy(false);
                    let status = if stopped {
                        diskreview_core::i18n::text("Подготовка к проверке остановлена.").into()
                    } else {
                        let limited = if review.limited {
                            diskreview_core::i18n::text(" Показаны первые 500 файлов.")
                        } else {
                            ""
                        };
                        let status = diskreview_core::localized_format!(
                            "Файлов для проверки: {}. Пропущено: {}.{limited}",
                            review.files.len(),
                            review.skipped,
                            limited = limited
                        );
                        self.map_selected = None;
                        self.map_review = Some(review);
                        self.render_map(window);
                        status
                    };
                    window.set_map_note(status.as_str().into());
                    window.set_status(status.into());
                    return;
                }
                Ok(Event::MapCleaned(result)) => {
                    self.job = None;
                    window.set_busy(false);
                    let status = match result {
                        Ok(batch) => batch
                            .items
                            .first()
                            .map(|item| item.message.clone())
                            .unwrap_or_else(|| {
                                diskreview_core::i18n::text("Перенос остановлен.").into()
                            }),
                        Err(error) => error,
                    };
                    window.set_map_note(status.as_str().into());
                    window.set_status(status.into());
                    self.refresh_journal(window);
                    return;
                }
                #[cfg(windows)]
                Ok(Event::ServicingScan(result)) => {
                    self.job = None;
                    window.set_busy(false);
                    match result {
                        Ok(rows) => {
                            self.servicing = rows;
                            window.set_servicing_rows(model(self.servicing.iter().map(|r| {
                                format!(
                                    "{} · {}",
                                    r.source.title(),
                                    if r.partial {
                                        format!("не менее {} (неполные данные)", size_text(r.bytes))
                                    } else if r.present {
                                        size_text(r.bytes)
                                    } else {
                                        "не найдено".into()
                                    }
                                )
                                .into()
                            })));
                            window.set_servicing_warnings(model(self.servicing.iter().map(|r| {
                                if r.present || r.partial {
                                    r.source.warning().into()
                                } else {
                                    "".into()
                                }
                            })));
                            window.set_status(
                                diskreview_core::i18n::text(
                                    "Размеры рассчитаны. Окончательный объём определяет Windows.",
                                )
                                .into(),
                            );
                        }
                        Err(e) => window.set_status(e.into()),
                    }
                    return;
                }
                #[cfg(windows)]
                Ok(Event::ServicingDone(result)) => {
                    self.job = None;
                    window.set_busy(false);
                    let msg = result.unwrap_or_else(|e| e);
                    self.maintenance_notes.push(msg.clone());
                    window.set_status(msg.into());
                    self.refresh_journal(window);
                    return;
                }
                Ok(Event::RegistryScanned(result)) => {
                    let cancelled = job.stop.load(Ordering::Relaxed);
                    self.job = None;
                    window.set_busy(false);
                    self.accept_registry(window, result);
                    window.set_status(
                        diskreview_core::i18n::text(if cancelled {
                            "Операция остановлена."
                        } else {
                            "Проверка реестра завершена."
                        })
                        .into(),
                    );
                    return;
                }
                Ok(Event::RegistryApplied(result, scan)) => {
                    self.job = None;
                    window.set_busy(false);
                    self.accept_registry(window, scan);
                    let message = result.unwrap_or_else(|error| {
                        diskreview_core::localized_format!(
                            "Операция с реестром не завершена. {error}",
                            error = error
                        )
                    });
                    window.set_registry_message(message.as_str().into());
                    self.maintenance_notes.push(message.clone());
                    self.refresh_journal(window);
                    window.set_status(message.into());
                    return;
                }
                Ok(Event::Cleaned(result)) => {
                    self.job = None;
                    window.set_busy(false);
                    match result {
                        Ok(batch) => self.cleanup_finished(window, batch),
                        Err(error) => Self::show_trash_error(
                            window,
                            diskreview_core::localized_format!(
                                "Файлы остались на месте. {error}",
                                error = error
                            ),
                        ),
                    }
                    return;
                }
                Ok(Event::InventoryUpdated(inventory)) => {
                    self.job = None;
                    window.set_busy(false);
                    self.inventory = Some(inventory);
                    self.inventory_selected = None;
                    window.set_status(diskreview_core::i18n::text("Сведения обновлены.").into());
                    self.refresh_inventory(window);
                    self.refresh_journal(window);
                    return;
                }
                Ok(Event::Services(result)) => {
                    self.job = None;
                    window.set_busy(false);
                    match result {
                        Ok(services) => {
                            window.set_status(
                                diskreview_core::localized_format!(
                                    "Служб найдено: {}",
                                    services.rows.len()
                                )
                                .into(),
                            );
                            window.set_service_message(
                                services.notice.as_deref().unwrap_or_default().into(),
                            );
                            self.services = Some(services);
                        }
                        Err(error) => {
                            window.set_service_message(
                                diskreview_core::localized_format!(
                                    "Не удалось обновить список служб. {error}",
                                    error = error
                                )
                                .into(),
                            );
                            window.set_status(
                                diskreview_core::i18n::text("Не удалось обновить список служб.")
                                    .into(),
                            );
                        }
                    }
                    self.render_services(window);
                    return;
                }
                Ok(Event::MaintenanceResult(result, title)) => {
                    window.set_operation_has_leftovers(false);
                    let (message, retry) = match result {
                        Ok(outcome) => {
                            if let Some(report) = outcome.leftovers {
                                Self::show_leftovers(window, &report);
                                self.leftovers = Some(report);
                                window.set_operation_has_leftovers(true);
                            }
                            (outcome.message, None)
                        }
                        Err(failure) => (
                            failure.message,
                            failure
                                .retry_as_admin
                                .filter(|_| !job.stop.load(Ordering::Relaxed)),
                        ),
                    };
                    self.maintenance_notes.push(message.clone());
                    self.refresh_journal(window);
                    window.set_status(message.as_str().into());
                    self.retry_component = retry;
                    if let Some(title) = title {
                        let body = retry.and_then(Component::admin_effect).map_or_else(
                            || message.clone(),
                            |effect| format!("{message}\n\n{effect}"),
                        );
                        window.set_operation_title(title.into());
                        window.set_operation_message(body.into());
                        window.set_operation_can_retry(retry.is_some());
                        window.invoke_show_operation_result();
                    }
                }
                Ok(Event::Maintained(inventory)) => {
                    self.job = None;
                    window.set_busy(false);
                    if let Some(inventory) = inventory {
                        self.inventory = Some(inventory);
                        self.inventory_selected = None;
                    }
                    self.refresh_inventory(window);
                    self.refresh_journal(window);
                    if window.get_section() == 16 {
                        self.start_services(window);
                    }
                    return;
                }
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.job = None;
                    window.set_busy(false);
                    self.refresh_journal(window);
                    window.set_status(
                        diskreview_core::i18n::text("Операция прервана из-за ошибки.").into(),
                    );
                    return;
                }
            }
        }
    }

    fn render_services(&self, window: &AppWindow) {
        let query = window.get_service_query().trim().to_lowercase();
        let scenario = selected_service_scenario(window);
        window.set_service_management(
            self.services
                .as_ref()
                .and_then(|list| list.management_warning)
                .unwrap_or_default()
                .into(),
        );
        window.set_services(model(
            self.services
                .iter()
                .flat_map(|list| &list.rows)
                .filter(|row| {
                    scenario.is_none_or(|scenario| {
                        row.changeable
                            .is_some_and(|service| service.recommendation().scenario == scenario)
                    })
                })
                .filter(|row| {
                    query.is_empty()
                        || row.name.to_lowercase().contains(&query)
                        || row.key.to_lowercase().contains(&query)
                })
                .map(|row| {
                    let recommendation = row.changeable.map(Service::recommendation);
                    let mut detail = String::new();
                    let mut apply_label = "";
                    if let Some(item) =
                        recommendation.filter(|item| Some(item.scenario) == scenario)
                    {
                        detail = item.detail();
                        apply_label = match item.target {
                            Mode::Manual => diskreview_core::i18n::text("Настроить ручной запуск…"),
                            _ => diskreview_core::i18n::text("Отключить запуск…"),
                        };
                    }
                    let restore_label = row.saved.map(|mode| {
                        if !detail.is_empty() {
                            detail.push('\n');
                        }
                        detail.push_str(&diskreview_core::localized_format!(
                            "Исходный режим · {}",
                            mode.label()
                        ));
                        diskreview_core::localized_format!("Подтвердить возврат: {}", mode.label())
                    });
                    ServiceRow {
                        id: row
                            .changeable
                            .and_then(|service| {
                                Service::ALL.iter().position(|&value| value == service)
                            })
                            .map_or(-1, |index| index as i32),
                        name: row.name.as_str().into(),
                        key: row.key.as_str().into(),
                        state: row.status.into(),
                        mode: row.startup.into(),
                        detail: detail.into(),
                        apply_label: apply_label.into(),
                        restore_label: restore_label.unwrap_or_default().into(),
                        can_apply: row.can_apply,
                    }
                }),
        ));
    }

    fn refresh_inventory(&mut self, window: &AppWindow) {
        let section = window.get_section();
        if !matches!(section, 6 | 7) {
            return;
        }
        let query = window.get_inventory_query().trim().to_lowercase();
        let mut rows = Vec::new();
        if let Some(inventory) = &self.inventory {
            if section == 6 {
                let now = std::time::SystemTime::now().into();
                rows.extend(
                    inventory
                        .apps
                        .iter()
                        .enumerate()
                        .filter(|(_, item)| {
                            (!window.get_rare_apps() || item.rarely_used(now))
                                && item.name.to_lowercase().contains(&query)
                        })
                        .map(|(id, item)| SystemRow {
                            id: id as i32,
                            name: item.name.as_str().into(),
                            label: item.activity_text().into(),
                            detail: item.detail.as_str().into(),
                            path: path_text(item.path.as_deref()),
                            uninstallable: item.msi_product().is_some(),
                        }),
                );
            } else {
                rows.extend(
                    inventory
                        .backups
                        .iter()
                        .enumerate()
                        .filter(|(_, item)| {
                            item.name.to_lowercase().contains(&query)
                                || item.kind.to_lowercase().contains(&query)
                        })
                        .map(|(id, item)| SystemRow {
                            id: id as i32,
                            name: item.name.as_str().into(),
                            label: item.kind.into(),
                            detail: item.detail.as_str().into(),
                            path: path_text(item.path.as_deref()),
                            uninstallable: false,
                        }),
                );
            }
        }
        let selected = self
            .inventory_selected
            .and_then(|id| rows.iter().find(|row| row.id == id as i32))
            .cloned();
        if selected.is_none() {
            self.inventory_selected = None;
        }
        window.set_inventory_selected(selected.unwrap_or(SystemRow {
            id: -1,
            ..Default::default()
        }));
        window.set_inventory_scanned(self.inventory.is_some());
        window.set_inventory_rows(ModelRc::new(VecModel::from(rows)));
    }

    fn inventory_path(&self, section: i32) -> Option<&Path> {
        let id = self.inventory_selected?;
        let inventory = self.inventory.as_ref()?;
        if section == 6 {
            inventory.apps.get(id)?.path.as_deref()
        } else if section == 7 {
            inventory.backups.get(id)?.path.as_deref()
        } else {
            None
        }
    }

    fn cleanup_finished(&mut self, window: &AppWindow, batch: Batch) {
        let mut outcomes: BTreeMap<_, _> = batch
            .items
            .into_iter()
            .map(|item| (item.path, (item.outcome, item.message)))
            .collect();
        let attempted = outcomes.len();
        let moved = outcomes
            .values()
            .filter(|(outcome, _)| *outcome == Outcome::Moved)
            .count();
        let deleted = outcomes
            .values()
            .filter(|(outcome, _)| *outcome == Outcome::Deleted)
            .count();
        let first_problem = outcomes
            .values()
            .find(|(outcome, _)| !matches!(outcome, Outcome::Moved | Outcome::Deleted))
            .map(|(_, message)| message.clone());
        let mut can_retry = false;
        if let Some(report) = &mut self.report {
            for (id, row) in report.rows.iter_mut().enumerate() {
                if let Some((outcome, reason)) = outcomes.remove(&row.path) {
                    if outcome == Outcome::Failed && row.candidate().is_some() {
                        row.reason = reason;
                        can_retry |= self.marked.contains(&id);
                        continue;
                    }
                    self.marked.remove(&id);
                    let status = match outcome {
                        Outcome::Moved => Status::Moved,
                        Outcome::Deleted => Status::Deleted,
                        Outcome::Verify => Status::Verify,
                        Outcome::Failed | Outcome::Skipped => Status::Skipped,
                    };
                    row.update_after_cleanup(status, reason);
                }
            }
        }
        let mut summary = diskreview_core::localized_format!(
            "{}В корзине: {moved} · безвозвратно: {deleted} · {} · пропущено: {}",
            if batch.stopped {
                "Операция остановлена. "
            } else {
                ""
            },
            size_text(batch.moved_bytes),
            attempted - moved - deleted,
            moved = moved,
            deleted = deleted
        );
        if let Some(problem) = first_problem {
            summary.push_str(&format!(". {problem}"));
        }
        let deferred = batch.pause_reason.is_some();
        if let Some(reason) = batch.pause_reason {
            summary.push_str(&format!(". {reason}"));
            can_retry = true;
        }
        if (batch.stopped || deferred) && !self.marked.is_empty() {
            summary.push_str(&diskreview_core::localized_format!(
                " В плане осталось файлов: {}.",
                self.marked.len()
            ));
        }
        if window.get_section() == 5 && can_retry && !self.marked.is_empty() {
            window.set_cleanup_message(summary.into());
            window.set_status(
                diskreview_core::i18n::text("Оставшиеся файлы можно перенести повторно.").into(),
            );
        } else {
            window.set_status(summary.into());
            if window.get_section() == 5 {
                window.set_section(1);
                if window.get_filter() == 1 && !self.has_candidates() {
                    window.set_filter(0);
                }
            }
        }
        self.refresh_journal(window);
        self.refresh_results(window);
    }

    fn reconcile_journal(&mut self, window: &AppWindow) {
        let Some(state) = self.state.as_mut() else {
            return;
        };
        match state.reconcile_unresolved() {
            Ok(report) if report.closed > 0 || report.still_open > 0 => {
                window.set_status(
                    diskreview_core::localized_format!(
                        "Журнал: закрыто автоматически {}, ещё требуют проверки {}.",
                        report.closed,
                        report.still_open
                    )
                    .into(),
                );
            }
            Ok(_) => {}
            Err(error) => {
                window.set_status(
                    diskreview_core::localized_format!(
                        "Не удалось сверить журнал: {error}",
                        error = error
                    )
                    .into(),
                );
            }
        }
    }

    fn resolve_journal(&mut self, window: &AppWindow, id: &str, decision: JournalDecision) {
        if self.job.is_some() {
            window.set_status(
                diskreview_core::i18n::text("Дождитесь завершения текущей операции.").into(),
            );
            return;
        }
        let Some(state) = self.state.as_mut() else {
            window.set_status(diskreview_core::i18n::text("Журнал недоступен.").into());
            return;
        };
        let Ok(id) = id.parse::<i64>() else {
            return;
        };
        match state.resolve_journal(id, decision) {
            Ok(message) => window.set_status(message.into()),
            Err(error) => window.set_status(error.to_string().into()),
        }
        self.refresh_journal(window);
    }

    fn refresh_journal(&self, window: &AppWindow) {
        let mut rows: Vec<JournalRow> = match self.state.as_ref().map(|state| state.journal()) {
            Some(Ok(entries)) => entries
                .into_iter()
                .map(|entry| JournalRow {
                    id: entry.id.to_string().into(),
                    text: journal_text(&entry).into(),
                    unresolved: matches!(entry.status.as_str(), "pending" | "verify"),
                })
                .collect(),
            Some(Err(error)) => vec![JournalRow {
                id: String::new().into(),
                text: diskreview_core::localized_format!(
                    "Журнал недоступен: {error}",
                    error = error
                )
                .into(),
                unresolved: false,
            }],
            None => Vec::new(),
        };
        let mut notes = Vec::new();
        if let Some(report) = &self.report {
            notes.extend(report.notes.iter().cloned());
        }
        if let Some(inventory) = &self.inventory {
            notes.extend(inventory.notes.iter().cloned());
        }
        notes.extend(self.maintenance_notes.iter().rev().cloned());
        rows.extend(notes.into_iter().map(|note| JournalRow {
            id: String::new().into(),
            text: note.into(),
            unresolved: false,
        }));
        window.set_journal_rows(model(rows.into_iter()));
    }

    fn candidate(&self, id: usize) -> Option<&Candidate> {
        self.state.as_ref()?;
        let row = self.report.as_ref()?.rows.get(id)?;
        let candidate = row.candidate()?;
        (self.status(row) == Status::Cache).then_some(candidate)
    }

    fn mark_default_plan(&mut self) {
        self.mark_matching(None, true, true);
    }

    fn mark_candidates(&mut self, group: Option<FileGroup>, chosen: bool) {
        self.mark_matching(group, chosen, false);
    }

    fn mark_matching(&mut self, group: Option<FileGroup>, chosen: bool, only_proven: bool) {
        if !chosen && group.is_none() {
            self.marked.clear();
        } else if let Some(report) = &self.report {
            let ids: Vec<_> = report
                .rows
                .iter()
                .enumerate()
                .filter(|(id, row)| {
                    let in_scope = if let Some(group) = group {
                        group == file_group(row)
                    } else if only_proven {
                        scan::preselect_for_cleanup(row.category, row.rule.as_deref())
                    } else {
                        !matches!(row.category, Category::CrashReports | Category::Custom)
                    };
                    in_scope && self.candidate(*id).is_some()
                })
                .map(|(id, _)| id)
                .collect();
            for id in ids {
                if chosen {
                    self.marked.insert(id);
                } else {
                    self.marked.remove(&id);
                }
            }
        }
    }

    fn has_candidates(&self) -> bool {
        self.report
            .as_ref()
            .is_some_and(|report| (0..report.rows.len()).any(|id| self.candidate(id).is_some()))
    }

    fn exact_exclusion(&self, path: &Path) -> Option<&PathBuf> {
        self.exclusions
            .iter()
            .find(|saved| scan::same_location(saved, path))
    }

    fn refresh_plan(&mut self, window: &AppWindow) {
        let marked = std::mem::take(&mut self.marked);
        self.marked = marked
            .into_iter()
            .filter(|&id| self.candidate(id).is_some())
            .collect();
        let mut volumes = BTreeMap::<_, u64>::new();
        let mut categories = BTreeMap::<FileGroup, (usize, u64)>::new();
        let mut total = 0u64;
        let plan = self
            .marked
            .iter()
            .filter_map(|&id| {
                let row = self.report.as_ref()?.rows.get(id)?;
                Some((id, row, self.candidate(id)?))
            })
            .map(|(id, row, entry)| {
                let bytes = volumes.entry(entry.volume()).or_default();
                *bytes = bytes.saturating_add(entry.size());
                total = total.saturating_add(entry.size());
                let (count, bytes) = categories.entry(file_group(row)).or_default();
                *count += 1;
                *bytes = bytes.saturating_add(entry.size());
                PlanRow {
                    id: id as i32,
                    name: display_name(row).into(),
                    path: entry.path().display().to_string().into(),
                    size: size_text(entry.size()).into(),
                }
            })
            .collect::<Vec<_>>();
        let by_volume = volumes
            .iter()
            .map(|(volume, &size)| {
                diskreview_core::localized_format!(
                    "Том {volume} · {}",
                    size_text(size),
                    volume = volume
                )
            })
            .collect::<Vec<_>>()
            .join("   ");
        window.set_marked_count(plan.len() as i32);
        window.set_marked_size(size_text(total).into());
        window.set_plan_categories(model(categories.into_iter().map(
            |(group, (count, bytes))| {
                diskreview_core::localized_format!(
                    "{} · {} · файлов: {count}",
                    group_name(group),
                    size_text(bytes),
                    count = count
                )
                .into()
            },
        )));
        window.set_plan_size(
            diskreview_core::localized_format!(
                "Выбрано: {} · {}
{by_volume}",
                plan.len(),
                size_text(total),
                by_volume = by_volume
            )
            .into(),
        );
        window.set_plan(ModelRc::new(VecModel::from(plan)));
    }

    fn change_exclusion(&mut self, window: &AppWindow, path: &Path, add: bool) -> bool {
        if self.job.is_some() {
            return false;
        }
        let Some(state) = &self.state else {
            window
                .set_status(diskreview_core::i18n::text("Хранилище исключений недоступно.").into());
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
                        diskreview_core::i18n::text("Исключение сохранено.")
                    } else {
                        diskreview_core::i18n::text(
                            "Исключение снято. Запустите очистку снова, чтобы обновить результаты.",
                        )
                    }
                    .into(),
                );
                true
            }
            Err(error) => {
                window.set_status(
                    diskreview_core::localized_format!(
                        "Исключение не обновлено: {error}",
                        error = error
                    )
                    .into(),
                );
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
        self.refresh_plan(window);
        if window.get_section() == 5 {
            return;
        }
        if window.get_section() == 8 {
            self.render_map(window);
        }
        if window.get_section() == 1 {
            self.refresh_cleanup_categories(window);
        }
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
        let mut can_clean = false;
        window.set_result_group(self.result_group.map(group_name).unwrap_or_default().into());
        for (id, row) in rows.iter().enumerate() {
            let kind = self.status(row);
            can_clean |= self.state.is_some() && kind == Status::Cache && row.candidate().is_some();
            if kind == Status::Cache {
                cache = cache.saturating_add(row.size);
            }
            if kind == Status::Protected {
                protected += 1;
            }
            if (filter == 0 || filter == kind_id(kind))
                && (window.get_section() != 1
                    || self
                        .result_group
                        .is_none_or(|group| group == file_group(row)))
                && (query.is_empty()
                    || row.path.to_string_lossy().to_lowercase().contains(&query)
                    || display_name(row).to_lowercase().contains(&query))
            {
                matches.push((id, row, kind));
            }
        }
        if self.report.is_some() {
            window.set_cache_size(size_text(cache).into());
            window.set_protected_count(protected.to_string().into());
        }
        window.set_can_clean(can_clean);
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
            status: file_status(row, kind).into(),
            kind: kind_id(kind),
            marked: self.marked.contains(&id),
            can_choose: window.get_section() == 1
                && self.state.is_some()
                && kind == Status::Cache
                && row.candidate().is_some(),
        })));
        window.set_page_label(if self.report.is_some() {
            diskreview_core::localized_format!(
                "{} / {pages} · строк: {}",
                self.page + 1,
                matches.len(),
                pages = pages
            )
            .into()
        } else {
            SharedString::default()
        });
        window.set_has_previous(self.page > 0);
        window.set_has_next(self.page + 1 < pages);
        self.refresh_detail(window);
    }

    fn refresh_cleanup_categories(&mut self, window: &AppWindow) {
        let mut groups = BTreeMap::<FileGroup, (usize, usize, u64)>::new();
        if let Some(report) = &self.report {
            for (id, row) in report.rows.iter().enumerate() {
                if self.candidate(id).is_some() {
                    let (count, chosen, bytes) = groups.entry(file_group(row)).or_default();
                    *count += 1;
                    *chosen += usize::from(self.marked.contains(&id));
                    *bytes = bytes.saturating_add(row.size);
                }
            }
        }
        self.cleanup_groups = groups.keys().copied().collect();
        window.set_cleanup_categories(model(groups.into_iter().enumerate().map(
            |(id, (group, (count, chosen, bytes)))| {
                CleanupCategoryRow {
                    id: id as i32,
                    name: group_name(group).into(),
                    risk: match group.0 {
                        Category::Custom => 2,
                        Category::CrashReports | Category::Other => 1,
                        _ => 0,
                    },
                    summary: diskreview_core::localized_format!(
                        "Выбрано {chosen} из {count} · всего {}",
                        size_text(bytes),
                        chosen = chosen,
                        count = count
                    )
                    .into(),
                    chosen: count == chosen,
                }
            },
        )));
    }

    fn map_available(&self, window: &AppWindow) -> bool {
        self.job.is_none() && window.get_section() == 8 && window.get_native_profile()
    }

    fn render_map(&self, window: &AppWindow) {
        window.set_map_review(self.map_review.is_some());
        window.set_map_selected(self.map_selected.map_or(-1, |id| id as i32));
        if let Some(review) = &self.map_review {
            let selected = self.map_selected.and_then(|id| review.files.get(id));
            window.set_map_selection(path_text(selected.map(|file| file.path.as_path())));
            window.set_map_personal(selected.is_some_and(|file| file.is_personal()));
            window.set_map_rows(model(review.files.iter().enumerate().map(|(id, file)| {
                MapRow {
                    id: id as i32,
                    title: file.path.display().to_string().into(),
                    folder: false,
                    amount: size_text(file.bytes()).into(),
                }
            })));
            return;
        }
        let Some(tree) = &self.map_tree else { return };
        let Some(folder) = tree.node(self.map_folder) else {
            return;
        };
        let selected = self.map_selected.and_then(|id| tree.node(id));
        if window.get_map_path().is_empty() {
            window.set_map_path(path_text(Some(&folder.path)));
        }
        window.set_map_current(
            format!("{} · {}", folder.path.display(), size_text(folder.bytes)).into(),
        );
        window.set_map_selection(path_text(selected.map(|node| node.path.as_path())));
        window.set_map_up(folder.parent.is_some());
        window.set_map_drill(selected.is_some_and(|node| node.is_dir));
        let pages = folder.children.len().div_ceil(PAGE).max(1);
        window.set_map_prev(self.map_page > 0);
        window.set_map_next(self.map_page + 1 < pages);
        window.set_map_page(if pages > 1 {
            format!("{} / {pages}", self.map_page + 1).into()
        } else {
            "".into()
        });
        window.set_map_rows(model(
            folder
                .children
                .iter()
                .skip(self.map_page * PAGE)
                .take(PAGE)
                .filter_map(|&id| {
                    let node = tree.node(id)?;
                    Some(MapRow {
                        id: id as i32,
                        title: node.name().to_string_lossy().as_ref().into(),
                        folder: node.is_dir,
                        amount: size_text(node.bytes).into(),
                    })
                }),
        ));
        window.set_map_tiles(model(tree.tiles(self.map_folder).into_iter().map(|tile| {
            let node = tile.id.and_then(|id| tree.node(id));
            let name = node.map_or_else(
                || diskreview_core::i18n::text("Остальные файлы").into(),
                |node| node.name().to_string_lossy(),
            );
            MapTile {
                id: tile.id.map_or(-1, |id| id as i32),
                title: format!("{name} · {}", size_text(tile.bytes)).into(),
                left: tile.rect.x as f32,
                top: tile.rect.y as f32,
                w: tile.rect.w as f32,
                h: tile.rect.h as f32,
                folder: node.is_some_and(|node| node.is_dir),
            }
        })));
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
            window.set_can_unprotect(false);
            window.set_can_trash_personal(false);
            return;
        };
        let excluded = scan::is_excluded(&row.path, &self.exclusions);
        window.set_detail_id(self.selected.unwrap() as i32);
        window.set_detail_name(display_name(row).into());
        window.set_detail_path(row.path.to_string_lossy().as_ref().into());
        let status = self.status(row);
        window.set_detail_status(file_status(row, status).into());
        window.set_detail_kind(kind_id(status));
        window.set_detail_reason(
            if excluded {
                diskreview_core::i18n::text("Путь входит в пользовательские исключения.")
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
        window.set_can_protect(
            !excluded
                && self.state.is_some()
                && !matches!(row.status, Status::Moved | Status::Deleted),
        );
        window.set_can_unprotect(self.state.is_some() && self.exact_exclusion(&row.path).is_some());
        window.set_can_trash_personal(self.can_trash_personal(row));
    }
}

fn rgb(color: Color) -> [u8; 3] {
    let components = color.to_argb_u8();
    [components.red, components.green, components.blue]
}

fn show_appearance(window: &AppWindow, appearance: Appearance) {
    if let Some([red, green, blue]) = appearance.accent {
        window.set_accent_choice(Color::from_rgb_u8(red, green, blue));
    }
    if let Some([red, green, blue]) = appearance.background {
        window.set_background_choice(Color::from_rgb_u8(red, green, blue));
    }
    window.set_custom_accent(appearance.accent.is_some());
    window.set_custom_background(appearance.background.is_some());
    window.set_dim_background(appearance.dim);
}

fn kind_id(status: Status) -> i32 {
    match status {
        Status::Cache => 1,
        Status::Protected => 2,
        Status::Skipped => 3,
        Status::Moved => 4,
        Status::Deleted => 6,
        Status::Verify => 5,
    }
}

fn file_status(row: &Row, status: Status) -> &'static str {
    match (status, row.category) {
        (Status::Cache, Category::Custom) => diskreview_core::i18n::text("Совпадает с маской"),
        (Status::Cache, Category::Temporary | Category::CrashReports) => {
            diskreview_core::i18n::text("Можно перенести")
        }
        _ => status.label(),
    }
}

fn model<T: Clone + 'static>(rows: impl Iterator<Item = T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(rows.collect::<Vec<_>>()))
}

fn path_text(path: Option<&Path>) -> SharedString {
    path.map(|path| SharedString::from(path.to_string_lossy().as_ref()))
        .unwrap_or_default()
}

fn file_group(row: &Row) -> FileGroup {
    (row.category, row.source)
}

fn refresh_custom_rules(window: &AppWindow, profile: Option<&State>) {
    let Some(profile) = profile else {
        return;
    };
    match profile.custom_rules() {
        Ok(rules) => {
            window.set_custom_rules(model(rules.iter().map(|rule| crate::CustomRuleRow {
                folder: path_text(Some(rule.folder())),
                masks: rule.masks().into(),
            })))
        }
        Err(error) => window.set_custom_rule_status(error.to_string().into()),
    }
}

fn group_name((category, source): FileGroup) -> String {
    match category {
        Category::WebCache => {
            diskreview_core::localized_format!("Веб-кэш · {source}", source = source)
        }
        Category::CodeCache => {
            diskreview_core::localized_format!("Кэш кода · {source}", source = source)
        }
        Category::Temporary => diskreview_core::i18n::text("Временные файлы").into(),
        Category::ApplicationCache => {
            diskreview_core::localized_format!("Кэш программы · {source}", source = source)
        }
        Category::CrashReports => diskreview_core::i18n::text("Дампы сбоев · Windows").into(),
        Category::Custom => diskreview_core::i18n::text("По своим правилам").into(),
        Category::Other => source.into(),
    }
}

pub(crate) fn raise_window(window: &AppWindow) {
    let _ = window.show();
    use slint::winit_030::{WinitWindowAccessor, winit};
    if window
        .window()
        .with_winit_window(|winit_window| {
            winit_window.set_minimized(false);
            winit_window.focus_window();
            winit_window
                .request_user_attention(Some(winit::window::UserAttentionType::Informational));
        })
        .is_none()
    {
        window.window().set_minimized(false);
    }
    window.set_status(
        diskreview_core::i18n::text("DiskReview уже открыт — показано это окно.").into(),
    );
}

fn journal_text(entry: &JournalEntry) -> String {
    let caption = match entry.status.as_str() {
        "moved" => diskreview_core::i18n::text("В корзине"),
        "deleted" => diskreview_core::i18n::text("Удалён безвозвратно"),
        "restored" => diskreview_core::i18n::text("Восстановлен"),
        "skipped" => diskreview_core::i18n::text("Пропущен"),
        "failed" => diskreview_core::i18n::text("Ошибка"),
        "checked" => diskreview_core::i18n::text("Проверено"),
        "pending" | "verify" => diskreview_core::i18n::text("Проверить"),
        _ => diskreview_core::i18n::text("Запись"),
    };
    let amount = entry
        .permanent_bytes
        .map(|bytes| {
            diskreview_core::localized_format!(" · Без корзины · {bytes} Б", bytes = bytes)
        })
        .unwrap_or_default();
    format!(
        "{caption}{amount} · {} UTC\n{}\n{} · {}",
        entry.when, entry.path, entry.rule, entry.message
    )
}

fn registry_summary(mut heading: String, notes: Vec<String>) -> String {
    for note in notes.into_iter().take(2) {
        heading.push('\n');
        heading.push_str(&note);
    }
    heading
}

fn display_name(row: &Row) -> String {
    let name = row
        .path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(diskreview_core::i18n::text(
            "Имя с нестандартной кодировкой",
        ));
    let hashed =
        |key: &str, length| key.len() == length && key.bytes().all(|b| b.is_ascii_hexdigit());
    if matches!(row.category, Category::WebCache | Category::CodeCache)
        && (hashed(name, 40) || name.split_once('_').is_some_and(|(key, _)| hashed(key, 16)))
    {
        group_name(file_group(row))
    } else {
        name.to_owned()
    }
}

pub(crate) fn size_text(bytes: u64) -> String {
    if bytes < 1024 {
        return diskreview_core::localized_format!("{bytes} Б", bytes = bytes);
    }
    let mut value = bytes as f64 / 1024.;
    for units in [
        diskreview_core::i18n::text("КиБ"),
        diskreview_core::i18n::text("МиБ"),
        diskreview_core::i18n::text("ГиБ"),
        diskreview_core::i18n::text("ТиБ"),
    ] {
        if value < 1024. || units == diskreview_core::i18n::text("ТиБ") {
            return format!("{value:.1} {units}").replace('.', ",");
        }
        value /= 1024.;
    }
    unreachable!()
}

#[cfg(test)]
mod removal_tests {
    use super::*;

    #[test]
    fn confirmation_expires_and_requires_an_additional_path_review_when_needed() {
        let now = Instant::now();
        let mut pending = PendingRemoval {
            work: Box::new(|_, _, _| Event::PlanExpired),
            section: 5,
            expires: now + Duration::from_secs(120),
            paths: vec![PathBuf::from("fixture.tmp")],
            reviewing_paths: false,
        };
        assert!(pending.current_for(5, now));
        assert!(!pending.current_for(8, now));
        assert!(!pending.current_for(5, pending.expires));
        assert_eq!(pending.confirmed_mode(), None);
        pending.reviewing_paths = true;
        assert_eq!(
            pending.confirmed_mode(),
            Some(RemovalMode::PermanentReviewed)
        );
        pending.paths.clear();
        assert_eq!(pending.confirmed_mode(), Some(RemovalMode::Permanent));
    }
}
