//! 4-Layer Font Verification Engine:
//!   Layer 1: User SHA-256-bound attestation (purchased / client / manual)
//!   Layer 2: O(1) offline SHA-256 match (bundled gzip snapshot + local verified_hashes cache)
//!   Layer 3: Official catalog family reference + On-Demand single-file HTTPS SHA-256 verify
//!   Layer 4: Zero-cost embedded OpenType metadata classification (OFL/Apache hint vs System/Commercial foundry)
//!            + browser lookup URL for truly unknown fonts.

use crate::model::{
    AppPaths, CachedVerifiedHash, CatalogFamily, CatalogFile, CatalogSnapshot, FontFace,
    InstallRelation, LicenseKind, UserAttestation, VerifyStatus,
};
use anyhow::{Context, Result, ensure};
use chrono::Utc;
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};

const BUNDLED_SNAPSHOT_GZ: &[u8] = include_bytes!("../../../assets/catalog-v2.json.gz");
const MAX_SNAPSHOT_BYTES: usize = 32 * 1024 * 1024;
const MAX_ON_DEMAND_FONT_BYTES: u64 = 128 * 1024 * 1024;

const COMMERCIAL_FOUNDRY_KEYWORDS: &[(&str, &str)] = &[
    (
        "microsoft",
        "Microsoft（系统/Office 随附字体，商业使用请核对 Windows/Office 许可条款）",
    ),
    (
        "monotype",
        "Monotype（商业字库厂商，通常需购买商业授权或随正版系统使用）",
    ),
    (
        "adobe",
        "Adobe（商业字库，需核对 Creative Cloud / 单独授权范围）",
    ),
    (
        "founder",
        "方正字库（商业字库，除明确标注免费字体外均需商业授权）",
    ),
    (
        "方正",
        "方正字库（商业字库，除明确标注免费字体外均需商业授权）",
    ),
    ("hanyi", "汉仪字库（商业字库，需核对汉仪官方商业授权）"),
    ("汉仪", "汉仪字库（商业字库，需核对汉仪官方商业授权）"),
    (
        "zhongyi",
        "中易字库（Windows 随附中易宋体/黑体等，商用需核对授权）",
    ),
    (
        "中易",
        "中易字库（Windows 随附中易宋体/黑体等，商用需核对授权）",
    ),
    ("dynacomware", "华康/威锋数位（商业字库，需核对授权）"),
    ("arphic", "文鼎字库（需核对具体发行版本授权）"),
    ("apple", "Apple 系统字体（仅限 Apple 平台系统条款约定范围）"),
    ("linotype", "Linotype / Monotype（商业字库）"),
    ("urw", "URW（需核对具体发行授权）"),
    ("esri", "Esri（随 ArcGIS 产品提供，需核对产品许可）"),
];

fn decode_snapshot_bytes(bytes: &[u8]) -> Result<CatalogSnapshot> {
    let raw = if bytes.len() >= 2 && bytes[0] == 0x1f && bytes[1] == 0x8b {
        let decoder = GzDecoder::new(bytes);
        let mut out = Vec::new();
        decoder
            .take((MAX_SNAPSHOT_BYTES + 1) as u64)
            .read_to_end(&mut out)
            .context("解压 gzip 快照失败")?;
        ensure!(
            out.len() <= MAX_SNAPSHOT_BYTES,
            "解压后快照超过 32 MiB 上限"
        );
        out
    } else {
        ensure!(
            bytes.len() <= MAX_SNAPSHOT_BYTES,
            "快照文件超过 32 MiB 上限"
        );
        bytes.to_vec()
    };
    let snapshot: CatalogSnapshot =
        serde_json::from_slice(&raw).context("解析 catalog-v2 快照 JSON 失败")?;
    ensure!(snapshot.schema_version == 2, "不支持的快照版本");
    Ok(snapshot)
}

#[derive(Clone, Debug)]
pub struct VerifiedMatch {
    pub family_id: String,
    pub family_name: String,
    pub provider: String,
    pub license_kind: LicenseKind,
    pub license_summary: String,
    pub license_url: String,
    pub source_url: String,
    pub style: String,
}

#[derive(Clone, Debug)]
pub struct VerificationResult {
    pub status: VerifyStatus,
    pub license_kind: LicenseKind,
    pub summary: String,
    pub source_url: Option<String>,
    pub license_url: Option<String>,
    pub matched_family_id: Option<String>,
    pub can_on_demand_verify: bool,
    pub attestation_note: Option<String>,
}

pub struct CatalogIndex {
    pub snapshot: CatalogSnapshot,
    by_sha256: HashMap<String, VerifiedMatch>,
    by_norm_name: HashMap<String, usize>,
}

fn normalize_name(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '-' | '_'))
        .flat_map(|c| c.to_lowercase())
        .collect()
}

pub fn build_lookup_url(face: &FontFace) -> String {
    let raw_query = if face.manufacturer.trim().is_empty() {
        format!("{} font license official", face.family)
    } else {
        format!(
            "{} {} font license official",
            face.family, face.manufacturer
        )
    };
    let encoded: String = raw_query
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
            b' ' => "+".to_string(),
            other => format!("%{other:02X}"),
        })
        .collect();
    format!("https://www.bing.com/search?q={encoded}")
}

fn detect_embedded_open_hint(face: &FontFace) -> Option<(LicenseKind, &'static str)> {
    let combined = format!(
        "{}\n{}\n{}",
        face.license_text, face.license_url, face.copyright
    )
    .to_ascii_lowercase();
    if combined.contains("sil open font license")
        || combined.contains("scripts.sil.org/ofl")
        || combined.contains("openfontlicense.org")
    {
        return Some((
            LicenseKind::Ofl,
            "字体内嵌元数据声明 SIL Open Font License，但尚未与官方原始字节比对 SHA-256。",
        ));
    }
    if combined.contains("apache license") && combined.contains("2.0") {
        return Some((
            LicenseKind::Apache2,
            "字体内嵌元数据声明 Apache License 2.0，但尚未与官方原始字节比对 SHA-256。",
        ));
    }
    if combined.contains("ubuntu font licence") {
        return Some((
            LicenseKind::Ufl,
            "字体内嵌元数据声明 Ubuntu Font Licence，但尚未与官方原始字节比对 SHA-256。",
        ));
    }
    None
}

fn detect_commercial_foundry(face: &FontFace) -> Option<&'static str> {
    let combined = format!(
        "{} {} {} {}",
        face.manufacturer, face.copyright, face.license_text, face.license_url
    )
    .to_lowercase();
    for &(kw, desc) in COMMERCIAL_FOUNDRY_KEYWORDS {
        if combined.contains(kw) {
            return Some(desc);
        }
    }
    None
}

/// Precomputed O(1) lookup sets for local installed faces, avoiding O(N*M) scans per UI frame.
#[derive(Clone, Debug, Default)]
pub struct InstalledLookup {
    hashes: HashSet<String>,
    norm_families: HashSet<String>,
}

impl InstalledLookup {
    pub fn from_faces(faces: &[FontFace]) -> Self {
        let mut hashes = HashSet::with_capacity(faces.len());
        let mut norm_families = HashSet::with_capacity(faces.len());
        for f in faces {
            if !f.sha256.is_empty() {
                hashes.insert(f.sha256.to_ascii_lowercase());
            }
            norm_families.insert(normalize_name(&f.family));
        }
        Self {
            hashes,
            norm_families,
        }
    }
}

impl CatalogIndex {
    pub fn load(paths: &AppPaths) -> Result<Self> {
        if let Ok(bytes) = fs::read(&paths.catalog_cache)
            && let Ok(snapshot) = decode_snapshot_bytes(&bytes)
        {
            return Ok(Self::from_snapshot(snapshot));
        }
        Self::bundled()
    }

    pub fn bundled() -> Result<Self> {
        let snapshot = decode_snapshot_bytes(BUNDLED_SNAPSHOT_GZ)?;
        Ok(Self::from_snapshot(snapshot))
    }

    pub fn from_snapshot(snapshot: CatalogSnapshot) -> Self {
        let mut by_sha256 = HashMap::new();
        let mut by_norm_name = HashMap::new();

        for (idx, family) in snapshot.families.iter().enumerate() {
            by_norm_name.insert(normalize_name(&family.name), idx);
            for alias in &family.aliases {
                by_norm_name.entry(normalize_name(alias)).or_insert(idx);
            }
            for file in &family.files {
                let hash = file.sha256.trim().to_ascii_lowercase();
                if hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                    by_sha256.insert(
                        hash,
                        VerifiedMatch {
                            family_id: family.id.clone(),
                            family_name: family.name.clone(),
                            provider: family.provider.clone(),
                            license_kind: family.license_kind,
                            license_summary: family.license_summary.clone(),
                            license_url: family.license_url.clone(),
                            source_url: family.source_url.clone(),
                            style: file.style.clone(),
                        },
                    );
                }
            }
        }

        Self {
            snapshot,
            by_sha256,
            by_norm_name,
        }
    }

    /// Convenience offline verify without user attestations or local verified hash cache.
    pub fn verify_face(&self, face: &FontFace) -> VerificationResult {
        static EMPTY_VERIFIED: std::sync::OnceLock<HashMap<String, CachedVerifiedHash>> =
            std::sync::OnceLock::new();
        static EMPTY_ATT: std::sync::OnceLock<HashMap<String, UserAttestation>> =
            std::sync::OnceLock::new();
        self.verify_face_full(
            face,
            EMPTY_VERIFIED.get_or_init(HashMap::new),
            EMPTY_ATT.get_or_init(HashMap::new),
        )
    }

    /// Full 4-layer O(1) offline verification.
    pub fn verify_face_full(
        &self,
        face: &FontFace,
        cached_verified: &HashMap<String, CachedVerifiedHash>,
        attestations: &HashMap<String, UserAttestation>,
    ) -> VerificationResult {
        let hash = face.sha256.to_ascii_lowercase();

        // Layer 1: User SHA-256-bound attestation (always highest priority)
        if let Some(att) = attestations.get(&hash) {
            let summary = if att.note.trim().is_empty() {
                format!(
                    "本地人工确权（绑定当前文件 SHA-256 · 更新于 {}）",
                    att.updated_at
                )
            } else {
                format!(
                    "本地人工确权：{}（更新于 {}）",
                    att.note.trim(),
                    att.updated_at
                )
            };
            return VerificationResult {
                status: VerifyStatus::UserAttested(att.kind),
                license_kind: if att.kind.is_commercial_ok() {
                    LicenseKind::FreeCommercial
                } else {
                    LicenseKind::Proprietary
                },
                summary,
                source_url: None,
                license_url: (!face.license_url.is_empty()).then(|| face.license_url.clone()),
                matched_family_id: None,
                can_on_demand_verify: false,
                attestation_note: Some(att.note.clone()),
            };
        }

        // Layer 2a: Bundled precomputed SHA-256 index
        if let Some(m) = self.by_sha256.get(&hash) {
            return VerificationResult {
                status: VerifyStatus::VerifiedOfficial,
                license_kind: m.license_kind,
                summary: format!(
                    "SHA-256 精确匹配官方源 {} ({}) · {}",
                    m.family_name, m.style, m.license_summary
                ),
                source_url: Some(m.source_url.clone()),
                license_url: Some(m.license_url.clone()),
                matched_family_id: Some(m.family_id.clone()),
                can_on_demand_verify: false,
                attestation_note: None,
            };
        }

        // Layer 2b: Local SQLite verified_hashes cache (from previous on-demand verify)
        if let Some(c) = cached_verified.get(&hash) {
            return VerificationResult {
                status: VerifyStatus::VerifiedOfficial,
                license_kind: c.license_kind,
                summary: format!(
                    "SHA-256 已通过按需官方核验：{}（{} · 核验于 {}）",
                    c.family_name,
                    c.license_kind.label(),
                    c.verified_at
                ),
                source_url: Some(c.source_url.clone()),
                license_url: Some(c.license_url.clone()),
                matched_family_id: Some(c.family_id.clone()),
                can_on_demand_verify: false,
                attestation_note: None,
            };
        }

        // Layer 3: Official catalog family reference (eligible for on-demand streaming SHA-256 verify)
        if let Some(&idx) = self.by_norm_name.get(&normalize_name(&face.family)) {
            let fam = &self.snapshot.families[idx];
            let has_urls = fam
                .files
                .iter()
                .any(|f| f.download_url.starts_with("https://"))
                && fam.license_kind != LicenseKind::Unknown;
            return VerificationResult {
                status: VerifyStatus::ReferenceMatch,
                license_kind: fam.license_kind,
                summary: format!(
                    "家族名匹配官方源「{}」（{}），{}。",
                    fam.name,
                    fam.provider,
                    if has_urls {
                        "可点击「按需联网核验」流式比对官方固定修订 SHA-256"
                    } else {
                        "请前往官方页面核对下载版本与授权条款"
                    }
                ),
                source_url: Some(fam.source_url.clone()),
                license_url: Some(fam.license_url.clone()),
                matched_family_id: Some(fam.id.clone()),
                can_on_demand_verify: has_urls,
                attestation_note: None,
            };
        }

        // Layer 4a: Embedded OpenType open-license hint
        if let Some((kind, hint)) = detect_embedded_open_hint(face) {
            return VerificationResult {
                status: VerifyStatus::EmbeddedOpenHint,
                license_kind: kind,
                summary: hint.into(),
                source_url: None,
                license_url: (!face.license_url.is_empty()).then(|| face.license_url.clone()),
                matched_family_id: None,
                can_on_demand_verify: false,
                attestation_note: None,
            };
        }

        // Layer 4b: Embedded system / commercial foundry identification
        if let Some(desc) = detect_commercial_foundry(face) {
            return VerificationResult {
                status: VerifyStatus::CommercialSystem,
                license_kind: LicenseKind::Proprietary,
                summary: desc.into(),
                source_url: None,
                license_url: (!face.license_url.is_empty()).then(|| face.license_url.clone()),
                matched_family_id: None,
                can_on_demand_verify: false,
                attestation_note: None,
            };
        }

        VerificationResult {
            status: VerifyStatus::Unknown,
            license_kind: LicenseKind::Unknown,
            summary: "离线索引与内嵌元数据均未命中；可通过浏览器核查来源后记录本地人工确权。"
                .into(),
            source_url: None,
            license_url: (!face.license_url.is_empty()).then(|| face.license_url.clone()),
            matched_family_id: None,
            can_on_demand_verify: false,
            attestation_note: None,
        }
    }

    /// Layer 3 On-Demand streaming HTTPS verification for a single local font face.
    /// Fetches up to 2 best-matching pinned official files in memory (zero disk files),
    /// hashes them on the fly, and returns a cacheable CachedVerifiedHash on exact SHA-256 match.
    pub fn verify_on_demand(&self, face: &FontFace) -> Result<Option<CachedVerifiedHash>> {
        let Some(&idx) = self.by_norm_name.get(&normalize_name(&face.family)) else {
            return Ok(None);
        };
        let fam = &self.snapshot.families[idx];
        ensure!(
            fam.license_kind != LicenseKind::Unknown,
            "该家族上游缺少完整许可，拒绝核验"
        );

        let mut candidates: Vec<(u32, &CatalogFile)> = fam
            .files
            .iter()
            .filter(|f| {
                f.download_url
                    .starts_with("https://raw.githubusercontent.com/")
            })
            .map(|f| (candidate_score(face, f), f))
            .collect();
        candidates.sort_by_key(|(score, _)| *score);

        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(45))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("FontManager/2.0 (on-demand-sha256-verify)")
            .build()?;

        let expected = face.sha256.to_ascii_lowercase();
        for (_, file) in candidates.into_iter().take(2) {
            let mut resp = client.get(&file.download_url).send()?.error_for_status()?;
            let mut hasher = Sha256::new();
            let mut total = 0u64;
            let mut buf = [0u8; 64 * 1024];
            loop {
                let n = resp.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                total += n as u64;
                ensure!(
                    total <= MAX_ON_DEMAND_FONT_BYTES,
                    "官方文件超过 128 MiB 核验上限"
                );
                hasher.update(&buf[..n]);
            }
            let actual = format!("{:x}", hasher.finalize());
            if actual == expected {
                return Ok(Some(CachedVerifiedHash {
                    sha256: expected,
                    family_id: fam.id.clone(),
                    family_name: fam.name.clone(),
                    license_kind: fam.license_kind,
                    source_url: fam.source_url.clone(),
                    license_url: fam.license_url.clone(),
                    verified_at: Utc::now().format("%Y-%m-%d").to_string(),
                }));
            }
        }
        Ok(None)
    }

    /// O(1) install relation check using precomputed `InstalledLookup` sets.
    pub fn install_relation_fast(
        &self,
        family: &CatalogFamily,
        lookup: &InstalledLookup,
    ) -> InstallRelation {
        if family
            .files
            .iter()
            .any(|f| f.sha256.len() == 64 && lookup.hashes.contains(&f.sha256.to_ascii_lowercase()))
        {
            return InstallRelation::ExactInstalled;
        }

        if lookup.norm_families.contains(&normalize_name(&family.name))
            || family
                .aliases
                .iter()
                .any(|a| lookup.norm_families.contains(&normalize_name(a)))
        {
            return InstallRelation::OtherVersionInstalled;
        }

        InstallRelation::NotInstalled
    }

    pub fn verified_fingerprint_count(&self) -> usize {
        self.by_sha256.len()
    }

    /// Pulls a newer static catalog snapshot (.json or .json.gz) over HTTPS and atomically updates local cache.
    pub fn sync_from_url(paths: &AppPaths, url: &str) -> Result<Self> {
        ensure!(url.starts_with("https://"), "仅允许 HTTPS 静态快照地址");
        paths.ensure()?;
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(30))
            .user_agent("FontManager/2.0 (static-catalog-sync)")
            .build()?;
        let bytes = client.get(url).send()?.error_for_status()?.bytes()?;
        let snapshot = decode_snapshot_bytes(&bytes)?;

        let tmp = paths.catalog_cache.with_extension("tmp");
        fs::write(&tmp, &bytes)?;
        fs::rename(&tmp, &paths.catalog_cache)?;
        Ok(Self::from_snapshot(snapshot))
    }

    /// Downloads official font files for a catalog family into `paths.downloads/<safe_id>/`.
    /// Returns the downloaded local file paths (reusing valid existing files when already present).
    pub fn download_family_files(
        &self,
        paths: &AppPaths,
        family_id: &str,
        max_files: usize,
    ) -> Result<(CatalogFamily, Vec<(PathBuf, String)>)> {
        let fam = self
            .snapshot
            .families
            .iter()
            .find(|f| f.id == family_id)
            .cloned()
            .context("未在目录中找到该字体家族")?;
        ensure!(
            fam.license_kind != LicenseKind::Unknown,
            "该家族上游缺少完整许可文档，禁止下载"
        );
        let downloadable: Vec<&CatalogFile> = fam
            .files
            .iter()
            .filter(|f| {
                f.download_url
                    .starts_with("https://raw.githubusercontent.com/")
            })
            .take(max_files.max(1))
            .collect();
        ensure!(
            !downloadable.is_empty(),
            "该家族暂未配置直连官方字体文件，请通过官方页面下载"
        );

        paths.ensure()?;
        let safe_dir = fam.id.replace(['/', '\\', ':'], "_");
        let dest_dir = paths.downloads.join(safe_dir);
        fs::create_dir_all(&dest_dir)?;

        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("FontManager/2.0 (official-font-download)")
            .build()?;

        let mut downloaded = Vec::new();
        for file in downloadable {
            let file_name = Path::new(&file.path)
                .file_name()
                .and_then(|s| s.to_str())
                .context("无效的官方字体文件名")?;
            let dest = dest_dir.join(file_name);
            let bytes = download_verified_bytes(&client, &file.download_url)?;
            let sha256 = format!("{:x}", Sha256::digest(&bytes));
            if file.sha256.len() == 64 {
                ensure!(
                    sha256.eq_ignore_ascii_case(&file.sha256),
                    "下载文件 SHA-256 与快照记录不匹配，已中止"
                );
            }
            let tmp = dest.with_extension("part");
            fs::write(&tmp, &bytes)?;
            fs::rename(&tmp, &dest)?;
            downloaded.push((dest, sha256));
        }

        Ok((fam, downloaded))
    }

    /// Downloads the single best-matching official file for an installed local font (for overwrite repair).
    pub fn download_matching_official_file(
        &self,
        paths: &AppPaths,
        face: &FontFace,
    ) -> Result<(CatalogFamily, PathBuf, String)> {
        let Some(&idx) = self.by_norm_name.get(&normalize_name(&face.family)) else {
            anyhow::bail!("官方目录中未找到家族「{}」", face.family);
        };
        let fam = self.snapshot.families[idx].clone();
        ensure!(
            fam.license_kind != LicenseKind::Unknown,
            "该家族上游缺少完整许可，拒绝覆盖修复"
        );
        let mut candidates: Vec<(u32, &CatalogFile)> = fam
            .files
            .iter()
            .filter(|f| {
                f.download_url
                    .starts_with("https://raw.githubusercontent.com/")
            })
            .map(|f| (candidate_score(face, f), f))
            .collect();
        candidates.sort_by_key(|(score, _)| *score);
        let (_, best) = candidates
            .into_iter()
            .next()
            .context("该家族暂未提供可直连下载的官方字体文件")?;

        paths.ensure()?;
        let safe_dir = fam.id.replace(['/', '\\', ':'], "_");
        let dest_dir = paths.downloads.join(safe_dir);
        fs::create_dir_all(&dest_dir)?;

        let file_name = Path::new(&best.path)
            .file_name()
            .and_then(|s| s.to_str())
            .context("无效官方文件名")?;
        let dest = dest_dir.join(file_name);

        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("FontManager/2.0 (official-overwrite-repair)")
            .build()?;
        let bytes = download_verified_bytes(&client, &best.download_url)?;
        let sha256 = format!("{:x}", Sha256::digest(&bytes));
        if best.sha256.len() == 64 {
            ensure!(
                sha256.eq_ignore_ascii_case(&best.sha256),
                "下载文件 SHA-256 与快照记录不匹配"
            );
        }
        let tmp = dest.with_extension("part");
        fs::write(&tmp, &bytes)?;
        fs::rename(&tmp, &dest)?;
        Ok((fam, dest, sha256))
    }
}

fn download_verified_bytes(client: &reqwest::blocking::Client, url: &str) -> Result<Vec<u8>> {
    let mut resp = client.get(url).send()?.error_for_status()?;
    let mut bytes = Vec::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = resp.read(&mut buf)?;
        if n == 0 {
            break;
        }
        ensure!(
            (bytes.len() + n) as u64 <= MAX_ON_DEMAND_FONT_BYTES,
            "官方字体超过 128 MiB 下载上限"
        );
        bytes.extend_from_slice(&buf[..n]);
    }
    ensure!(
        ttf_parser::Face::parse(&bytes, 0).is_ok(),
        "下载内容不是有效的字体文件"
    );
    Ok(bytes)
}

fn candidate_score(face: &FontFace, file: &CatalogFile) -> u32 {
    let local_name = face
        .path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let official_name = Path::new(&file.path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let exact_name = local_name.eq_ignore_ascii_case(official_name);
    let same_ext = face
        .path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|e| {
            file.path
                .to_ascii_lowercase()
                .ends_with(&e.to_ascii_lowercase())
        });
    let local_style = normalize_name(&face.subfamily);
    let official_style = normalize_name(&file.style);
    let same_style = !local_style.is_empty() && official_style.contains(&local_style);
    u32::from(!exact_name) * 1000 + u32::from(!same_ext) * 100 + u32::from(!same_style) * 10
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AttestationKind, FontOrigin};
    use std::path::PathBuf;

    fn sample_face(
        family: &str,
        manufacturer: &str,
        license_text: &str,
        sha256: String,
    ) -> FontFace {
        FontFace {
            id: "1".into(),
            path: PathBuf::from("C:/Fonts/sample.ttf"),
            face_index: 0,
            family: family.into(),
            subfamily: "Regular".into(),
            full_name: format!("{family} Regular"),
            version: "1.0".into(),
            manufacturer: manufacturer.into(),
            copyright: String::new(),
            license_text: license_text.into(),
            license_url: String::new(),
            sha256,
            origin: FontOrigin::Folder,
            format: "TTF".into(),
            glyph_count: 100,
            is_variable: false,
            activated: false,
        }
    }

    #[test]
    fn bundled_compressed_snapshot_has_full_catalog_and_hashes() {
        let index = CatalogIndex::bundled().unwrap();
        assert!(index.snapshot.families.len() >= 2150);
        assert!(index.verified_fingerprint_count() >= 25);
    }

    #[test]
    fn offline_sha256_matches_even_when_renamed() {
        let mut index = CatalogIndex::bundled().unwrap();
        let fake_hash = "a".repeat(64);
        let fam = index
            .snapshot
            .families
            .iter_mut()
            .find(|f| f.license_kind == LicenseKind::Ofl && !f.files.is_empty())
            .expect("ofl family with files");
        fam.files[0].sha256 = fake_hash.clone();
        let index = CatalogIndex::from_snapshot(index.snapshot);

        let renamed_face = sample_face("CompletelyRenamed", "", "", fake_hash);
        let verdict = index.verify_face(&renamed_face);
        assert_eq!(verdict.status, VerifyStatus::VerifiedOfficial);
        assert_eq!(verdict.license_kind, LicenseKind::Ofl);
    }

    #[test]
    fn alias_match_yields_reference_without_false_verified() {
        let index = CatalogIndex::bundled().unwrap();
        let face = sample_face("阿里巴巴普惠体", "Alibaba", "", "b".repeat(64));
        let verdict = index.verify_face(&face);
        assert_eq!(verdict.status, VerifyStatus::ReferenceMatch);
        assert_eq!(verdict.license_kind, LicenseKind::FreeCommercial);
    }

    #[test]
    fn embedded_metadata_separates_system_commercial_and_open_hints() {
        let index = CatalogIndex::bundled().unwrap();
        let ms = sample_face(
            "MyCustomMsFont",
            "Microsoft Corporation",
            "",
            "c".repeat(64),
        );
        assert_eq!(
            index.verify_face(&ms).status,
            VerifyStatus::CommercialSystem
        );

        let ofl_hint = sample_face(
            "SomeUnlistedOpenFont",
            "Indie",
            "Licensed under the SIL Open Font License, Version 1.1",
            "d".repeat(64),
        );
        assert_eq!(
            index.verify_face(&ofl_hint).status,
            VerifyStatus::EmbeddedOpenHint
        );
    }

    #[test]
    fn user_attestation_overrides_unknown_and_binds_to_sha256() {
        let index = CatalogIndex::bundled().unwrap();
        let hash = "e".repeat(64);
        let face = sample_face("FounderCustom", "Founder", "", hash.clone());
        let mut atts = HashMap::new();
        atts.insert(
            hash,
            UserAttestation {
                sha256: "e".repeat(64),
                kind: AttestationKind::PurchasedCommercial,
                note: "企业授权 #2026".into(),
                updated_at: "2026-12-10".into(),
            },
        );
        let v = index.verify_face_full(&face, &HashMap::new(), &atts);
        assert_eq!(
            v.status,
            VerifyStatus::UserAttested(AttestationKind::PurchasedCommercial)
        );
        assert_eq!(v.attestation_note.as_deref(), Some("企业授权 #2026"));
    }
}
