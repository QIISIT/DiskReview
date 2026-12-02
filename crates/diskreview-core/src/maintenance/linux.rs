use super::{ServiceInfo, ServiceList};
use std::collections::BTreeMap;
use std::process::Command;

pub fn services() -> Result<ServiceList, String> {
    let files = systemctl("list-unit-files");
    let units = systemctl("list-units");
    if let (Err(files), Err(units)) = (&files, &units) {
        return Err(localized_format!(
            "Не удалось прочитать службы systemd. {files} {units}",
            files = files,
            units = units
        ));
    }
    let notice = match (&files, &units) {
        (_, Err(_)) => Some(crate::i18n::text(
            "systemd не сообщил о состоянии запущенных служб. Показаны установленные службы.",
        )),
        (Err(_), _) => Some(crate::i18n::text(
            "Не удалось прочитать режим запуска. Показано текущее состояние служб.",
        )),
        _ => None,
    };
    Ok(ServiceList {
        rows: parse_services(
            files.as_deref().unwrap_or_default(),
            units.as_deref().unwrap_or_default(),
        ),
        notice: notice.map(str::to_owned),
        management_warning: None,
    })
}

fn systemctl(action: &str) -> Result<String, String> {
    let mut command = Command::new("systemctl");
    command
        .args([
            action,
            "--system",
            "--type=service",
            "--no-pager",
            "--no-legend",
            "--plain",
            "--full",
        ])
        .env("LC_ALL", "C")
        .env("SYSTEMD_COLORS", "0")
        .env_remove("SYSTEMD_BUS_ADDRESS");
    if action == "list-units" {
        command.arg("--all");
    }
    let output = command.output().map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn parse_services(files: &str, units: &str) -> Vec<ServiceInfo> {
    let mut rows = BTreeMap::new();
    let new = |key: &str| ServiceInfo {
        name: key.to_owned(),
        key: key.to_owned(),
        status: crate::i18n::text("Состояние неизвестно"),
        startup: crate::i18n::text("Режим неизвестен"),
        changeable: None,
        can_apply: false,
        saved: None,
    };
    for line in files.lines() {
        let mut fields = line.split_whitespace();
        if let (Some(key), Some(mode)) = (fields.next(), fields.next())
            && key.ends_with(".service")
        {
            let mut row = new(key);
            row.startup = match mode {
                "enabled" | "enabled-runtime" => crate::i18n::text("Автозапуск"),
                "disabled" => crate::i18n::text("Автозапуск выключен"),
                "static" | "indirect" | "generated" | "transient" => {
                    crate::i18n::text("Запуск по зависимости")
                }
                "masked" | "masked-runtime" => crate::i18n::text("Заблокирован"),
                "alias" => crate::i18n::text("Псевдоним"),
                _ => crate::i18n::text("Режим неизвестен"),
            };
            rows.insert(key, row);
        }
    }
    for line in units.lines() {
        let mut fields = line.split_whitespace();
        if let (Some(key), Some(load), Some(state), Some(_)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
            && key.ends_with(".service")
            && load != "not-found"
        {
            let row = rows.entry(key).or_insert_with(|| new(key));
            row.status = match state {
                "active" | "reloading" => crate::i18n::text("Активна"),
                "inactive" => crate::i18n::text("Остановлена"),
                "failed" => crate::i18n::text("Ошибка"),
                "activating" => crate::i18n::text("Запускается"),
                "deactivating" => crate::i18n::text("Останавливается"),
                _ => crate::i18n::text("Состояние неизвестно"),
            };
            let description = fields.collect::<Vec<_>>().join(" ");
            if !description.is_empty() {
                row.name = description;
            }
        }
    }
    rows.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_stopped_and_installed_but_unloaded_services() {
        let rows = parse_services(
            "backup.service disabled disabled\nprint.service enabled enabled",
            "print.service loaded inactive dead Print Spooler\nmissing.service not-found inactive dead Missing",
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].key, "backup.service");
        assert_eq!(rows[0].startup, "Автозапуск выключен");
        assert_eq!(rows[1].name, "Print Spooler");
        assert_eq!(rows[1].status, "Остановлена");
    }
}
