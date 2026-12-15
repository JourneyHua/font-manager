//! Cross-user evidence. A public product listing can identify a distribution,
//! but only an independently obtained file digest can establish byte identity.
use crate::{CatalogIndex, FontFace, Library, catalog::normalize, evidence, scan};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Directory {
    pub checked: String,
    pub revision: u64,
    pub channels: Vec<Channel>,
    pub releases: Vec<Release>,
}
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Channel {
    pub label: String,
    pub source: String,
    pub terms: String,
    pub note: String,
    pub names: Vec<String>,
    pub prefix: Vec<String>,
    pub suffix: Vec<String>,
    pub vendor: Vec<String>,
    pub listing: Vec<[String; 4]>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Release {
    pub label: String,
    pub version: String,
    pub date: String,
    pub source: String,
    pub url: String,
    pub license: String,
    pub document: String,
    #[serde(default)]
    pub archive: String,
    #[serde(default)]
    pub document_member: String,
    #[serde(default)]
    pub encoding: String,
    pub files: Vec<(String, String)>,
}
#[derive(Clone, Debug, Serialize)]
pub struct Link {
    pub label: String,
    pub url: String,
    pub terms: String,
    pub reason: String,
    pub note: String,
    pub grade: char,
}
#[derive(Default)]
pub(crate) struct Lookup {
    files: HashMap<String, Vec<(usize, usize)>>,
    names: HashMap<String, Vec<usize>>,
    patterns: Vec<usize>,
    exact: HashMap<String, (usize, usize)>,
}
impl Lookup {
    pub fn build(d: &Directory) -> Self {
        let mut index = Self::default();
        for (i, c) in d.channels.iter().enumerate() {
            for (j, row) in c.listing.iter().enumerate() {
                for key in [&row[0], &row[1]] {
                    let entries = index.names.entry(normalize(key)).or_default();
                    if entries.last() != Some(&i) {
                        entries.push(i);
                    }
                }
                index
                    .files
                    .entry(row[2].to_lowercase())
                    .or_default()
                    .push((i, j));
            }
            for n in &c.names {
                index.names.entry(normalize(n)).or_default().push(i);
            }
            if !c.prefix.is_empty() || !c.suffix.is_empty() {
                index.patterns.push(i);
            }
        }
        for (i, r) in d.releases.iter().enumerate() {
            for (j, (_, sha)) in r.files.iter().enumerate() {
                index.exact.insert(sha.clone(), (i, j));
            }
        }
        index
    }
}
fn version(s: &str) -> &str {
    s.trim()
        .trim_start_matches(['V', 'v'])
        .trim_start_matches("ersion")
        .trim()
        .split(|c: char| !c.is_ascii_digit() && c != '.')
        .next()
        .unwrap_or_default()
}
impl CatalogIndex {
    pub fn suggestions(&self, f: &FontFace, verified: bool) -> Vec<Link> {
        let d = &self.snapshot.provenance;
        let idx = &self.lookup;
        let mut links = Vec::new();
        if verified && let Some(&(i, j)) = idx.exact.get(&f.sha256) {
            let r = &d.releases[i];
            links.push(Link {
                label: format!("{} · {}", r.label, r.version),
                url: r.source.clone(),
                terms: r.license.clone(),
                grade: 'A',
                reason: format!("SHA-256 相同 · {} · {}", r.date, r.files[j].0),
                note: if r.archive.is_empty() {
                    "原始文件地址和许可摘要见来源包".to_owned()
                } else {
                    format!("发行压缩包 SHA-256 {}", r.archive)
                },
            });
        }
        let names: Vec<_> = std::iter::once(&f.family)
            .chain(&f.aliases)
            .chain([&f.full_name])
            .map(|n| normalize(n))
            .filter(|n| !n.is_empty())
            .collect();
        let mut add = |c: &Channel, grade: char, reason: String| {
            if links.iter().any(|l| l.url == c.source && l.grade <= grade) {
                return;
            }
            links.retain(|l| l.url != c.source);
            links.push(Link {
                label: c.label.clone(),
                url: c.source.clone(),
                terms: c.terms.clone(),
                reason,
                note: c.note.clone(),
                grade,
            });
        };
        let filename = f
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase();
        for &(i, j) in idx.files.get(&filename).into_iter().flatten() {
            let c = &d.channels[i];
            let [family, name, file, v] = &c.listing[j];
            if !names.contains(&normalize(family)) && !names.contains(&normalize(name)) {
                continue;
            }
            let equal = version(&f.version) == v;
            add(
                c,
                if equal { 'B' } else { 'C' },
                format!(
                    "{name} · {file} · 清单版本 {v} · {}",
                    if equal {
                        "名称、文件名及版本相符"
                    } else {
                        "本地版本与清单未匹配"
                    }
                ),
            );
        }
        for n in &names {
            for &i in idx.names.get(n).into_iter().flatten() {
                let c = &d.channels[i];
                let producer = c
                    .vendor
                    .iter()
                    .any(|v| v.eq_ignore_ascii_case(f.manufacturer.trim()));
                add(
                    c,
                    if producer { 'B' } else { 'C' },
                    if producer {
                        "官方产品名和厂商声明相符"
                    } else {
                        "名称或别名线索"
                    }
                    .into(),
                );
            }
        }
        let lower = f.family.to_lowercase();
        for &i in &idx.patterns {
            let c = &d.channels[i];
            if c.prefix
                .iter()
                .any(|p| lower.starts_with(&p.to_lowercase()))
                || c.suffix.iter().any(|s| lower.ends_with(&s.to_lowercase()))
            {
                add(c, 'C', "系列名称线索，需向厂商核实".into());
            }
        }
        links.sort_by_key(|l| l.grade);
        links
    }
    pub fn inventory(&self, lib: &Library) -> serde_json::Value {
        let mut counts = BTreeMap::new();
        let mut families = Vec::new();
        for ids in lib.groups.values() {
            let mut best = 'D';
            let mut members = vec![];
            for id in ids {
                let f = &lib.faces[id];
                let ev = evidence::explain(self, f, true, &[], None);
                let grade = ev.grade();
                best = best.min(grade);
                let mut links = ev.links;
                for (i, j) in ev.matches {
                    let fam = self.family(i);
                    links.insert(
                        0,
                        Link {
                            grade: 'A',
                            label: fam.name.clone(),
                            url: fam.source_url.clone(),
                            terms: fam.license_url.clone(),
                            reason: format!("SHA-256 相同 · {}", fam.files[j].path),
                            note: fam.license_summary.clone(),
                        },
                    );
                }
                for i in ev.references {
                    let fam = self.family(i);
                    if !links.iter().any(|l| l.url == fam.source_url) {
                        links.push(Link {
                            grade: 'C',
                            label: fam.name.clone(),
                            url: fam.source_url.clone(),
                            terms: fam.license_url.clone(),
                            reason: "发行目录同名候选".into(),
                            note: "请核对版本与字重".into(),
                        });
                    }
                }
                let local_receipts: Vec<_> = self
                    .cached
                    .values()
                    .filter(|item| item.receipt.sha256 == f.sha256)
                    .map(|item| &item.receipt)
                    .collect();
                let duplicate_version = ids.iter().any(|other| {
                    let g = &lib.faces[other];
                    g.sha256 != f.sha256 && g.subfamily == f.subfamily && g.weight == f.weight
                });
                members.push(serde_json::json!({"face":f,"locations":lib.locations[&f.sha256],"grade":grade,"sources":links,"acquisition":local_receipts,"same_style_conflict":duplicate_version}));
            }
            *counts.entry(best).or_insert(0usize) += 1;
            families.push(serde_json::json!({"name":lib.faces[&ids[0]].family,"best_grade":best,"members":members}));
        }
        serde_json::json!({"catalog":self.snapshot.snapshot_id,"as_of":self.snapshot.provenance.checked,"created":crate::project::now(),"files":lib.locations.values().map(Vec::len).sum::<usize>(),"faces":lib.faces.len(),"family_counts":counts,"families":families,"issues":lib.issues,"offline":lib.offline})
    }
}
pub fn audit(
    paths: &crate::AppPaths,
    roots: Vec<(std::path::PathBuf, crate::FontOrigin)>,
) -> anyhow::Result<serde_json::Value> {
    let mut catalog = CatalogIndex::load(paths)?;
    catalog.restore_downloads(paths)?;
    let scan = scan::scan_paths(&roots, &std::sync::atomic::AtomicBool::new(false));
    let mut lib = Library {
        issues: scan.issues,
        ..Default::default()
    };
    lib.extend(scan.faces);
    lib.offline = roots
        .into_iter()
        .filter_map(|(p, _)| (!p.exists()).then_some(p))
        .collect();
    Ok(catalog.inventory(&lib))
}
