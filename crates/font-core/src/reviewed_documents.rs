//! Exact full-document allowlist curated from the pinned official catalog.
//! This is deliberately separate from permissive text/header recognition.

use crate::model::LicenseKind;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{collections::HashMap, sync::OnceLock};

const REVIEW: &str = include_str!("../../../assets/license-documents-reviewed.json");
const CATALOG: &[u8] = include_bytes!("../../../assets/catalog-official.json");

#[derive(Deserialize)]
struct Review {
    schema_version: u32,
    hash_algorithm: String,
    catalog_sha256: String,
    documents: Vec<Document>,
}

#[derive(Deserialize)]
struct Document {
    url: String,
    repository: String,
    revision: String,
    path: String,
    kind: LicenseKind,
    sha256_trimmed: String,
}

fn hex_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn compile_review(text: &str, catalog: &[u8]) -> Option<HashMap<String, LicenseKind>> {
    let review: Review = serde_json::from_str(text).ok()?;
    if review.schema_version != 1
        || review.hash_algorithm != "sha256(utf8(text.trim()))"
        || review.catalog_sha256 != format!("{:x}", Sha256::digest(catalog))
        || review.documents.is_empty()
    {
        return None;
    }
    let mut by_digest = HashMap::new();
    for document in review.documents {
        if !matches!(
            document.kind,
            LicenseKind::OfL | LicenseKind::Apache2 | LicenseKind::Ufl
        ) || !hex_digest(&document.sha256_trimmed)
            || document.sha256_trimmed != document.sha256_trimmed.to_ascii_lowercase()
            || document.revision.len() != 40
            || !document.revision.bytes().all(|b| b.is_ascii_hexdigit())
            || !matches!(
                document.repository.as_str(),
                "google/fonts"
                    | "notofonts/noto-cjk"
                    | "adobe-fonts/source-han-sans"
                    | "adobe-fonts/source-han-serif"
                    | "lxgw/LxgwWenKai"
            )
            || document.path.is_empty()
            || document.path.contains(['\\', '?', '#', '%'])
            || document
                .path
                .split('/')
                .any(|p| p.is_empty() || p == "." || p == "..")
            || document.url
                != format!(
                    "https://raw.githubusercontent.com/{}/{}/{}",
                    document.repository, document.revision, document.path
                )
        {
            return None;
        }
        match by_digest.insert(document.sha256_trimmed, document.kind) {
            Some(previous) if previous != document.kind => return None,
            _ => {}
        }
    }
    Some(by_digest)
}

pub(crate) fn classify(text: &str) -> Option<LicenseKind> {
    static INDEX: OnceLock<HashMap<String, LicenseKind>> = OnceLock::new();
    let by_digest = INDEX.get_or_init(|| compile_review(REVIEW, CATALOG).unwrap_or_default());
    by_digest
        .get(&format!("{:x}", Sha256::digest(text.trim().as_bytes())))
        .copied()
}

#[cfg(test)]
mod tests {
    use super::{CATALOG, REVIEW, classify, compile_review};
    use crate::model::LicenseKind;
    use sha2::{Digest, Sha256};

    fn review(document: &str, kind: &str) -> serde_json::Value {
        serde_json::json!({
            "schema_version": 1,
            "hash_algorithm": "sha256(utf8(text.trim()))",
            "catalog_sha256": format!("{:x}", Sha256::digest(b"catalog")),
            "documents": [{
                "url": format!("https://raw.githubusercontent.com/google/fonts/{}/ofl/example/OFL.txt", "a".repeat(40)),
                "repository": "google/fonts",
                "revision": "a".repeat(40),
                "path": "ofl/example/OFL.txt",
                "kind": kind,
                "sha256_trimmed": format!("{:x}", Sha256::digest(document.trim().as_bytes()))
            }]
        })
    }

    #[test]
    fn shipped_review_matches_catalog_and_contains_substantial_coverage() {
        let index =
            compile_review(REVIEW, CATALOG).expect("curated review must bind bundled catalog");
        assert!(
            index.len() >= 1000,
            "review cannot silently regress to a few known authors"
        );
    }

    #[test]
    fn review_must_match_catalog_and_full_document_bytes() {
        let source = review("Copyright Example\r\nComplete license", "OfL");
        let index = compile_review(&source.to_string(), b"catalog").unwrap();
        assert_eq!(index.len(), 1);
        assert!(compile_review(&source.to_string(), b"changed catalog").is_none());
        let digest = |s: &str| format!("{:x}", Sha256::digest(s.trim().as_bytes()));
        assert_eq!(
            index.get(&digest("  Copyright Example\r\nComplete license\n")),
            Some(&LicenseKind::OfL)
        );
        assert!(!index.contains_key(&digest("Copyright Example\nComplete license")));
        assert!(!index.contains_key(&digest(
            "Copyright Example\r\nComplete license\nAn additional agreement is required."
        )));
        assert!(!index.contains_key(&digest("Copyright Example\r\nChanged license")));
        assert_eq!(classify("Copyright Example\r\nComplete license"), None);
    }

    #[test]
    fn conflicting_kinds_or_unsafe_provenance_invalidate_review() {
        let mut source = review("text", "OfL");
        let mut duplicate = source["documents"][0].clone();
        duplicate["kind"] = "Apache2".into();
        source["documents"].as_array_mut().unwrap().push(duplicate);
        assert!(compile_review(&source.to_string(), b"catalog").is_none());
        for (field, value) in [
            ("kind", "Unknown"),
            ("repository", "attacker/fonts"),
            ("revision", "main"),
            ("path", "ofl/../OFL.txt"),
            (
                "url",
                "https://raw.githubusercontent.com.attacker.example/file",
            ),
        ] {
            let mut source = review("text", "OfL");
            source["documents"][0][field] = value.into();
            assert!(
                compile_review(&source.to_string(), b"catalog").is_none(),
                "{field}"
            );
        }
    }
}
