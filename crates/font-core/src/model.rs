use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum FontOrigin {
    UserInstalled,
    SystemInstalled,
    #[default]
    Folder,
    Downloaded,
}
impl FontOrigin {
    pub fn label(self) -> &'static str {
        match self {
            Self::UserInstalled => "当前用户",
            Self::SystemInstalled => "全局安装",
            Self::Folder => "自选文件",
            Self::Downloaded => "已下载",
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
    pub postscript_name: String,
    pub version: String,
    pub manufacturer: String,
    pub license_text: Option<String>,
    pub license_url: Option<String>,
    pub embedding_flags: Option<u16>,
    pub sha256: String,
    pub origin: FontOrigin,
    pub format: String,
    pub glyph_count: u16,
    pub is_variable: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum LicenseKind {
    OfL,
    Apache2,
    Ufl,
    Proprietary,
    #[default]
    Unknown,
}
impl LicenseKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::OfL => "OFL-1.1",
            Self::Apache2 => "Apache-2.0",
            Self::Ufl => "UFL-1.0",
            Self::Proprietary => "专有许可",
            Self::Unknown => "待核实",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CatalogFile {
    pub path: String,
    pub download_url: String,
    pub style: String,
    pub sha256: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CatalogFamily {
    pub id: String,
    pub name: String,
    pub category: String,
    pub designer: String,
    pub subsets: Vec<String>,
    pub source_url: String,
    pub license_kind: LicenseKind,
    pub license_url: String,
    pub license_text: Option<String>,
    pub files: Vec<CatalogFile>,
    pub commit: Option<String>,
    pub updated_at: String,
}
impl CatalogFamily {
    pub fn is_chinese(&self) -> bool {
        self.subsets
            .iter()
            .any(|subset| subset.starts_with("chinese"))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LicenseEvidence {
    pub sha256: String,
    pub family: String,
    pub file_path: PathBuf,
    pub source_url: String,
    pub download_url: String,
    pub revision: String,
    pub license_kind: LicenseKind,
    pub license_text: String,
    pub acquired_at: String,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum LicenseStatus {
    VerifiedOpen,
    InferredOpen,
    NeedsEntitlement,
    Conflict,
    Unknown,
}
impl LicenseStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::VerifiedOpen => "开放许可证据已匹配",
            Self::InferredOpen => "疑似开放许可",
            Self::NeedsEntitlement => "需核实个人授权",
            Self::Conflict => "信息冲突",
            Self::Unknown => "待核实",
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LicenseAssessment {
    pub status: LicenseStatus,
    pub kind: LicenseKind,
    pub reasons: Vec<String>,
    pub source_url: Option<String>,
    pub conditions: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppPaths {
    pub root: PathBuf,
    pub database: PathBuf,
    pub downloads: PathBuf,
    pub backups: PathBuf,
}
impl AppPaths {
    pub fn new(root: PathBuf) -> Self {
        Self {
            database: root.join("library.sqlite3"),
            downloads: root.join("downloads"),
            backups: root.join("backups"),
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
        for p in [&self.root, &self.downloads, &self.backups] {
            std::fs::create_dir_all(p)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod catalog_language_tests {
    use super::*;
    #[test]
    fn chinese_filter_uses_language_subsets_not_small_caps_names() {
        let mut family = CatalogFamily {
            id: String::new(),
            name: "Alegreya Sans SC".into(),
            category: String::new(),
            designer: String::new(),
            subsets: vec!["latin".into()],
            source_url: String::new(),
            license_kind: LicenseKind::Unknown,
            license_url: String::new(),
            license_text: None,
            files: vec![],
            commit: None,
            updated_at: String::new(),
        };
        assert!(!family.is_chinese());
        family.name = "Noto Sans SC".into();
        assert!(
            !family.is_chinese(),
            "a name alone must not establish character coverage"
        );
        family.subsets.push("chinese-simplified".into());
        assert!(family.is_chinese());
        family.name = "任意中文家族名称".into();
        family.subsets = vec!["chinese-traditional".into()];
        assert!(family.is_chinese());
    }
}
