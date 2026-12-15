use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum FontOrigin {
    SystemInstalled,
    UserInstalled,
    #[default]
    Folder,
    Downloaded,
    Archive,
}

impl FontOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SystemInstalled => "system",
            Self::UserInstalled => "user",
            Self::Folder => "folder",
            Self::Downloaded => "downloaded",
            Self::Archive => "archive",
        }
    }

    pub fn from_db(value: &str) -> Self {
        match value {
            "system" => Self::SystemInstalled,
            "user" => Self::UserInstalled,
            "downloaded" => Self::Downloaded,
            "archive" => Self::Archive,
            _ => Self::Folder,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::SystemInstalled => "系统目录",
            Self::UserInstalled => "用户目录",
            Self::Folder => "外部目录",
            Self::Downloaded => "已下载",
            Self::Archive => "项目归档",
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
            Self::FreeCommercial => "厂商许可说明",
            Self::Proprietary => "专有/商业许可",
            Self::Unknown => "待核实",
        }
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
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum VerifyStatus {
    Pending,
    /// O(1) SHA-256 exact match against bundled snapshot or locally verified official hash cache.
    VerifiedOfficial,
    OfficialListing,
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
            Self::Pending => "等待复核",
            Self::VerifiedOfficial => "A · 官方文件已匹配",
            Self::OfficialListing => "B · 官方资料相符",
            Self::ReferenceMatch => "C · 候选来源",
            Self::EmbeddedOpenHint => "D · 仅有内嵌开源声明",
            Self::CommercialSystem => "D · 仅有厂商或限制声明",
            Self::Unknown => "D · 来源待核实",
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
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
    pub designer: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub scripts: Vec<String>,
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
    pub aliases: Vec<String>,
    #[serde(default)]
    pub weight: u16,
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
    pub documents: Vec<String>,
    #[serde(default)]
    pub document_hashes: Vec<String>,
    #[serde(default)]
    pub reviewed: bool,
    #[serde(default)]
    pub files: Vec<CatalogFile>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CatalogSnapshot {
    #[serde(default)]
    pub provenance: crate::provenance::Directory,
    pub schema_version: u32,
    pub generated_at: String,
    pub snapshot_id: String,
    pub families: Vec<CatalogFamily>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct OperationEntry {
    pub id: String,
    pub created_at: String,
    pub kind: String,
    pub scope: String,
    pub status: String,
    pub path: PathBuf,
    pub backup_path: Option<PathBuf>,
    #[serde(default)]
    pub sha256: String,
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppPaths {
    pub root: PathBuf,
    pub database: PathBuf,
    pub catalog_cache: PathBuf,
    pub downloads: PathBuf,
    pub archive: PathBuf,
    pub attachments: PathBuf,
}

impl AppPaths {
    pub fn new(root: PathBuf) -> Self {
        Self {
            database: root.join("fontmanager3.sqlite3"),
            catalog_cache: root.join("reference-v3.json"),
            downloads: root.join("v3/downloads"),
            archive: root.join("v3/archive"),
            attachments: root.join("v3/attachments"),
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
                    .join("FontManager")
            });
        Self::new(base)
    }

    pub fn ensure(&self) -> anyhow::Result<()> {
        for dir in [
            &self.root,
            &self.downloads,
            &self.archive,
            &self.attachments,
        ] {
            std::fs::create_dir_all(dir)?;
        }
        Ok(())
    }
}
