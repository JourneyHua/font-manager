pub mod catalog;
pub mod model;
pub mod scan;
pub mod store;

pub use catalog::{
    CatalogIndex, InstalledLookup, VerificationResult, VerifiedMatch, build_lookup_url,
};
pub use model::*;
pub use scan::{ScanReport, scan_paths};
pub use store::Store;
