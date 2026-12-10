use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum FontOrigin {
    SystemInstalled,
    UserInstalled,
    #[default]
    Folder,
    Downloaded,
}

impl FontOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SystemInstalled => "system",
            Self::UserInstalled => "user",
            Self::Folder => "folder",
            Self::Downloaded => "downloaded",
        }
    }

    pub fn from_db(value: &str) -> Self {
        match value {
            "system" => Self::SystemInstalled,
            "user" => Self::UserInstalled,
            "downloaded" => Self::Downloaded,
            _ => Self::Folder,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::SystemInstalled => "全局安装",
            Self::UserInstalled => "用户安装",
            Self::Folder => "外部目录",
            Self::Downloaded => "已下载",
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum LicenseKind {
    Ofl,
    Apache2,
    Ufl,
    FreeCommercial,
    Proprietary,
    #[default]
    Unknown,
}

impl LicenseKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ofl => "OFL-1.1",
            Self::Apache2 => "Apache-2.0",
            Self::Ufl => "UFL-1.0",
            Self::FreeCommercial => "官方免费商用",
            Self::Proprietary => "专有/商业许可",
            Self::Unknown => "待核实",
        }
    }

    pub fn is_free_commercial(self) -> bool {
        matches!(
            self,
            Self::Ofl | Self::Apache2 | Self::Ufl | Self::FreeCommercial
        )
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum AttestationKind {
    PurchasedCommercial,
    ClientAuthorized,
    ManualFreeCommercial,
    PersonalOnly,
}

impl AttestationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PurchasedCommercial => "purchased",
            Self::ClientAuthorized => "client",
            Self::ManualFreeCommercial => "manual_free",
            Self::PersonalOnly => "personal_only",
        }
    }

    pub fn from_db(value: &str) -> Self {
        match value {
            "purchased" => Self::PurchasedCommercial,
            "client" => Self::ClientAuthorized,
            "manual_free" => Self::ManualFreeCommercial,
            _ => Self::PersonalOnly,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::PurchasedCommercial => "已购商用",
            Self::ClientAuthorized => "客户授权",
            Self::ManualFreeCommercial => "已登记免费商用",
            Self::PersonalOnly => "仅个人学习",
        }
    }

    pub fn is_commercial_ok(self) -> bool {
        !matches!(self, Self::PersonalOnly)
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum VerifyStatus {
    /// User-recorded attestation bound strictly to this file's SHA-256.
    UserAttested(AttestationKind),
    /// O(1) SHA-256 exact match against bundled snapshot or locally verified official hash cache.
    VerifiedOfficial,
    /// Family name matched an official catalog entry, bytes not yet hash-verified (can verify on-demand).
    ReferenceMatch,
    /// Embedded OpenType name table mentions an open license (OFL/Apache/UFL), not yet byte-verified.
    EmbeddedOpenHint,
    /// Embedded manufacturer/copyright identifies a commercial/system foundry (Microsoft/Monotype/Founder/etc.).
    CommercialSystem,
    /// No hash, catalog, or clear embedded provenance yet.
    Unknown,
}

impl VerifyStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::UserAttested(kind) => kind.label(),
            Self::VerifiedOfficial => "可免费商用",
            Self::ReferenceMatch => "官方参考",
            Self::EmbeddedOpenHint => "内嵌开源声明",
            Self::CommercialSystem => "系统/商业字体",
            Self::Unknown => "待确认",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UserAttestation {
    pub sha256: String,
    pub kind: AttestationKind,
    pub note: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CachedVerifiedHash {
    pub sha256: String,
    pub family_id: String,
    pub family_name: String,
    pub license_kind: LicenseKind,
    pub source_url: String,
    pub license_url: String,
    pub verified_at: String,
}

/// Simplified 3-state installation relation (replaces v1's 9-state linkage model).
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum InstallRelation {
    ExactInstalled,
    OtherVersionInstalled,
    NotInstalled,
}

impl InstallRelation {
    pub fn label(self) -> &'static str {
        match self {
            Self::ExactInstalled => "已装原版",
            Self::OtherVersionInstalled => "已装旧/异版",
            Self::NotInstalled => "未安装",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FontFace {
    pub id: String,
    pub path: PathBuf,
    pub face_index: u32,
    pub family: String,
    pub subfamily: String,
    pub full_name: String,
    pub version: String,
    pub manufacturer: String,
    #[serde(default)]
    pub copyright: String,
    #[serde(default)]
    pub license_text: String,
    #[serde(default)]
    pub license_url: String,
    pub sha256: String,
    pub origin: FontOrigin,
    pub format: String,
    pub glyph_count: u16,
    pub is_variable: bool,
    #[serde(default)]
    pub activated: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CatalogFile {
    pub style: String,
    pub path: String,
    pub download_url: String,
    #[serde(default)]
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CatalogFamily {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    pub provider: String,
    pub category: String,
    pub is_cjk: bool,
    pub license_kind: LicenseKind,
    pub license_summary: String,
    pub license_url: String,
    pub source_url: String,
    #[serde(default)]
    pub files: Vec<CatalogFile>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CatalogSnapshot {
    pub schema_version: u32,
    pub generated_at: String,
    pub snapshot_id: String,
    pub families: Vec<CatalogFamily>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Collection {
    pub name: String,
    pub active: bool,
    pub member_count: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OperationEntry {
    pub id: String,
    pub created_at: String,
    pub kind: String,
    pub scope: String,
    pub status: String,
    pub path: PathBuf,
    pub backup_path: Option<PathBuf>,
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppPaths {
    pub root: PathBuf,
    pub database: PathBuf,
    pub catalog_cache: PathBuf,
    pub downloads: PathBuf,
    pub backups: PathBuf,
    pub requests: PathBuf,
}

impl AppPaths {
    pub fn new(root: PathBuf) -> Self {
        Self {
            database: root.join("fontmanager2.sqlite3"),
            catalog_cache: root.join("catalog-v2-cache.json"),
            downloads: root.join("downloads"),
            backups: root.join("backups"),
            requests: root.join("requests"),
            root,
        }
    }

    pub fn discover() -> Self {
        let base = std::env::var_os("FONTMANAGER_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                std::env::var_os("LOCALAPPDATA")
                    .map(PathBuf::from)
                    .unwrap_or_else(std::env::temp_dir)
                    .join("FontManager2")
            });
        Self::new(base)
    }

    pub fn ensure(&self) -> anyhow::Result<()> {
        for dir in [&self.root, &self.downloads, &self.backups, &self.requests] {
            std::fs::create_dir_all(dir)?;
        }
        Ok(())
    }
}
