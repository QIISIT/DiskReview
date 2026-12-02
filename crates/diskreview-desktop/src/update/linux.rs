use super::{MAX_PACKAGE, Package, Prepared};
use flate2::read::GzDecoder;
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const FILES: [&str; 8] = [
    "diskreview",
    "start.sh",
    "install.sh",
    "uninstall.sh",
    "README.txt",
    "INSTALL.md",
    "DiskReview.svg",
    "LICENSE.txt",
];
const ICON_LICENSE: &str = "LICENSE-Lucide.txt";

pub fn tool(name: &str) -> Option<PathBuf> {
    let path = Path::new("/usr/bin").join(name);
    path.is_file().then_some(path)
}

pub fn background(exe: &Path) -> Command {
    Command::new(exe)
}

pub fn package(exe: &Path) -> Option<Package> {
    let folder = exe.parent()?;
    if exe.file_name()?.to_str()? != "diskreview" || !folder.join("start.sh").is_file() {
        return None;
    }
    if folder.join(".diskreview-install").is_file() {
        let expected = directories::BaseDirs::new()?.data_dir().join("DiskReview");
        return (expected.canonicalize().ok()?.as_path() == folder).then_some(Package::Installed);
    }
    folder.join(ICON_LICENSE).is_file().then_some(Package::Tar)
}

pub fn prepare(archive: &Path, _: Package) -> io::Result<PathBuf> {
    let folder = archive.with_file_name("package");
    fs::create_dir(&folder)?;
    let mut tar = tar::Archive::new(GzDecoder::new(File::open(archive)?));
    let mut remaining = MAX_PACKAGE;
    for entry in tar.entries()? {
        let mut entry = entry?;
        let raw = entry.path()?;
        let Some(name) = raw
            .strip_prefix("DiskReview")
            .ok()
            .and_then(Path::to_str)
            .filter(|name| FILES.contains(name) || *name == ICON_LICENSE)
        else {
            return Err(io::Error::other(diskreview_core::i18n::text(
                "в архиве есть неожиданный файл",
            )));
        };
        if !entry.header().entry_type().is_file() || entry.size() > remaining {
            return Err(io::Error::other(diskreview_core::i18n::text(
                "неверный тип или размер файла в архиве",
            )));
        }
        let path = folder.join(name);
        let mode = if name == "diskreview" || name.ends_with(".sh") {
            0o755
        } else {
            0o644
        };
        let mut file = File::options().write(true).create_new(true).open(&path)?;
        let size = io::copy(&mut entry, &mut file)?;
        if size != entry.size() {
            return Err(io::Error::other(diskreview_core::i18n::text(
                "неполный файл в архиве",
            )));
        }
        remaining -= size;
        file.set_permissions(fs::Permissions::from_mode(mode))?;
    }
    if FILES
        .into_iter()
        .chain([ICON_LICENSE])
        .any(|name| !folder.join(name).is_file())
    {
        return Err(io::Error::other(diskreview_core::i18n::text(
            "отсутствуют обязательные файлы",
        )));
    }
    Ok(folder.join("install.sh"))
}

pub fn apply(prepared: Prepared, restart: bool) -> io::Result<()> {
    let mut install = Command::new("/bin/sh");
    install
        .arg(&prepared.payload)
        .args(["--no-deps", "--expect-sha256"])
        .arg(&prepared.original_digest);
    if matches!(prepared.target.package, Package::Tar) {
        install
            .arg("--portable-update")
            .arg(prepared.target.exe.parent().unwrap());
    }
    let result = install.output()?;
    if !result.status.success() {
        return Err(io::Error::other(String::from_utf8_lossy(&result.stderr)));
    }
    drop(prepared.dir);
    super::save_notice(&prepared.target.exe, "ok");
    if restart {
        Command::new(&prepared.target.exe).spawn()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};

    #[test]
    fn stages_regular_package_files_and_refuses_an_archive_symlink() {
        let stage = tempfile::tempdir().unwrap();
        let complete = stage.path().join("complete");
        fs::create_dir(&complete).unwrap();
        let archive = complete.join("download");
        let mut tar = tar::Builder::new(GzEncoder::new(
            File::create(&archive).unwrap(),
            Compression::fast(),
        ));
        for name in FILES.into_iter().chain([ICON_LICENSE]) {
            let mut header = tar::Header::new_gnu();
            header.set_mode(0o644);
            header.set_size(7);
            tar.append_data(&mut header, format!("DiskReview/{name}"), &b"fixture"[..])
                .unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap();
        let staged = prepare(&archive, Package::Installed).unwrap();
        assert_eq!(fs::read(&staged).unwrap(), b"fixture");
        assert_eq!(
            fs::metadata(staged).unwrap().permissions().mode() & 0o777,
            0o755
        );

        let invalid = stage.path().join("invalid");
        fs::create_dir(&invalid).unwrap();
        let archive = invalid.join("download");
        let mut tar = tar::Builder::new(GzEncoder::new(
            File::create(&archive).unwrap(),
            Compression::fast(),
        ));
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        tar.append_link(&mut header, "DiskReview/install.sh", "../unexpected")
            .unwrap();
        tar.into_inner().unwrap().finish().unwrap();
        assert!(prepare(&archive, Package::Tar).is_err());
        assert!(!invalid.join("package/install.sh").exists());
    }
}
