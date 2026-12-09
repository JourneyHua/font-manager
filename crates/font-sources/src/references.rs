use crate::{Sources, transport};
use anyhow::{Context, Result, ensure};
use font_core::model::FontFace;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    sync::{OnceLock, atomic::AtomicBool},
};

const BUNDLED: &str = include_str!("../../../assets/local-reference-catalog.json");
static BUNDLED_CATALOG: OnceLock<std::result::Result<SourceReferenceCatalog, String>> =
    OnceLock::new();

fn bundled() -> Result<&'static SourceReferenceCatalog> {
    BUNDLED_CATALOG
        .get_or_init(|| {
            SourceReferenceCatalog::from_json(BUNDLED).map_err(|error| format!("{error:#}"))
        })
        .as_ref()
        .map_err(|error| anyhow::anyhow!("{error}"))
}

/// Rights-holder reading material associated with a family name, optionally
/// narrowed by manufacturer metadata. This is not file provenance, binary
/// identity, a purchase receipt, or LicenseEvidence, and grants no license status.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SourceReference {
    pub id: String,
    pub label: String,
    pub kind: String,
    pub family_aliases: Vec<String>,
    pub manufacturer_contains: Vec<String>,
    pub source_urls: Vec<String>,
    pub license_urls: Vec<String>,
    pub summary: String,
    pub conditions: Vec<String>,
    pub checked_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ReferenceCatalogData {
    schema_version: u32,
    revision: String,
    references: Vec<SourceReference>,
}

/// A read-only catalog of reference documents. Querying this catalog cannot
/// acquire font bytes or produce trusted LicenseEvidence. Sources always uses
/// its embedded catalog; this parser is available for offline reference tools.
#[derive(Clone, Debug)]
pub struct SourceReferenceCatalog {
    data: ReferenceCatalogData,
    content_sha256: String,
}

fn normalized(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

impl SourceReferenceCatalog {
    pub fn from_json(json: &str) -> Result<Self> {
        ensure!(
            json.len() <= 8 * 1024 * 1024,
            "reference catalog exceeds size limit"
        );
        let data: ReferenceCatalogData =
            serde_json::from_str(json).context("invalid reference catalog")?;
        ensure!(
            data.schema_version == 1
                && !data.revision.trim().is_empty()
                && data.references.len() <= 20_000,
            "unsupported reference catalog format or size"
        );
        let mut ids = BTreeSet::new();
        for reference in &data.references {
            ensure!(
                !reference.id.trim().is_empty()
                    && ids.insert(&reference.id)
                    && !reference.label.trim().is_empty()
                    && !reference.kind.trim().is_empty()
                    && !reference.family_aliases.is_empty()
                    && reference
                        .family_aliases
                        .iter()
                        .all(|alias| !normalized(alias).is_empty())
                    && reference
                        .manufacturer_contains
                        .iter()
                        .all(|value| !normalized(value).is_empty())
                    && !reference.source_urls.is_empty(),
                "duplicate or malformed source reference"
            );
            chrono::NaiveDate::parse_from_str(&reference.checked_at, "%Y-%m-%d")
                .context("source reference lacks a valid checked_at date")?;
            for link in reference.source_urls.iter().chain(&reference.license_urls) {
                let url = url::Url::parse(link).context("invalid reference URL")?;
                ensure!(
                    url.scheme() == "https"
                        && url.host_str().is_some()
                        && url.username().is_empty()
                        && url.password().is_none(),
                    "source references require HTTPS reading links without credentials"
                );
            }
        }
        Ok(Self {
            data,
            content_sha256: format!("{:x}", Sha256::digest(json.as_bytes())),
        })
    }

    /// Includes the complete embedded content hash, so changing a rule also
    /// invalidates callers caches when its human-readable revision is unchanged.
    pub fn revision(&self) -> String {
        format!("{}:{}", self.data.revision, self.content_sha256)
    }

    /// Matches only the complete family alias, ignoring case and repeated
    /// whitespace. A nonempty manufacturer list is an additional requirement;
    /// it never matches a different family or authenticates the local font.
    pub fn query(&self, face: &FontFace, cancel: &AtomicBool) -> Result<Vec<SourceReference>> {
        transport::check_cancel(cancel)?;
        let family = normalized(&face.family);
        let manufacturer = normalized(&face.manufacturer);
        let mut matches = Vec::new();
        if !family.is_empty() {
            for reference in &self.data.references {
                transport::check_cancel(cancel)?;
                let alias_matches = reference
                    .family_aliases
                    .iter()
                    .any(|alias| normalized(alias) == family);
                let manufacturer_matches = reference.manufacturer_contains.is_empty()
                    || reference
                        .manufacturer_contains
                        .iter()
                        .any(|value| manufacturer.contains(&normalized(value)));
                if alias_matches && manufacturer_matches {
                    matches.push(reference.clone());
                }
            }
        }
        transport::check_cancel(cancel)?;
        Ok(matches)
    }
}

impl Sources {
    /// Queries the bundled supplemental reading catalog without network access.
    /// References remain separate from both the official binary catalog and all
    /// LicenseEvidence; they cannot upgrade a font to VerifiedOpen.
    pub fn query_references(
        &self,
        face: &FontFace,
        cancel: &AtomicBool,
    ) -> Result<Vec<SourceReference>> {
        transport::check_cancel(cancel)?;
        bundled()?.query(face, cancel)
    }

    pub fn reference_catalog_revision(&self) -> Result<String> {
        Ok(bundled()?.revision())
    }
}
