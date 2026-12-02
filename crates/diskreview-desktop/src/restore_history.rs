//! Route a selected, enumerated backup to its original guarded restore API.
use diskreview_core::{install_monitor, privacy, registry_cleanup, registry_editor};
use std::path::PathBuf;

#[derive(Clone)]
pub(super) enum Backup {
    Registry(PathBuf),
    Privacy(PathBuf),
    Installation(PathBuf),
    Edit(registry_editor::Backup),
}
impl Backup {
    pub(super) fn label(&self) -> String {
        let (kind, path) = match self {
            Self::Registry(p) => ("Реестр", p),
            Self::Privacy(p) => ("Следы активности", p),
            Self::Installation(p) => ("Наблюдение установки", p),
            Self::Edit(edit) => {
                return format!(
                    "{} · {}",
                    diskreview_core::i18n::text("Редактор реестра"),
                    edit.label
                );
            }
        };
        format!("{} · {}", diskreview_core::i18n::text(kind), path.display())
    }
    pub(super) fn restore(self) -> Result<String, String> {
        match self {
            Self::Registry(path) => {
                let report = registry_cleanup::restore(&path)?;
                Ok(format!(
                    "{} · {} / {}\n{}",
                    diskreview_core::i18n::text("Восстановлено"),
                    report.restored,
                    report.restored + report.skipped,
                    report.notes.join("\n")
                ))
            }
            Self::Privacy(path) => Ok(format!(
                "{} · {}",
                diskreview_core::i18n::text("Восстановлено"),
                privacy::restore(&path)?
            )),
            Self::Installation(path) => install_monitor::restore(&path),
            Self::Edit(edit) => {
                registry_editor::undo(&edit)?;
                Ok(diskreview_core::i18n::text("Восстановлено").into())
            }
        }
    }
}
pub(super) fn list() -> (Vec<Backup>, Vec<String>) {
    fn append<T>(
        rows: &mut Vec<Backup>,
        notes: &mut Vec<String>,
        result: Result<Vec<T>, String>,
        map: impl Fn(T) -> Backup,
    ) {
        match result {
            Ok(list) => rows.extend(list.into_iter().map(map)),
            Err(error) => notes.push(error),
        }
    }
    let mut rows = Vec::new();
    let mut notes = Vec::new();
    append(
        &mut rows,
        &mut notes,
        registry_cleanup::backups(),
        Backup::Registry,
    );
    append(&mut rows, &mut notes, privacy::backups(), Backup::Privacy);
    append(
        &mut rows,
        &mut notes,
        install_monitor::backups(),
        Backup::Installation,
    );
    append(
        &mut rows,
        &mut notes,
        registry_editor::backups(),
        Backup::Edit,
    );
    (rows, notes)
}
