//! Content identity and bounded, read-only access to font files.
use crate::model::{FontFace, FontOrigin};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use ttf_parser::{Face, Tag};
use walkdir::WalkDir;

pub const MAX_FONT_BYTES: u64 = 256 * 1024 * 1024;
const MAX_COLLECTION_FACES: u32 = 1024;

#[derive(Clone, Debug, Default)]
pub struct ScanReport {
    pub faces: Vec<FontFace>,
    pub issues: Vec<String>,
    pub cancelled: bool,
}

pub fn path_key(path: &Path) -> String {
    let abs = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    abs.to_string_lossy().replace('\\', "/").to_lowercase()
}

pub fn font_extension(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    matches!(ext.as_str(), "ttf" | "otf" | "ttc" | "otc").then_some(ext)
}

pub fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x0400 != 0 {
            return true;
        }
    }
    false
}

pub fn scan_paths(roots: &[(PathBuf, FontOrigin)], cancel: &AtomicBool) -> ScanReport {
    let mut report = ScanReport::default();
    let mut seen = HashSet::new();

    for (root, origin) in roots {
        if cancel.load(Ordering::Relaxed) {
            report.cancelled = true;
            break;
        }
        let meta = match fs::symlink_metadata(root) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                report.issues.push(format!("{}: {e}", root.display()));
                continue;
            }
        };
        if is_reparse_or_symlink(&meta) {
            report
                .issues
                .push(format!("跳过符号链接: {}", root.display()));
            continue;
        }

        for entry in WalkDir::new(root)
            .follow_links(false)
            .follow_root_links(false)
            .max_open(16)
            .into_iter()
            .filter_entry(|e| {
                !e.file_type().is_symlink()
                    && e.metadata().is_ok_and(|m| !is_reparse_or_symlink(&m))
            })
        {
            if cancel.load(Ordering::Relaxed) {
                report.cancelled = true;
                return report;
            }
            let Ok(entry) = entry else { continue };
            if !entry.file_type().is_file() {
                continue;
            }
            let Some(ext) = font_extension(entry.path()) else {
                continue;
            };
            let key = path_key(entry.path());
            if !seen.insert(key) {
                continue;
            }
            match scan_single_file(entry.path(), &ext, *origin) {
                Ok(faces) => report.faces.extend(faces),
                Err(err) => report
                    .issues
                    .push(format!("{}: {err}", entry.path().display())),
            }
        }
    }

    report
}

pub fn valid_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
}
pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
pub fn face_id(sha: &str, index: u32) -> String {
    format!("{}#{index}", sha.to_ascii_lowercase())
}

pub fn mapped<T>(path: &Path, f: impl FnOnce(&[u8]) -> Result<T>) -> Result<T> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_file() && !is_reparse_or_symlink(&meta),
        "非常规文件"
    );
    let mut opts = File::options();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.share_mode(1);
    }
    let file = opts.open(path)?;
    let len = file.metadata()?.len();
    ensure!(
        (1..=MAX_FONT_BYTES).contains(&len),
        "文件为空或超过 256 MiB"
    );
    #[cfg(windows)]
    // The handle excludes writers and deletion for the lifetime of the view.
    if let Ok(map) = unsafe { memmap2::Mmap::map(&file) } {
        return f(&map);
    }
    use std::io::Read;
    let mut bytes = Vec::with_capacity(len as usize);
    file.take(MAX_FONT_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 == len, "读取期间文件变化");
    f(&bytes)
}
pub fn read_regular(path: &Path) -> Result<Vec<u8>> {
    mapped(path, |b| Ok(b.to_vec()))
}
pub fn checked_bytes(face: &FontFace) -> Result<Vec<u8>> {
    mapped(&face.path, |b| {
        ensure!(digest(b) == face.sha256, "文件已变更，请刷新字库");
        Face::parse(b, face.face_index).context("字体面不可用")?;
        Ok(b.to_vec())
    })
}
pub fn scan_single_file(path: &Path, ext: &str, origin: FontOrigin) -> Result<Vec<FontFace>> {
    mapped(path, |bytes| parse_bytes(path, ext, origin, bytes))
}
pub fn parse_bytes(
    path: &Path,
    ext: &str,
    origin: FontOrigin,
    bytes: &[u8],
) -> Result<Vec<FontFace>> {
    let sha256 = digest(bytes);
    let face_count = ttf_parser::fonts_in_collection(bytes).unwrap_or(1);
    ensure!(
        (1..=MAX_COLLECTION_FACES).contains(&face_count),
        "集合字面数异常"
    );
    let mut out = Vec::with_capacity(face_count as usize);
    for face_index in 0..face_count {
        let face =
            Face::parse(bytes, face_index).with_context(|| format!("parse face {face_index}"))?;
        let mut aliases = Vec::new();
        for name in face.names() {
            if matches!(name.name_id, 1 | 16)
                && let Some(name) = name.to_string()
                && !aliases.contains(&name)
            {
                aliases.push(name);
            }
        }
        let family = pick_name(&face, &[16, 1]).unwrap_or_else(|| {
            path.file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Unknown")
                .to_string()
        });
        let subfamily = pick_name(&face, &[17, 2]).unwrap_or_else(|| "Regular".into());
        let full_name = pick_name(&face, &[4]).unwrap_or_else(|| format!("{family} {subfamily}"));
        let version = pick_name(&face, &[5]).unwrap_or_default();
        let manufacturer = pick_name(&face, &[8]).unwrap_or_default();
        let copyright = pick_name(&face, &[0])
            .map(|s| truncate_chars(&s, 512))
            .unwrap_or_default();
        let license_text = pick_name(&face, &[13])
            .map(|s| truncate_chars(&s, 2048))
            .unwrap_or_default();
        let license_url = pick_name(&face, &[14])
            .map(|s| truncate_chars(&s, 512))
            .unwrap_or_default();
        let is_variable = face.raw_face().table(Tag::from_bytes(b"fvar")).is_some();
        let id = face_id(&sha256, face_index);

        out.push(FontFace {
            id,
            path: path.to_path_buf(),
            face_index,
            family,
            subfamily,
            full_name,
            version,
            manufacturer,
            designer: pick_name(&face, &[9])
                .map(|v| truncate_chars(&v, 160))
                .unwrap_or_default(),
            description: pick_name(&face, &[10])
                .map(|v| truncate_chars(&v, 360))
                .unwrap_or_default(),
            scripts: [
                ("简中", "汉龙体"),
                ("繁中", "漢龍體"),
                ("拉丁", "AZaz"),
                ("数字", "0123456789"),
                ("假名", "あんア"),
                ("韩文", "한글"),
                ("希腊", "ΑβΩ"),
                ("西里尔", "Дая"),
                ("阿拉伯", "عربي"),
            ]
            .into_iter()
            .filter(|(_, sample)| sample.chars().all(|c| face.glyph_index(c).is_some()))
            .map(|(label, _)| label.to_owned())
            .collect(),
            copyright,
            license_text,
            license_url,
            sha256: sha256.clone(),
            origin,
            format: ext.to_ascii_uppercase(),
            glyph_count: face.number_of_glyphs(),
            is_variable,
            aliases,
            weight: face.weight().to_number(),
        });
    }

    Ok(out)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        s.chars().take(max_chars).collect()
    }
}

fn pick_name(face: &Face<'_>, name_ids: &[u16]) -> Option<String> {
    for &target_id in name_ids {
        // Prefer Simplified Chinese (0x0804), then English US (0x0409), then any Unicode string.
        let mut best: Option<(u8, String)> = None;
        for name in face.names() {
            if name.name_id != target_id {
                continue;
            }
            let Some(text) = name.to_string() else {
                continue;
            };
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            let rank = match name.language_id {
                0x0804 => 0,
                0x0409 => 1,
                _ => 2,
            };
            if best.as_ref().is_none_or(|(r, _)| rank < *r) {
                best = Some((rank, trimmed.to_string()));
                if rank == 0 {
                    break;
                }
            }
        }
        if let Some((_, text)) = best {
            return Some(text);
        }
    }
    None
}
