//! Only the Windows servicing tools decide which system files can be removed.
use super::{run_after_restore_point, system_dir, system_settings};
use crate::platform;
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use winreg::{HKLM, enums::KEY_READ};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Source {
    Components,
    Downloads,
    Previous,
    SetupBt,
    SetupWs,
    Delivery,
}
impl Source {
    pub const ALL: [Self; 6] = [
        Self::Components,
        Self::Downloads,
        Self::Previous,
        Self::SetupBt,
        Self::SetupWs,
        Self::Delivery,
    ];
    pub fn title(self) -> &'static str {
        match self {
            Self::Components => crate::i18n::text("Хранилище компонентов"),
            Self::Downloads => crate::i18n::text("Загруженные обновления"),
            Self::Previous => crate::i18n::text("Предыдущая Windows"),
            Self::SetupBt => crate::i18n::text("Подготовка обновления ($Windows.~BT)"),
            Self::SetupWs => crate::i18n::text("Файлы установки ($Windows.~WS)"),
            Self::Delivery => crate::i18n::text("Оптимизация доставки"),
        }
    }
    pub fn warning(self) -> &'static str {
        match self {
            Self::Components => crate::i18n::text(
                "DISM удалит заменённые версии компонентов. Возможность отката к этим версиям будет утрачена. Размер хранилища включает используемые файлы.",
            ),
            Self::Previous | Self::SetupBt | Self::SetupWs => crate::i18n::text(
                "В разделе «Временные файлы» Windows проверьте категорию установки. Удаление предыдущей установки лишает возможности отката и может удалить старые личные файлы.",
            ),
            Self::Downloads => crate::i18n::text(
                "Windows покажет файлы обновлений, которые можно освободить. Удалённые загрузки могут понадобиться повторно.",
            ),
            Self::Delivery => crate::i18n::text(
                "Будет очищен только кэш оптимизации доставки. Уже загруженные данные могут понадобиться повторно.",
            ),
        }
    }
    fn path(self, windows: &Path, drive: &Path) -> PathBuf {
        match self{
        Self::Components=>windows.join("WinSxS"),Self::Downloads=>windows.join(r"SoftwareDistribution\Download"),
        Self::Previous=>drive.join("Windows.old"),Self::SetupBt=>drive.join("$Windows.~BT"),Self::SetupWs=>drive.join("$Windows.~WS"),
        Self::Delivery=>windows.join(r"ServiceProfiles\NetworkService\AppData\Local\Microsoft\Windows\DeliveryOptimization\Cache"),
    }
    }
}
#[derive(Debug)]
pub struct Estimate {
    pub source: Source,
    pub bytes: u64,
    pub partial: bool,
    pub present: bool,
}
fn measure(source: Source, root: PathBuf, stop: &AtomicBool) -> io::Result<Estimate> {
    let mut out = Estimate {
        source,
        bytes: 0,
        partial: false,
        present: false,
    };
    match platform::checked_directory(&root) {
        Ok(()) => out.present = true,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
        Err(_) => {
            out.partial = true;
            return Ok(out);
        }
    }
    let mut dirs = vec![root];
    let mut seen = HashSet::new();
    let mut inspected = 0usize;
    while let Some(path) = dirs.pop() {
        if stop.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if platform::checked_directory(&path).is_err() {
            out.partial = true;
            continue;
        }
        let Ok(items) = fs::read_dir(path) else {
            out.partial = true;
            continue;
        };
        for item in items {
            if stop.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            inspected += 1;
            if inspected > 250_000 {
                out.partial = true;
                return Ok(out);
            }
            let Ok(item) = item else {
                out.partial = true;
                continue;
            };
            let Ok(meta) = item.path().symlink_metadata() else {
                out.partial = true;
                continue;
            };
            if platform::special(&meta) {
                continue;
            }
            if meta.is_dir() {
                dirs.push(item.path());
                continue;
            }
            if !meta.is_file() {
                continue;
            }
            match platform::open_file(&item.path()).and_then(|f| {
                let m = f.metadata()?;
                if platform::special(&m) || !m.is_file() {
                    return Err(io::Error::other(crate::i18n::text("Изменился файл")));
                }
                Ok((platform::identity(&f, &m)?, m.len()))
            }) {
                Ok((id, n)) if seen.insert((id.volume, id.entry)) => {
                    out.bytes = out.bytes.saturating_add(n)
                }
                Ok(_) => (),
                Err(_) => out.partial = true,
            }
        }
    }
    Ok(out)
}
pub fn scan(stop: &AtomicBool, mut progress: impl FnMut(&str)) -> io::Result<Vec<Estimate>> {
    let system = system_dir()?;
    let windows = system.parent().ok_or(io::ErrorKind::NotFound)?;
    let drive = windows.ancestors().last().ok_or(io::ErrorKind::NotFound)?;
    Source::ALL
        .into_iter()
        .map(|s| {
            progress(s.title());
            measure(s, s.path(windows, drive), stop)
        })
        .collect()
}
fn servicing_pending() -> io::Result<bool> {
    for path in [
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Component Based Servicing\RebootPending",
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\WindowsUpdate\Auto Update\RebootRequired",
    ] {
        match HKLM.open_subkey_with_flags(path, KEY_READ) {
            Ok(_) => return Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
    }
    let setup = HKLM.open_subkey(r"SYSTEM\Setup")?;
    Ok(setup.get_value::<u32, _>("SystemSetupInProgress")? != 0)
}
const DISM_ARGS: &str = "/Online /Cleanup-Image /StartComponentCleanup /NoRestart";
pub fn apply(source: Source) -> Result<String, String> {
    if source == Source::Components {
        if servicing_pending().map_err(|e| e.to_string())? {
            return Err(crate::i18n::text(
                "Windows ожидает завершения установки или перезагрузки.",
            )
            .into());
        }
        let script = format!(
            "& (Join-Path ([Environment]::SystemDirectory) 'Dism.exe') {DISM_ARGS}\nexit $LASTEXITCODE"
        );
        return match run_after_restore_point(&script)? {
            0 => Ok(crate::i18n::text("DISM завершил очистку.").into()),
            3010 => Ok(crate::i18n::text("DISM завершил очистку. Требуется перезагрузка.").into()),
            code => Err(localized_format!("DISM вернул код {code}.", code = code)),
        };
    }
    if source == Source::Delivery {
        let script = format!(
            "{}\nexit (Invoke-DiskReviewDeliveryCleanup)",
            include_str!("scripts/delivery-cleanup.ps1")
        );
        return match run_after_restore_point(&script)? {
            0 => Ok(crate::i18n::text("Очистка кэша оптимизации доставки завершена.").into()),
            code => Err(localized_format!(
                "Очистка кэша оптимизации доставки вернула код {code}.",
                code = code
            )),
        };
    }
    system_settings("ms-settings:storagesense")
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fixed_paths_and_servicing_arguments() {
        let w = Path::new(r"D:\Windows");
        let d = Path::new(r"D:\");
        assert_eq!(Source::Previous.path(w, d), d.join("Windows.old"));
        assert_eq!(
            Source::Downloads.path(w, d),
            w.join(r"SoftwareDistribution\Download")
        );
        assert_eq!(
            DISM_ARGS.split_whitespace().collect::<Vec<_>>(),
            [
                "/Online",
                "/Cleanup-Image",
                "/StartComponentCleanup",
                "/NoRestart"
            ]
        );
    }
    #[test]
    fn measure_counts_links_once_and_honors_cancel() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("one");
        fs::write(&file, [0u8; 11]).unwrap();
        fs::hard_link(&file, tmp.path().join("two")).unwrap();
        let stop = AtomicBool::new(false);
        assert_eq!(
            measure(Source::Downloads, tmp.path().into(), &stop)
                .unwrap()
                .bytes,
            11
        );
        stop.store(true, Ordering::Relaxed);
        assert_eq!(
            measure(Source::Downloads, tmp.path().into(), &stop)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Interrupted
        );
    }
}
