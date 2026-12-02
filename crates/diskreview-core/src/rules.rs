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
    pub reason: String,
}

pub(crate) fn current() -> &'static [Rule] {
    static CATALOG: std::sync::OnceLock<Vec<Rule>> = std::sync::OnceLock::new();
    CATALOG.get_or_init(|| load_rules(include_str!("../rules/cache.toml")))
}

fn load_rules(text: &str) -> Vec<Rule> {
    let Ok(catalog) = toml::from_str::<Catalog>(text) else {
        return Vec::new();
    };
    if catalog.schema != 1 {
        return Vec::new();
    }
    catalog
        .cache
        .into_iter()
        .filter(|rule| {
            matches!(
                (
                    rule.id.as_str(),
                    rule.version,
                    rule.source.as_str(),
                    rule.format.as_str()
                ),
                ("chromium-simple-entry", 3, "chromium", "chromium-simple-v5")
                    | ("firefox-cache2-entry", 3, "firefox", "firefox-cache2-v3-v4")
            ) && rule.systems.iter().any(|os| os == std::env::consts::OS)
                && !rule.reason.trim().is_empty()
        })
        .collect()
}

impl Rule {
    pub fn applies(&self, source: crate::platform::SourceKind) -> bool {
        use crate::platform::SourceKind;
        matches!(
            (self.source.as_str(), source),
            ("chromium", SourceKind::Chromium | SourceKind::ChromiumApp)
                | ("firefox", SourceKind::Firefox)
        )
    }

    pub fn matches(
        &self,
        path: &Path,
        file: &mut File,
        header: &[u8],
        size: u64,
    ) -> io::Result<bool> {
        match self.source.as_str() {
            "chromium" => {
                let Ok(header) = <&[u8; 24]>::try_from(header) else {
                    return Ok(false);
                };
                chromium_entry(path, file, header, size)
            }
            "firefox" => firefox_entry(path, file, size),
            _ => Ok(false),
        }
    }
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

/// Cover compound names such as key.pem.tmp and the common extensionless SSH keys.
pub(crate) fn credential_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    if name.split('.').next().is_some_and(|stem| {
        matches!(
            stem,
            "id_rsa" | "id_ed25519" | "id_ed25519_sk" | "id_ecdsa" | "id_ecdsa_sk" | "id_dsa"
        )
    }) || name == ".env"
        || name.starts_with(".env.")
    {
        return true;
    }
    name.split('.').skip(1).any(|suffix| {
        matches!(
            suffix,
            "pem" | "key" | "p12" | "pfx" | "crt" | "cer" | "asc" | "gpg" | "kdbx" | "env" | "ovpn"
        )
    })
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

// Firefox cache2 v3 ends with a metadata offset. Version 4 adds a version
// word and uses the offset's high bit to mark encrypted metadata.
fn firefox_entry(path: &Path, file: &mut File, size: u64) -> io::Result<bool> {
    use sha1::{Digest as _, Sha1};

    let Some(name) = path.file_name().and_then(OsStr::to_str) else {
        return Ok(false);
    };
    if name.len() != 40
        || !name.bytes().all(|b| b.is_ascii_hexdigit())
        || !(41..=u64::from(u32::MAX)).contains(&size)
    {
        return Ok(false);
    }
    let mut trailer = [0; 8];
    file.seek(SeekFrom::End(-8))?;
    file.read_exact(&mut trailer)?;
    let trailer_version = u32::from_be_bytes(trailer[..4].try_into().unwrap());
    let offset = u32::from_be_bytes(trailer[4..].try_into().unwrap());
    if trailer_version == 4 && offset & 0x8000_0000 != 0 {
        return Ok(false);
    }
    let payload = u64::from(offset);
    let header_at = payload + 4 + payload.div_ceil(256 * 1024) * 2;
    if header_at + 33 > size - 4 {
        return Ok(false);
    }

    let mut header = [0; 32];
    file.seek(SeekFrom::Start(header_at))?;
    file.read_exact(&mut header)?;
    let field = |offset| u32::from_be_bytes(header[offset..offset + 4].try_into().unwrap());
    let content_end = match (field(0), trailer_version) {
        (4, 4) => size - 8,
        (3, version) if version != 4 => size - 4,
        _ => return Ok(false),
    };
    if field(28) != 0 {
        return Ok(false);
    }
    let key_len = u64::from(field(24));
    if !(1..=8192).contains(&key_len) || header_at + 33 + key_len > content_end {
        return Ok(false);
    }
    let mut key = vec![0; key_len as usize + 1];
    file.read_exact(&mut key)?;
    if key.pop() != Some(0) || key.contains(&0) {
        return Ok(false);
    }
    Ok(name.eq_ignore_ascii_case(&format!("{:x}", Sha1::digest(&key))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_format_or_version_disables_rule() {
        let catalog = include_str!("../rules/cache.toml");
        assert_eq!(load_rules(catalog).len(), 2);
        assert_eq!(
            load_rules(&catalog.replace("version = 3", "version = 4")).len(),
            0
        );
        assert_eq!(
            load_rules(&catalog.replace("chromium-simple-v5", "unknown")).len(),
            1
        );
        assert!(load_rules("[broken").is_empty());
    }
}
