//! Official, revision-pinned font catalogs and evidence-producing downloads.
//! Network operations block: call refresh/download on the application's worker.

mod catalog;
mod download;
mod research;
pub use research::{
    SourceResearchBundle, SourceResearchCheck, SourceResearchDiscovery, SourceResearchEntry,
    SourceResearchHttpResponse, SourceResearchProgress, SourceResearchQueue, SourceResearchRecord,
    SourceResearchReport, SourceResearchState, SourceResearchTransport, bundled_source_research,
};
mod references;
pub use references::{SourceReference, SourceReferenceCatalog};
mod verification;
pub use verification::{FontVerification, FontVerificationCandidate};
mod transport;
mod trust;

use anyhow::{Context, Result, ensure};
use font_core::model::{AppPaths, CatalogFamily, FontFace};
use std::{
    fs,
    io::{Cursor, Read},
    sync::{Arc, Mutex, atomic::AtomicBool},
};

/// External boundary for revision-pinned font and license assets. Production
/// callers use `Sources::new`, whose HTTPS client rejects redirects. An injected
/// transport must provide the complete response body; trust, limits, hashes,
/// license validation and publication still run inside Sources.
pub trait OfficialFontTransport: Send + Sync {
    fn fetch(&self, url: &str, cancel: &AtomicBool, maximum: u64) -> Result<Vec<u8>>;
}

/// Progress for the file identified by message. received resets for each file;
/// unknown Content-Length remains None. Final progress covers the whole family.
#[derive(Clone, Debug)]
pub struct DownloadProgress {
    pub message: String,
    pub received: u64,
    pub total: Option<u64>,
}

#[derive(Clone)]
pub struct Sources {
    paths: AppPaths,
    client: reqwest::blocking::Client,
    asset_transport: Option<Arc<dyn OfficialFontTransport>>,
    snapshots: Arc<Mutex<Option<catalog::CachedSnapshot>>>,
    research_lock: Arc<Mutex<()>>,
}

impl Sources {
    /// Initializes only application-owned storage and a certificate-validating
    /// HTTPS client. Does not fetch, install, uninstall or change system fonts.
    pub fn new(mut paths: AppPaths) -> Result<Self> {
        fs::create_dir_all(&paths.root).context("cannot create app data directory")?;
        paths.root = paths.root.canonicalize()?;
        fs::create_dir_all(&paths.downloads).context("cannot create app download directory")?;
        paths.downloads = paths.downloads.canonicalize()?;
        ensure!(
            paths.downloads.starts_with(&paths.root) && paths.downloads != paths.root,
            "download directory must be inside app data directory"
        );
        Ok(Self {
            paths,
            client: transport::client()?,
            asset_transport: None,
            snapshots: Arc::new(Mutex::new(None)),
            research_lock: Arc::new(Mutex::new(())),
        })
    }

    /// Supplies the external asset transport while preserving all catalog and
    /// evidence checks. Useful for deterministic offline API integrations.
    pub fn with_transport(
        paths: AppPaths,
        transport: Arc<dyn OfficialFontTransport>,
    ) -> Result<Self> {
        let mut sources = Self::new(paths)?;
        sources.asset_transport = Some(transport);
        Ok(sources)
    }

    fn asset_response(
        &self,
        url: &str,
        cancel: &AtomicBool,
        maximum: u64,
    ) -> Result<(Box<dyn Read>, Option<u64>)> {
        transport::check_cancel(cancel)?;
        trust::validate_request_url(url)?;
        if let Some(transport) = &self.asset_transport {
            let bytes = transport.fetch(url, cancel, maximum)?;
            transport::check_cancel(cancel)?;
            ensure!(
                bytes.len() as u64 <= maximum,
                "official response exceeds size limit"
            );
            let length = bytes.len() as u64;
            Ok((Box::new(Cursor::new(bytes)), Some(length)))
        } else {
            let response = transport::response(&self.client, url, cancel, maximum)?;
            let length = response.content_length();
            Ok((Box::new(response), length))
        }
    }

    fn asset_bytes(&self, url: &str, cancel: &AtomicBool, maximum: u64) -> Result<Vec<u8>> {
        let (mut response, expected) = self.asset_response(url, cancel, maximum)?;
        let mut bytes = Vec::new();
        let mut block = [0; 32 * 1024];
        loop {
            transport::check_cancel(cancel)?;
            let read = response
                .read(&mut block)
                .context("official response interrupted")?;
            if read == 0 {
                break;
            }
            ensure!(
                bytes.len() as u64 + read as u64 <= maximum,
                "official response exceeds size limit"
            );
            bytes.extend_from_slice(&block[..read]);
        }
        transport::check_cancel(cancel)?;
        ensure!(
            expected.is_none_or(|n| n == bytes.len() as u64),
            "official response was truncated"
        );
        Ok(bytes)
    }

    /// Finds name-based candidates only within the official pinned catalog. A
    /// candidate is not a license verdict or a byte match; download/comparison is
    /// a separate explicit action. No local font bytes are uploaded.
    pub fn lookup(&self, face: &FontFace, cancel: &AtomicBool) -> Result<Vec<CatalogFamily>> {
        transport::check_cancel(cancel)?;
        let names: Vec<_> = [&face.family, &face.full_name, &face.postscript_name]
            .into_iter()
            .map(|s| catalog::normalize(s))
            .filter(|s| !s.is_empty())
            .collect();
        let mut matches = Vec::new();
        let snapshot = self.snapshot()?;
        for family in &snapshot.families {
            transport::check_cancel(cancel)?;
            let normalized = catalog::normalize(&family.name);
            let exact = names.iter().any(|n| n == &normalized);
            let prefix = names
                .iter()
                .any(|n| n.len() >= 5 && (n.starts_with(&normalized) || normalized.starts_with(n)));
            let chinese = names.iter().any(|n| {
                (n.contains("思源黑体") || n.starts_with("sourcehansans"))
                    && family.id.starts_with("adobe-fonts/source-han-sans:")
                    || (n.contains("思源宋体") || n.starts_with("sourcehanserif"))
                        && family.id.starts_with("adobe-fonts/source-han-serif:")
                    || (n.contains("霞鹜文楷") || n.starts_with("lxgwwenkai"))
                        && family.id.starts_with("lxgw/LxgwWenKai:")
                    || n.starts_with("notosanscjk")
                        && family.id.starts_with("notofonts/noto-cjk:Sans/")
                    || n.starts_with("notoserifcjk")
                        && family.id.starts_with("notofonts/noto-cjk:Serif/")
            });
            if exact || prefix || chinese {
                matches.push((!exact, family.clone()));
            }
        }
        matches.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.name.cmp(&b.1.name)));
        Ok(matches.into_iter().map(|(_, f)| f).collect())
    }
}

#[cfg(test)]
mod tests;
