use serde::Deserialize;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

const SIMPLE_HEADER: u64 = 0xfcfb6d1ba7725c30;
const SIMPLE_FOOTER: u64 = 0xf4fa6f45970d41d8;
const SIMPLE_VERSION: u32 = 5;
pub(crate) const SIMPLE_RECORD_LEN: u64 = 24;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    schema: u32,
    cache: Vec<Rule>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Rule {
    pub id: String,
    pub version: u32,
    systems: Vec<String>,
    source: String,
    format: String,
    pub min_age_days: u64,
    pub reason: String,
}

pub(crate) fn current() -> Option<Rule> {
    load_rule(include_str!("../rules/cache.toml"))
}

pub(crate) fn load_rule(toml_text: &str) -> Option<Rule> {
    let catalog: Catalog = toml::from_str(toml_text).ok()?;
    let [rule] = <[Rule; 1]>::try_from(catalog.cache).ok()?;
    (catalog.schema == 1
        && rule.id == "chromium-simple-entry"
        && rule.version == 1
        && rule.systems.iter().any(|os| os == std::env::consts::OS)
        && rule.source == "chromium"
        && rule.format == "chromium-simple-v5"
        && (1..=3650).contains(&rule.min_age_days)
        && !rule.reason.trim().is_empty())
    .then_some(rule)
}

pub(crate) fn personal_extension(ext: &str) -> bool {
    matches!(
        ext,
        "jpg"
            | "jpeg"
            | "heic"
            | "heif"
            | "avif"
            | "raw"
            | "dng"
            | "cr2"
            | "cr3"
            | "nef"
            | "arw"
            | "xmp"
            | "gif"
            | "png"
            | "tiff"
            | "tif"
            | "webp"
            | "bmp"
            | "svg"
            | "mp4"
            | "mov"
            | "mkv"
            | "webm"
            | "wav"
            | "mp3"
            | "flac"
            | "ogg"
            | "pdf"
            | "doc"
            | "docx"
            | "xls"
            | "xlsx"
            | "ppt"
            | "pptx"
            | "odt"
            | "ods"
            | "odp"
            | "zip"
            | "7z"
            | "rar"
            | "tar"
            | "gz"
            | "txt"
            | "md"
            | "psd"
            | "blend"
            | "kra"
            | "sqlite"
            | "sqlite3"
            | "kdbx"
            | "mbox"
            | "pst"
            | "eml"
    )
}

pub(crate) fn personal_signature(data: &[u8]) -> bool {
    let prefixes: &[&[u8]] = &[
        b"\xff\xd8\xff",
        b"\x89PNG\r\n\x1a\n",
        b"GIF87a",
        b"GIF89a",
        b"II*\0",
        b"MM\0*",
        b"%PDF-",
        b"PK\x03\x04",
        b"PK\x05\x06",
        b"PK\x07\x08",
        b"7z\xbc\xaf'\x1c",
        b"Rar!",
        b"\x1aE\xdf\xa3",
        b"fLaC",
        b"ID3",
        b"OggS",
        b"SQLite format 3\0",
    ];
    prefixes.iter().any(|prefix| data.starts_with(prefix))
        || matches!(data.get(4..8), Some(b"ftyp" | b"moov" | b"mdat"))
        || (data.starts_with(b"RIFF")
            && matches!(data.get(8..12), Some(b"WEBP" | b"WAVE" | b"AVI ")))
}

pub(crate) fn chromium_entry(
    path: &Path,
    file: &mut File,
    header: &[u8; 24],
    size: u64,
) -> io::Result<bool> {
    let Some((stem, stream)) = path
        .file_name()
        .and_then(OsStr::to_str)
        .and_then(|s| s.split_once('_'))
    else {
        return Ok(false);
    };
    if stem.len() != 16
        || !stem.bytes().all(|b| b.is_ascii_hexdigit())
        || !matches!(stream, "0" | "1")
    {
        return Ok(false);
    }
    let key_len = u32::from_le_bytes(header[12..16].try_into().unwrap());
    if header[..8] != SIMPLE_HEADER.to_le_bytes()
        || header[8..12] != SIMPLE_VERSION.to_le_bytes()
        || key_len == 0
        || size < 2 * SIMPLE_RECORD_LEN + u64::from(key_len)
    {
        return Ok(false);
    }
    file.seek(SeekFrom::End(-(SIMPLE_RECORD_LEN as i64)))?;
    let mut footer = [0; SIMPLE_RECORD_LEN as usize];
    file.read_exact(&mut footer)?;
    Ok(footer[..8] == SIMPLE_FOOTER.to_le_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_format_or_version_disables_rule() {
        let catalog = include_str!("../rules/cache.toml");
        assert!(load_rule(catalog).is_some());
        assert!(load_rule(&catalog.replace("version = 1", "version = 2")).is_none());
        assert!(load_rule(&catalog.replace("chromium-simple-v5", "unknown")).is_none());
        assert!(load_rule(&catalog.replace("min_age_days = 30", "min_age_days = 0")).is_none());
        assert!(load_rule("[broken").is_none());
    }
}
