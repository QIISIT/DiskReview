use super::msi;
use crate::inventory::MsiProduct;
use crate::maintenance::{Component, Leftover, LeftoverReport};
use crate::platform;
use crate::registry_cleanup::windows::program_roots;
use directories::BaseDirs;
use std::io;
use std::path::{Component as PathPart, Path, PathBuf};
use windows_sys::Win32::System::Registry::HKEY;
use winreg::{RegKey, enums::*};

const UNINSTALL: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
const APP_PATHS: &str = r"Software\Microsoft\Windows\CurrentVersion\App Paths";

#[derive(Clone, Copy)]
enum Hive {
    User,
    Machine,
}

impl Hive {
    fn raw(self) -> HKEY {
        match self {
            Self::User => HKEY_CURRENT_USER,
            Self::Machine => HKEY_LOCAL_MACHINE,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::User => "HKCU",
            Self::Machine => "HKLM",
        }
    }
}

struct RegistryLocation {
    hive: Hive,
    view: u32,
    path: String,
    expected: Option<(String, String)>,
}

impl RegistryLocation {
    fn open(&self) -> io::Result<RegKey> {
        let hive = RegKey::predef(self.hive.raw());
        let mut key = None;
        for part in self.path.split('\\') {
            let candidate = key
                .as_ref()
                .unwrap_or(&hive)
                .open_subkey_with_options_flags(part, REG_OPTION_OPEN_LINK, KEY_READ | self.view)?;
            match candidate.get_raw_value("SymbolicLinkValue") {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
                _ => {
                    return Err(io::Error::other(crate::i18n::text(
                        "В пути реестра обнаружено перенаправление.",
                    )));
                }
            }
            key = Some(candidate);
        }
        key.ok_or_else(|| io::Error::other(crate::i18n::text("Раздел реестра недоступен.")))
    }

    fn item(&self) -> io::Result<Option<Leftover>> {
        match self.open() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
            Ok(key) => {
                if self.expected.as_ref().is_some_and(|(name, original)| {
                    key.get_value::<String, _>(name)
                        .map_or(true, |current| !current.eq_ignore_ascii_case(original))
                }) {
                    return Ok(None);
                }
                let view = if self.view == KEY_WOW64_32KEY {
                    crate::i18n::text("32 бита")
                } else {
                    crate::i18n::text("64 бита")
                };
                Ok(Some(Leftover::Registry(format!(
                    "{}\\{} ({view})",
                    self.hive.label(),
                    self.path
                ))))
            }
        }
    }
}

pub(super) struct ReviewPlan {
    name: String,
    folders: Vec<(PathBuf, platform::Identity)>,
    registry: Vec<RegistryLocation>,
    notes: Vec<String>,
}

impl ReviewPlan {
    fn new(name: &str) -> Self {
        Self {
            name: name.into(),
            folders: Vec::new(),
            registry: Vec::new(),
            notes: Vec::new(),
        }
    }

    pub(super) fn msi(product: &MsiProduct) -> Self {
        let mut plan = Self::new(&product.name);
        if !msi::valid_product(&product.code, &product.name) {
            return plan;
        }
        let roots = program_roots();
        for hive in [Hive::User, Hive::Machine] {
            for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
                let mut uninstall = RegistryLocation {
                    hive,
                    view,
                    path: format!("{UNINSTALL}\\{}", product.code),
                    expected: None,
                };
                let Ok(key) = uninstall.open() else {
                    continue;
                };
                if key.get_value::<u32, _>("WindowsInstaller").ok() != Some(1) {
                    continue;
                }
                let Ok(name) = key.get_value::<String, _>("DisplayName") else {
                    continue;
                };
                if !name.eq_ignore_ascii_case(&product.name) {
                    continue;
                }
                if let Ok(location) = key.get_value::<String, _>("InstallLocation") {
                    let folder = PathBuf::from(super::expand(&location));
                    if eligible_directory(&folder, &roots) {
                        plan.remember_folder(folder);
                    }
                }
                uninstall.expected = Some(("DisplayName".into(), name));
                plan.registry.push(uninstall);
            }
        }
        // Recover a product's folder only when MSI confirms the executable is
        // a component of this exact package.
        if plan.folders.is_empty()
            && msi::package_image(product)
            && let Some(folder) = product
                .image
                .parent()
                .filter(|folder| eligible_directory(folder, &roots))
        {
            plan.remember_folder(folder.to_owned());
        }
        if plan.folders.is_empty() {
            plan.notes.push(
                crate::i18n::text("Установщик не предоставил проверяемую папку программы.").into(),
            );
        } else if let Some(name) = product.image.file_name().and_then(|name| name.to_str())
            && safe_component(name)
            && plan
                .folders
                .iter()
                .any(|(folder, _)| platform::contains(folder, &product.image))
        {
            for hive in [Hive::User, Hive::Machine] {
                for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
                    let mut entry = RegistryLocation {
                        hive,
                        view,
                        path: format!("{APP_PATHS}\\{name}"),
                        expected: None,
                    };
                    if let Ok(key) = entry.open()
                        && let Ok(path) = key.get_value::<String, _>("")
                        && crate::scan::same_location(
                            Path::new(&super::expand(&path)),
                            &product.image,
                        )
                    {
                        entry.expected = Some((String::new(), path));
                        plan.registry.push(entry);
                    }
                }
            }
        }
        plan
    }

    pub(super) fn component(component: Component) -> Self {
        let mut plan = Self::new(component.label());
        if let Some(base) = BaseDirs::new() {
            let local = base.data_local_dir();
            let path = match component {
                Component::OneDrive => local.join("Microsoft/OneDrive"),
                Component::Cortana => local.join("Packages/Microsoft.549981C3F5F10_8wekyb3d8bbwe"),
                Component::Solitaire => {
                    local.join("Packages/Microsoft.MicrosoftSolitaireCollection_8wekyb3d8bbwe")
                }
            };
            if eligible_directory(&path, &[local.to_owned()]) {
                plan.remember_folder(path);
            }
        }
        if matches!(component, Component::OneDrive) {
            plan.registry.push(RegistryLocation {
                hive: Hive::User,
                view: KEY_WOW64_64KEY,
                path: r"Software\Microsoft\OneDrive".into(),
                expected: None,
            });
        }
        plan
    }

    fn remember_folder(&mut self, path: PathBuf) {
        if !self
            .folders
            .iter()
            .any(|(known, _)| crate::scan::same_location(known, &path))
            && let Ok(identity) = platform::directory_identity(&path)
        {
            self.folders.push((path, identity));
        }
    }

    pub(super) fn collect(mut self) -> LeftoverReport {
        let mut entries = Vec::new();
        for (folder, original) in self.folders {
            match platform::checked_directory(&folder)
                .and_then(|()| platform::directory_identity(&folder))
            {
                Ok(current)
                    if original.volume == current.volume && original.entry == current.entry =>
                {
                    // Installers may keep an empty installation directory. Listing
                    // this directory does not imply that its contents are disposable.
                    entries.push(Leftover::Folder(folder));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Ok(_) | Err(_) => self.notes.push(localized_format!(
                    "Не удалось проверить папку «{}».",
                    folder.display()
                )),
            }
        }
        for entry in self.registry {
            match entry.item() {
                Ok(Some(item)) => entries.push(item),
                Ok(None) => {}
                Err(_) => self.notes.push(localized_format!(
                    "Не удалось проверить раздел «{}\\{}».",
                    entry.hive.label(),
                    entry.path
                )),
            }
        }
        LeftoverReport {
            name: self.name,
            entries,
            notes: self.notes,
        }
    }
}

fn safe_component(name: &str) -> bool {
    !name.is_empty()
        && name.trim() == name
        && !name.ends_with('.')
        && !name
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '\\' | '/' | ':' | '~'))
}

fn eligible_directory(path: &Path, roots: &[PathBuf]) -> bool {
    if !platform::valid_path(path)
        || platform::checked_directory(path).is_err()
        || crate::scan::is_excluded(path, &platform::personal_directories())
    {
        return false;
    }
    roots.iter().any(|root| {
        !crate::scan::same_location(root, path) && platform::contains(root, path)
            && path.components().skip(root.components().count()).all(|part| {
                matches!(part, PathPart::Normal(name) if name.to_str().is_some_and(|text|
                    safe_component(text) && !["Common Files", "WindowsApps", "ModifiableWindowsApps"].iter().any(|value| text.eq_ignore_ascii_case(value))
                ))
            })
    })
}

pub(super) fn open_folder(path: &Path) -> io::Result<()> {
    platform::checked_directory(path)?;
    crate::inventory::open_location(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_registry_entry_that_now_points_elsewhere_is_not_reported() {
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let address = format!(
            r"Software\DiskReview.LeftoversTest.{}.{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let (key, _) = hkcu
            .create_subkey_with_flags(&address, KEY_WRITE | KEY_READ | KEY_WOW64_64KEY)
            .unwrap();
        struct Scratch(RegKey, String);
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = self.0.delete_subkey_all(&self.1);
            }
        }
        let _scratch = Scratch(hkcu, address.clone());
        key.set_value("DisplayName", &"Demo").unwrap();
        let candidate = RegistryLocation {
            hive: Hive::User,
            view: KEY_WOW64_64KEY,
            path: address,
            expected: Some(("DisplayName".into(), "Demo".into())),
        };
        assert!(matches!(
            candidate.item().unwrap(),
            Some(Leftover::Registry(_))
        ));
        key.set_value("DisplayName", &"Other product").unwrap();
        assert!(candidate.item().unwrap().is_none());
        assert_eq!(
            key.get_value::<String, _>("DisplayName").unwrap(),
            "Other product"
        );
    }

    #[test]
    fn review_checks_only_captured_subfolders_and_never_modifies_files() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        let installed = root.join("Demo Product");
        let shared = root.join("Common Files");
        let unrelated = root.join("Similar Product");
        let replaced = root.join("Replaced");
        for path in [&installed, &shared, &unrelated, &replaced] {
            std::fs::create_dir(path).unwrap();
        }
        let file = installed.join("settings.ini");
        std::fs::write(&file, b"settings").unwrap();

        let roots = [root.to_path_buf()];
        assert!(!eligible_directory(root, &roots));
        assert!(!eligible_directory(&shared, &roots));
        assert!(eligible_directory(&installed, &roots));
        let mut plan = ReviewPlan::new("Demo Product");
        plan.remember_folder(installed.clone());
        plan.remember_folder(installed.clone());
        plan.remember_folder(root.join("Removed"));
        plan.remember_folder(replaced.clone());
        std::fs::rename(&replaced, root.join("Original")).unwrap();
        std::fs::create_dir(&replaced).unwrap();
        let report = plan.collect();
        assert_eq!(report.entries, [Leftover::Folder(installed)]);
        assert_eq!(std::fs::read(file).unwrap(), b"settings");
        assert!(unrelated.is_dir());
    }
}
