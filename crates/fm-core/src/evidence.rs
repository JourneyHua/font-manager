use crate::{AttestationKind, CatalogIndex, FontFace, Project, VerifyStatus, project::now};
use chrono::{Local, NaiveDate};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub enum Scope {
    Global,
    Client(String),
    Project(String),
    #[default]
    Unassigned,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Grant {
    pub hash: String,
    pub scope: Scope,
    pub kind: AttestationKind,
    pub purpose: String,
    pub expires: String,
    pub note: String,
    pub created: String,
    pub attachment: Option<PathBuf>,
}
impl Default for Grant {
    fn default() -> Self {
        Self {
            hash: String::new(),
            scope: Scope::Unassigned,
            kind: AttestationKind::PersonalOnly,
            purpose: String::new(),
            expires: String::new(),
            note: String::new(),
            created: now(),
            attachment: None,
        }
    }
}
impl Grant {
    pub fn expired(&self) -> bool {
        !self.expires.is_empty()
            && !NaiveDate::parse_from_str(&self.expires, "%Y-%m-%d")
                .is_ok_and(|d| d >= Local::now().date_naive())
    }
    pub fn applies(&self, p: Option<&Project>) -> bool {
        if self.expired()
            || (!self.purpose.is_empty() && !p.is_some_and(|p| p.draft.purpose == self.purpose))
        {
            return false;
        }
        match &self.scope {
            Scope::Global => true,
            Scope::Unassigned => false,
            Scope::Project(id) => p.is_some_and(|p| &p.id == id),
            Scope::Client(c) => !c.is_empty() && p.is_some_and(|p| &p.draft.client == c),
        }
    }
}
#[derive(Clone, Debug)]
pub struct Evidence {
    pub links: Vec<crate::provenance::Link>,
    pub source: VerifyStatus,
    pub references: Vec<usize>,
    pub matches: Vec<(usize, usize)>,
    pub applicable: Vec<usize>,
    pub conflict: bool,
}
impl Evidence {
    pub fn grade(&self) -> char {
        match self.source {
            VerifyStatus::VerifiedOfficial => 'A',
            VerifyStatus::OfficialListing => 'B',
            VerifyStatus::Pending => '?',
            VerifyStatus::ReferenceMatch => 'C',
            _ => 'D',
        }
    }
}
pub fn explain(
    catalog: &CatalogIndex,
    f: &FontFace,
    verified: bool,
    grants: &[Grant],
    project: Option<&Project>,
) -> Evidence {
    let references = catalog.references(f);
    let links = catalog.suggestions(f, verified);
    let first = links.first().map(|l| l.grade);
    let matches = if verified {
        catalog.matches(&f.sha256)
    } else {
        vec![]
    };
    let applicable: Vec<_> = grants
        .iter()
        .enumerate()
        .filter_map(|(i, g)| (verified && g.hash == f.sha256 && g.applies(project)).then_some(i))
        .collect();
    let personal = applicable
        .iter()
        .any(|&i| grants[i].kind == AttestationKind::PersonalOnly);
    let commercial = applicable
        .iter()
        .any(|&i| grants[i].kind != AttestationKind::PersonalOnly);
    let terms = format!("{} {} {}", f.license_text, f.license_url, f.copyright).to_lowercase();
    let open = [
        "sil open font license",
        "openfontlicense.org",
        "scripts.sil.org/ofl",
        "apache license",
        "ubuntu font licence",
    ]
    .iter()
    .any(|s| terms.contains(s));
    let restricted = [
        "personal use only",
        "non-commercial use only",
        "仅限个人",
        "禁止商用",
    ]
    .iter()
    .any(|s| terms.contains(s));
    let vendor = f.manufacturer.to_lowercase();
    let conflict = (personal && commercial)
        || (restricted && (open || commercial || !matches.is_empty() || first == Some('A')))
        || matches
            .windows(2)
            .any(|m| catalog.family(m[0].0).license_kind != catalog.family(m[1].0).license_kind);
    let source = if !verified {
        VerifyStatus::Pending
    } else if !matches.is_empty() || first == Some('A') {
        VerifyStatus::VerifiedOfficial
    } else if first == Some('B') {
        VerifyStatus::OfficialListing
    } else if !references.is_empty() || !links.is_empty() {
        VerifyStatus::ReferenceMatch
    } else if open {
        VerifyStatus::EmbeddedOpenHint
    } else if restricted
        || [
            "microsoft",
            "monotype",
            "adobe",
            "founder",
            "方正",
            "汉仪",
            "hanyi",
            "linotype",
            "esri",
            "华康",
            "中易",
            "apple",
        ]
        .iter()
        .any(|s| vendor.contains(s))
    {
        VerifyStatus::CommercialSystem
    } else {
        VerifyStatus::Unknown
    };
    Evidence {
        links,
        source,
        references,
        matches,
        applicable,
        conflict,
    }
}
