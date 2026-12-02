use semver::Version;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod platform;
#[cfg(target_os = "windows")]
#[path = "windows.rs"]
mod platform;

pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
const REPOSITORY: &str = "QIISIT/DiskReview";
const MAX_PACKAGE: u64 = 96 * 1024 * 1024;

#[derive(Clone, Copy)]
pub enum Package {
    #[cfg(target_os = "windows")]
    Setup,
    #[cfg(target_os = "windows")]
    Zip,
    #[cfg(target_os = "linux")]
    Installed,
    #[cfg(target_os = "linux")]
    Tar,
}

impl Package {
    fn suffix(self) -> &'static str {
        match self {
            #[cfg(target_os = "windows")]
            Self::Setup => "Windows-x64-Setup.exe",
            #[cfg(target_os = "windows")]
            Self::Zip => "Windows-x64-portable.zip",
            #[cfg(target_os = "linux")]
            Self::Installed | Self::Tar => "Linux-x64-portable.tar.gz",
        }
    }
}

#[derive(Clone)]
pub struct Target {
    exe: PathBuf,
    package: Package,
}

#[derive(Clone)]
pub struct Release {
    pub version: Version,
    asset: Option<Download>,
}

impl Release {
    pub fn installable(&self) -> bool {
        self.asset.is_some()
    }
}

#[derive(Clone)]
struct Download {
    url: String,
    size: u64,
    digest: String,
}

#[derive(Deserialize)]
struct Published {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    browser_download_url: String,
    digest: Option<String>,
}

pub struct Prepared {
    dir: TempDir,
    payload: PathBuf,
    target: Target,
    original_digest: String,
    #[cfg(target_os = "windows")]
    digest: String,
}

#[cfg(target_os = "windows")]
const RELEASES_PAGE: &str = "https://github.com/QIISIT/DiskReview/releases/latest";

pub fn disabled_message() -> &'static str {
    diskreview_core::i18n::text(
        "Обновления Windows в приложении отключены. В этой сборке нет доверенного отпечатка издателя. Загрузите выпуск вручную с GitHub.",
    )
}

pub fn publisher_disabled() -> bool {
    #[cfg(target_os = "windows")]
    return platform::publisher_disabled();
    #[cfg(not(target_os = "windows"))]
    false
}

pub fn open_releases() -> io::Result<()> {
    #[cfg(target_os = "windows")]
    return platform::open_releases();
    #[cfg(not(target_os = "windows"))]
    Err(io::ErrorKind::Unsupported.into())
}

pub fn target() -> Option<Target> {
    if !cfg!(target_arch = "x86_64") || publisher_disabled() {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let package = platform::package(&exe)?;
    Some(Target { exe, package })
}

pub fn check(target: Option<&Target>) -> Result<Option<Release>, String> {
    let out = curl(20, 512 * 1024)?
        .args(["--header", "Accept: application/vnd.github+json"])
        .arg(format!(
            "https://api.github.com/repos/{REPOSITORY}/releases/latest"
        ))
        .output()
        .map_err(|error| {
            diskreview_core::localized_format!(
                "Не удалось связаться с GitHub. {error}",
                error = error
            )
        })?;
    if !out.status.success() {
        return Err(
            diskreview_core::i18n::text("GitHub недоступен. Повторите проверку позже.").into(),
        );
    }
    let current = Version::parse(CURRENT).expect("package version");
    parse_release(&out.stdout, &current, target.map(|target| target.package))
}

fn parse_release(
    payload: &[u8],
    current: &Version,
    package: Option<Package>,
) -> Result<Option<Release>, String> {
    let published: Published = serde_json::from_slice(payload)
        .map_err(|_| diskreview_core::i18n::text("GitHub вернул неверные данные о релизе."))?;
    let version = published
        .tag_name
        .strip_prefix('v')
        .and_then(|value| Version::parse(value).ok())
        .filter(|version| {
            version.pre.is_empty()
                && version.build.is_empty()
                && published.tag_name == format!("v{version}")
                && !published.prerelease
                && !published.draft
        })
        .ok_or(diskreview_core::i18n::text(
            "GitHub не вернул стабильный выпуск DiskReview.",
        ))?;
    if version <= *current {
        return Ok(None);
    }
    let asset = package.and_then(|kind| {
        let name = format!("DiskReview-{version}-{}", kind.suffix());
        let url = format!(
            "https://github.com/{REPOSITORY}/releases/download/{}/{name}",
            published.tag_name
        );
        let mut matches = published
            .assets
            .into_iter()
            .filter(|asset| asset.name == name);
        let file = matches.next()?;
        if matches.next().is_some()
            || file.browser_download_url != url
            || !(1..=MAX_PACKAGE).contains(&file.size)
        {
            return None;
        }
        let digest = file.digest?.strip_prefix("sha256:")?.to_string();
        if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        Some(Download {
            url,
            size: file.size,
            digest,
        })
    });
    Ok(Some(Release { version, asset }))
}

fn curl(seconds: u32, max_bytes: u64) -> Result<Command, String> {
    let executable =
        platform::tool("curl").ok_or(diskreview_core::i18n::text("Для обновлений нужен curl."))?;
    let mut command = platform::background(&executable);
    command
        .args([
            "-q",
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--max-redirs",
            "5",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "10",
            "--max-time",
        ])
        .arg(seconds.to_string())
        .arg("--max-filesize")
        .arg(max_bytes.to_string())
        .arg("--user-agent")
        .arg(format!("DiskReview/{CURRENT}"));
    Ok(command)
}

pub fn download(target: Target, release: Release) -> Result<Prepared, String> {
    if publisher_disabled() {
        return Err(disabled_message().into());
    }
    let asset = release.asset.ok_or(diskreview_core::i18n::text(
        "Для этой установки нет подходящего выпуска.",
    ))?;
    let original_digest = sha256(&target.exe).map_err(|error| {
        diskreview_core::localized_format!(
            "Не удалось прочитать текущую версию. {error}",
            error = error
        )
    })?;
    let dir = tempfile::Builder::new()
        .prefix("diskreview-update-")
        .tempdir()
        .map_err(|error| {
            diskreview_core::localized_format!(
                "Не удалось подготовить временную папку. {error}",
                error = error
            )
        })?;
    let archive = dir.path().join("download");
    let out = curl(120, asset.size)?
        .arg("--output")
        .arg(&archive)
        .arg(&asset.url)
        .output()
        .map_err(|error| {
            diskreview_core::localized_format!(
                "Не удалось скачать обновление. {error}",
                error = error
            )
        })?;
    if !out.status.success() {
        return Err(diskreview_core::i18n::text("Не удалось скачать обновление с GitHub.").into());
    }
    if fs::metadata(&archive).map(|meta| meta.len()).ok() != Some(asset.size)
        || !sha256(&archive).is_ok_and(|digest| digest.eq_ignore_ascii_case(&asset.digest))
    {
        return Err(diskreview_core::i18n::text(
            "Контрольная сумма или размер файла не совпали. Обновление отменено.",
        )
        .into());
    }
    let payload = platform::prepare(&archive, target.package).map_err(|error| {
        diskreview_core::localized_format!(
            "Не удалось прочитать пакет DiskReview. {error}",
            error = error
        )
    })?;
    #[cfg(target_os = "windows")]
    let digest = sha256(&payload).map_err(|error| {
        diskreview_core::localized_format!("Ошибка чтения пакета. {error}", error = error)
    })?;
    #[cfg(target_os = "windows")]
    platform::verify_publisher(&payload).map_err(|error| error.to_string())?;
    Ok(Prepared {
        dir,
        payload,
        target,
        original_digest,
        #[cfg(target_os = "windows")]
        digest,
    })
}

fn sha256(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn notice_file(executable: &Path) -> PathBuf {
    executable.with_file_name(".diskreview-update-result")
}

pub fn take_notice() -> Option<&'static str> {
    let executable = std::env::current_exe().ok()?;
    let path = notice_file(&executable);
    let metadata = fs::symlink_metadata(&path).ok()?;
    if !metadata.is_file() || metadata.len() > 8 {
        return None;
    }
    let notice = match fs::read_to_string(&path).ok()?.as_str() {
        "ok" => diskreview_core::i18n::text("DiskReview успешно обновлён."),
        "restored" => diskreview_core::i18n::text(
            "Установка обновления завершилась с ошибкой. Предыдущая версия восстановлена.",
        ),
        "failed" => diskreview_core::i18n::text(
            "Не удалось установить обновление DiskReview. Повторите проверку в настройках.",
        ),
        _ => return None,
    };
    let _ = fs::remove_file(path);
    Some(notice)
}

fn save_notice(executable: &Path, message: &str) {
    use std::io::Write as _;
    if let Some(folder) = executable.parent()
        && let Ok(mut file) = tempfile::NamedTempFile::new_in(folder)
        && file.write_all(message.as_bytes()).is_ok()
    {
        let _ = file.persist(notice_file(executable));
    }
}

pub fn finish(prepared: Prepared, restart: bool) {
    let executable = prepared.target.exe.clone();
    if let Err(error) = platform::apply(prepared, restart) {
        eprintln!("DiskReview: {error}");
        save_notice(&executable, "failed");
        if restart {
            let _ = Command::new(executable).spawn();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_numeric_versions_and_requires_github_asset_digest() {
        #[cfg(target_os = "linux")]
        let package = Package::Installed;
        #[cfg(target_os = "windows")]
        let package = Package::Setup;
        let name = format!("DiskReview-0.1.10-{}", package.suffix());
        let url = format!("https://github.com/{REPOSITORY}/releases/download/v0.1.10/{name}");
        let current = Version::parse("0.1.9").unwrap();
        let mut release = serde_json::json!({
            "tag_name": "v0.1.10", "draft": false, "prerelease": false,
            "assets": [{"name": name, "size": 42, "browser_download_url": url,
                        "digest": format!("sha256:{}", "a".repeat(64))}]
        });
        let parse = |value: &serde_json::Value| {
            parse_release(value.to_string().as_bytes(), &current, Some(package))
        };
        assert!(parse(&release).unwrap().unwrap().installable());
        release["assets"][0]["browser_download_url"] = "https://example.org/update".into();
        assert!(!parse(&release).unwrap().unwrap().installable());
        release["tag_name"] = "v0.1.2".into();
        assert!(parse(&release).unwrap().is_none());
        release["tag_name"] = "v0.2.0-rc.1".into();
        assert!(parse(&release).is_err());
    }
}
