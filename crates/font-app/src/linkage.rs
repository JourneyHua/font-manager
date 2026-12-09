//! Pure cross-page family identity, physical-file grouping, and installation state.
//!
//! Build from the current scan and the current trusted Sources catalog. Evidence
//! is bound to the exact immutable revision, source URL and official file URL;
//! names and license labels alone never prove that bytes are installed. No disk,
//! database, network, or platform installation APIs are called by this module.
use font_core::{CatalogFamily, CatalogFile, FontFace, FontOrigin, LicenseEvidence};
use font_sources::FontVerificationCandidate;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum JumpTarget {
    LocalFace { face_id: String },
    CatalogFamily { family_id: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelationState {
    Unrelated,
    SimilarFamily,
    SameFamily,
    DifferentStyle,
    DifferentVariable,
    DifferentVersion,
    ExactAvailable,
    PartialInstalled,
    ExactInstalled,
}
impl RelationState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unrelated => "尚未关联",
            Self::SimilarFamily => "近似家族 · 仅供参考",
            Self::SameFamily => "同家族 · 尚未确认同版",
            Self::DifferentStyle => "同家族 · 样式不同",
            Self::DifferentVariable => "同家族 · 静态/可变不同",
            Self::DifferentVersion => "同家族 · 版本不同",
            Self::ExactAvailable => "同版文件 · 尚未安装",
            Self::PartialInstalled => "部分文件已确切安装",
            Self::ExactInstalled => "已确切安装",
        }
    }
}

/// Independent differences are retained even when a row has one primary label.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FaceDifferences {
    pub family_changed: bool,
    pub style_changed: bool,
    pub variable_changed: bool,
    pub version_changed: bool,
    pub collection_changed: bool,
    pub bytes_differ: Option<bool>,
}

#[derive(Clone, Debug)]
#[allow(
    dead_code,
    reason = "structured cross-page identity available to each view/acceptance"
)]
pub struct LocalFaceEntry {
    pub face_id: String,
    pub family: String,
    pub subfamily: String,
    pub version: String,
    pub is_variable: bool,
    pub origin: FontOrigin,
    pub path: PathBuf,
    pub sha256: String,
    pub face_index: u32,
    pub format: String,
    pub is_collection: bool,
    pub distribution_regions: Vec<font_core::distribution::DistributionRegion>,
    pub description: String,
}

/// A physical path and scope, not a hash: equal bytes in user and system fonts
/// remain separate installations. A TTC can also affect other family groups.
#[derive(Clone, Debug)]
#[allow(
    dead_code,
    reason = "structured cross-page identity available to each view/acceptance"
)]
pub struct PhysicalFileGroup {
    pub id: String,
    pub path: PathBuf,
    pub sha256: String,
    pub origin: FontOrigin,
    pub is_collection: bool,
    pub face_ids: Vec<String>,
    pub families: Vec<String>,
    pub description: String,
}

#[derive(Clone, Debug)]
#[allow(
    dead_code,
    reason = "structured cross-page identity available to each view/acceptance"
)]
pub struct FamilyGroup {
    pub id: String,
    pub name: String,
    pub face_ids: Vec<String>,
    pub faces: Vec<LocalFaceEntry>,
    pub files: Vec<PhysicalFileGroup>,
    pub catalog_family_ids: Vec<String>,
    pub description: String,
}

#[derive(Clone, Debug)]
#[allow(
    dead_code,
    reason = "structured cross-page identity available to each view/acceptance"
)]
pub struct LocalCatalogLink {
    pub family_id: String,
    pub state: RelationState,
    pub differences: FaceDifferences,
    /// Eligibility for offering a separately validated replacement preparation;
    /// never authority to mutate, and never true for an unparsed candidate/TTC.
    pub default_replacement_compatible: bool,
    pub description: String,
    pub targets: Vec<JumpTarget>,
}

#[derive(Clone, Debug)]
#[allow(
    dead_code,
    reason = "structured cross-page identity available to each view/acceptance"
)]
pub struct LocalLink {
    pub face_id: String,
    pub group_id: String,
    pub catalog_links: Vec<LocalCatalogLink>,
    pub description: String,
    pub targets: Vec<JumpTarget>,
}

#[derive(Clone, Debug)]
#[allow(
    dead_code,
    reason = "structured cross-page identity available to each view/acceptance"
)]
pub struct CatalogFileLink {
    pub path: String,
    pub style: String,
    pub is_variable: Option<bool>,
    pub is_collection: bool,
    pub state: RelationState,
    pub exact_installed_face_ids: Vec<String>,
    pub related_face_ids: Vec<String>,
    pub description: String,
    pub targets: Vec<JumpTarget>,
}

#[derive(Clone, Debug)]
#[allow(
    dead_code,
    reason = "structured cross-page identity available to each view/acceptance"
)]
pub struct CatalogLink {
    pub family_id: String,
    pub state: RelationState,
    pub description: String,
    pub exact_installed_face_ids: Vec<String>,
    pub related_face_ids: Vec<String>,
    pub files: Vec<CatalogFileLink>,
    /// False only for an empty family or when every official physical file is
    /// proven installed. A name match never suppresses an installation offer.
    pub has_installable_files: bool,
    pub targets: Vec<JumpTarget>,
}

#[derive(Clone, Debug, Default)]
pub struct FamilyIndex {
    pub groups: Vec<FamilyGroup>,
    locals: BTreeMap<String, LocalLink>,
    catalogs: BTreeMap<String, CatalogLink>,
}

impl FamilyIndex {
    /// Lists and targets are deterministic under input reordering. Official
    /// faces must be current parsed cache/candidate faces; only SHA-bound ones
    /// are used. A same-byte local face is itself a parsed face-index witness
    /// when no official parsed copy is supplied. If official faces are supplied
    /// for those bytes, their face_index must agree as well.
    pub fn build(
        fonts: &[FontFace],
        catalog: &[CatalogFamily],
        evidence: &[LicenseEvidence],
        candidates: &[FontVerificationCandidate],
        official_faces: &[FontFace],
    ) -> Self {
        let mut result = Self::default();
        let mut ordered_fonts: Vec<_> = fonts.iter().collect();
        ordered_fonts.sort_by_key(|face| face_sort_key(face));
        for face in &ordered_fonts {
            result.locals.insert(
                face.id.clone(),
                LocalLink {
                    face_id: face.id.clone(),
                    group_id: group_id(&face.family, catalog),
                    catalog_links: Vec::new(),
                    description: String::new(),
                    targets: Vec::new(),
                },
            );
        }
        // Compare names once per local family; a catalog may contain thousands
        // of files, while only a handful can relate to a given local family.
        let mut fonts_by_name: BTreeMap<String, Vec<&FontFace>> = BTreeMap::new();
        let mut fonts_by_hash: BTreeMap<String, Vec<&FontFace>> = BTreeMap::new();
        for face in &ordered_fonts {
            fonts_by_name
                .entry(family_key(&face.family))
                .or_default()
                .push(face);
            if valid_hash(&face.sha256) {
                fonts_by_hash
                    .entry(face.sha256.to_ascii_lowercase())
                    .or_default()
                    .push(face);
            }
        }
        let mut ordered_catalog: Vec<_> = catalog.iter().collect();
        ordered_catalog.sort_by(|a, b| a.id.cmp(&b.id));
        for family in ordered_catalog {
            let mut named_faces: BTreeMap<String, &FontFace> = BTreeMap::new();
            for faces in fonts_by_name.values() {
                if name_relation(&faces[0].family, family) != RelationState::Unrelated {
                    for face in faces {
                        named_faces.insert(face.id.clone(), face);
                    }
                }
            }
            let mut files = Vec::new();
            let mut family_relations: BTreeMap<String, FaceRelation> = BTreeMap::new();
            let mut ordered_files: Vec<_> = family.files.iter().collect();
            ordered_files.sort_by(|a, b| a.path.cmp(&b.path));
            // Duplicate manifest paths must not inflate complete/partial counts.
            ordered_files.dedup_by(|a, b| a.path == b.path);
            for file in ordered_files {
                let hashes = bound_hashes(family, file, evidence, candidates);
                let mut parsed: Vec<_> = official_faces
                    .iter()
                    .filter(|face| {
                        valid_hash(&face.sha256)
                            && hashes.contains(&face.sha256.to_ascii_lowercase())
                    })
                    .collect();
                parsed.sort_by_key(|face| face_sort_key(face));
                let mut exact = Vec::new();
                let mut related = Vec::new();
                let mut best = RelationState::Unrelated;
                let mut eligible_faces = named_faces.clone();
                for hash in &hashes {
                    if let Some(faces) = fonts_by_hash.get(hash) {
                        for face in faces {
                            eligible_faces.insert(face.id.clone(), face);
                        }
                    }
                }
                for official in &parsed {
                    if let Some(faces) = fonts_by_name.get(&family_key(&official.family)) {
                        for face in faces {
                            eligible_faces.insert(face.id.clone(), face);
                        }
                    }
                }
                for face in eligible_faces.values() {
                    let relation = relate(face, family, file, &hashes, &parsed);
                    if relation.state == RelationState::Unrelated {
                        continue;
                    }
                    related.push(face.id.clone());
                    if relation.state == RelationState::ExactInstalled {
                        exact.push(face.id.clone());
                    }
                    best = better_state(best, relation.state);
                    family_relations
                        .entry(face.id.clone())
                        .and_modify(|previous| {
                            // Parsed metadata can establish version/style differences that
                            // a filename-only row cannot. A preceding italic file must not
                            // hide the later parsed regular comparison at the same rank.
                            if rank(relation.state) > rank(previous.state)
                                || (relation.state == previous.state
                                    && relation.parsed_comparison
                                    && !previous.parsed_comparison)
                            {
                                *previous = relation.clone();
                            }
                        })
                        .or_insert(relation);
                }
                sorted_unique(&mut exact);
                sorted_unique(&mut related);
                let state = if exact.is_empty() {
                    best
                } else {
                    RelationState::ExactInstalled
                };
                let is_collection = collection_path(Path::new(&file.path));
                let variable = if parsed.is_empty() {
                    declared_variable(file)
                } else {
                    let first = parsed[0].is_variable;
                    parsed
                        .iter()
                        .all(|face| face.is_variable == first)
                        .then_some(first)
                };
                files.push(CatalogFileLink {
                    path: file.path.clone(),
                    style: file.style.clone(),
                    is_variable: variable,
                    is_collection,
                    state,
                    exact_installed_face_ids: exact,
                    targets: local_targets(&related),
                    related_face_ids: related,
                    description: format!(
                        "{} · {}{}",
                        file.path,
                        state.label(),
                        if is_collection {
                            " · TTC/OTC 整个物理文件共同装卸"
                        } else {
                            ""
                        }
                    ),
                });
            }
            // An empty manifest may still have a useful family-name reference.
            if files.is_empty() {
                for face in named_faces.values() {
                    let state = name_relation(&face.family, family);
                    if state != RelationState::Unrelated {
                        family_relations.insert(
                            face.id.clone(),
                            FaceRelation {
                                state,
                                differences: FaceDifferences::default(),
                                replacement_compatible: false,
                                parsed_comparison: false,
                            },
                        );
                    }
                }
            }
            let mut exact: Vec<_> = files
                .iter()
                .flat_map(|file| file.exact_installed_face_ids.clone())
                .collect();
            sorted_unique(&mut exact);
            let related: Vec<_> = family_relations.keys().cloned().collect();
            let installed_files = files
                .iter()
                .filter(|file| file.state == RelationState::ExactInstalled)
                .count();
            let state = if !files.is_empty() && installed_files == files.len() {
                RelationState::ExactInstalled
            } else if installed_files > 0 {
                RelationState::PartialInstalled
            } else {
                family_relations
                    .values()
                    .fold(RelationState::Unrelated, |best, row| {
                        better_state(best, row.state)
                    })
            };
            for (face_id, relation) in &family_relations {
                if let Some(local) = result.locals.get_mut(face_id) {
                    local.catalog_links.push(LocalCatalogLink {
                        family_id: family.id.clone(),
                        state: relation.state,
                        differences: relation.differences.clone(),
                        default_replacement_compatible: relation.replacement_compatible,
                        description: relation_description(relation, &family.name),
                        targets: vec![JumpTarget::CatalogFamily {
                            family_id: family.id.clone(),
                        }],
                    });
                }
            }
            result.catalogs.insert(
                family.id.clone(),
                CatalogLink {
                    family_id: family.id.clone(),
                    state,
                    description: format!(
                        "{} · {} · {}/{} 个官方文件确切已装",
                        family.name,
                        state.label(),
                        installed_files,
                        files.len()
                    ),
                    exact_installed_face_ids: exact,
                    related_face_ids: related.clone(),
                    has_installable_files: installed_files < files.len(),
                    files,
                    targets: local_targets(&related),
                },
            );
        }
        for local in result.locals.values_mut() {
            local.catalog_links.sort_by(|a, b| {
                rank(b.state)
                    .cmp(&rank(a.state))
                    .then(a.family_id.cmp(&b.family_id))
            });
            local.targets = local
                .catalog_links
                .iter()
                .map(|link| JumpTarget::CatalogFamily {
                    family_id: link.family_id.clone(),
                })
                .collect();
            local.description = local
                .catalog_links
                .first()
                .map(|link| link.description.clone())
                .unwrap_or_else(|| "尚未关联官方目录家族".into());
        }
        let physical = physical_groups(&ordered_fonts);
        let mut grouped: BTreeMap<String, Vec<&FontFace>> = BTreeMap::new();
        for face in &ordered_fonts {
            grouped
                .entry(group_id(&face.family, catalog))
                .or_default()
                .push(face);
        }
        for (id, faces) in grouped {
            let mut family_ids = Vec::new();
            for face in &faces {
                if let Some(local) = result.locals.get(&face.id) {
                    family_ids.extend(
                        local
                            .catalog_links
                            .iter()
                            .filter(|link| link.state != RelationState::SimilarFamily)
                            .map(|link| link.family_id.clone()),
                    );
                }
            }
            sorted_unique(&mut family_ids);
            let file_ids: BTreeSet<_> = faces.iter().map(|face| physical_id(face)).collect();
            let files: Vec<_> = physical
                .iter()
                .filter(|file| file_ids.contains(&file.id))
                .cloned()
                .collect();
            let installed = faces
                .iter()
                .filter(|face| installed_origin(face.origin))
                .count();
            let name = faces[0].family.clone();
            result.groups.push(FamilyGroup {
                id,
                name: name.clone(),
                face_ids: faces.iter().map(|face| face.id.clone()).collect(),
                faces: faces.iter().map(|face| local_entry(face)).collect(),
                files,
                catalog_family_ids: family_ids,
                description: format!("{name} · {} 个字形 · {installed} 个已装字形", faces.len()),
            });
        }
        result.groups.sort_by(|a, b| {
            family_key(&a.name)
                .cmp(&family_key(&b.name))
                .then(a.id.cmp(&b.id))
        });
        result
    }

    pub fn local(&self, face_id: &str) -> Option<&LocalLink> {
        self.locals.get(face_id)
    }
    pub fn catalog(&self, family_id: &str) -> Option<&CatalogLink> {
        self.catalogs.get(family_id)
    }
    #[allow(
        dead_code,
        reason = "structured cross-page identity available to each view/acceptance"
    )]
    pub fn group(&self, group_id: &str) -> Option<&FamilyGroup> {
        self.groups.iter().find(|group| group.id == group_id)
    }
}

/// A default replacement must preserve the complete actual family, subfamily
/// and static/variable identity. Aliases and fuzzy names are references only.
/// Collections require full-file correspondence in replacement preparation.
pub fn replacement_compatible(installed: &FontFace, candidate: &FontFace) -> bool {
    installed_origin(installed.origin)
        && !family_key(&installed.family).is_empty()
        && !family_key(&installed.subfamily).is_empty()
        && family_key(&installed.family) == family_key(&candidate.family)
        && family_key(&installed.subfamily) == family_key(&candidate.subfamily)
        && installed.is_variable == candidate.is_variable
        && !collection_face(installed)
        && !collection_face(candidate)
}

#[derive(Clone)]
struct FaceRelation {
    state: RelationState,
    differences: FaceDifferences,
    replacement_compatible: bool,
    parsed_comparison: bool,
}

fn relate(
    face: &FontFace,
    family: &CatalogFamily,
    file: &CatalogFile,
    hashes: &BTreeSet<String>,
    parsed: &[&FontFace],
) -> FaceRelation {
    let matching_bytes =
        valid_hash(&face.sha256) && hashes.contains(&face.sha256.to_ascii_lowercase());
    let same_bytes_parsed: Vec<_> = parsed
        .iter()
        .filter(|other| other.sha256.eq_ignore_ascii_case(&face.sha256))
        .collect();
    // Without a second parsed copy the local scan is itself a witness that this
    // face_index exists in the SHA-identical official physical file.
    let index_matches = if same_bytes_parsed.is_empty() {
        collection_path(Path::new(&file.path)) || face.face_index == 0
    } else {
        same_bytes_parsed
            .iter()
            .any(|other| other.face_index == face.face_index)
    };
    if matching_bytes && index_matches {
        return FaceRelation {
            state: if installed_origin(face.origin) {
                RelationState::ExactInstalled
            } else {
                RelationState::ExactAvailable
            },
            differences: FaceDifferences {
                bytes_differ: Some(false),
                ..Default::default()
            },
            replacement_compatible: false,
            parsed_comparison: !parsed.is_empty(),
        };
    }
    let mut state = name_relation(&face.family, family);
    let mut comparisons: Vec<_> = parsed
        .iter()
        .filter(|other| {
            family_key(&face.family) == family_key(&other.family)
                || official_alias(&face.family, family)
        })
        .copied()
        .collect();
    comparisons.sort_by_key(|other| {
        (
            family_key(&face.subfamily) != family_key(&other.subfamily),
            face.is_variable != other.is_variable,
            face.face_index != other.face_index,
            other.id.clone(),
        )
    });
    if !comparisons.is_empty() {
        state = RelationState::SameFamily;
    }
    let mut differences = FaceDifferences {
        family_changed: state == RelationState::SimilarFamily,
        bytes_differ: (!hashes.is_empty() && valid_hash(&face.sha256)).then_some(!matching_bytes),
        ..Default::default()
    };
    let mut compatible = false;
    if let Some(other) = comparisons.first() {
        differences.family_changed = family_key(&face.family) != family_key(&other.family);
        differences.style_changed = family_key(&face.subfamily) != family_key(&other.subfamily);
        differences.variable_changed = face.is_variable != other.is_variable;
        differences.version_changed = !face.version.trim().is_empty()
            && !other.version.trim().is_empty()
            && face.version != other.version;
        differences.collection_changed = collection_face(face) != collection_face(other);
        compatible = replacement_compatible(face, other);
    } else if state == RelationState::SameFamily {
        differences.variable_changed =
            declared_variable(file).is_some_and(|variable| variable != face.is_variable);
        differences.style_changed = declared_style(file)
            .is_some_and(|style| family_key(&style) != family_key(&face.subfamily));
        differences.collection_changed =
            collection_face(face) != collection_path(Path::new(&file.path));
    }
    if state == RelationState::SameFamily {
        state = if differences.variable_changed {
            RelationState::DifferentVariable
        } else if differences.style_changed {
            RelationState::DifferentStyle
        } else if differences.version_changed {
            RelationState::DifferentVersion
        } else {
            state
        };
    }
    FaceRelation {
        state,
        differences,
        replacement_compatible: compatible,
        parsed_comparison: !comparisons.is_empty(),
    }
}

fn relation_description(relation: &FaceRelation, name: &str) -> String {
    let mut parts = vec![name.to_string(), relation.state.label().to_string()];
    if relation.differences.style_changed {
        parts.push("样式不同".into());
    }
    if relation.differences.variable_changed {
        parts.push("静态与可变为独立差异；升级需单独选择".into());
    }
    if relation.differences.version_changed {
        parts.push("版本不同".into());
    }
    if relation.differences.collection_changed {
        parts.push("独立字体与整文件集合不同".into());
    }
    if relation.differences.bytes_differ == Some(true) {
        parts.push("字节不同，不能视为确切已装".into());
    }
    if relation.state == RelationState::SimilarFamily {
        parts.push("不可默认替换".into());
    }
    parts.join(" · ")
}

fn bound_hashes(
    family: &CatalogFamily,
    file: &CatalogFile,
    evidence: &[LicenseEvidence],
    candidates: &[FontVerificationCandidate],
) -> BTreeSet<String> {
    let mut hashes = BTreeSet::new();
    if !fixed_family(family) {
        return hashes;
    }
    if let Some(hash) = file.sha256.as_ref().filter(|hash| valid_hash(hash)) {
        hashes.insert(hash.to_ascii_lowercase());
    }
    for record in evidence.iter().chain(
        candidates
            .iter()
            .filter(|candidate| {
                candidate.family_id == family.id
                    && candidate.family_name == family.name
                    && family.commit.as_deref() == Some(candidate.revision.as_str())
                    && candidate.official_file_path == file.path
                    && candidate
                        .official_file_sha256
                        .eq_ignore_ascii_case(&candidate.evidence.sha256)
            })
            .map(|candidate| &candidate.evidence),
    ) {
        if evidence_bound(record, family, file) {
            hashes.insert(record.sha256.to_ascii_lowercase());
        }
    }
    hashes
}

fn evidence_bound(record: &LicenseEvidence, family: &CatalogFamily, file: &CatalogFile) -> bool {
    valid_hash(&record.sha256)
        && family_key(&record.family) == family_key(&family.name)
        && record.source_url == family.source_url
        && record.download_url == file.download_url
        && family.commit.as_deref() == Some(record.revision.as_str())
        && file
            .sha256
            .as_ref()
            .is_none_or(|hash| valid_hash(hash) && hash.eq_ignore_ascii_case(&record.sha256))
}

fn fixed_family(family: &CatalogFamily) -> bool {
    family.source_url.starts_with("https://")
        && family.commit.as_ref().is_some_and(|revision| {
            revision.len() == 40 && revision.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
}
fn valid_hash(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}
fn installed_origin(origin: FontOrigin) -> bool {
    matches!(
        origin,
        FontOrigin::UserInstalled | FontOrigin::SystemInstalled
    )
}
fn family_key(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}
fn compact_name(value: &str) -> String {
    value
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn name_relation(name: &str, family: &CatalogFamily) -> RelationState {
    let local = family_key(name);
    let official = family_key(&family.name);
    if local.is_empty() || official.is_empty() {
        return RelationState::Unrelated;
    }
    if local == official || official_alias(name, family) {
        return RelationState::SameFamily;
    }
    let a = compact_name(name);
    let b = compact_name(&family.name);
    if a.chars().count().min(b.chars().count()) >= 3 && (a.starts_with(&b) || b.starts_with(&a)) {
        RelationState::SimilarFamily
    } else {
        RelationState::Unrelated
    }
}

/// This localized name is tied to the actual Google family and official path,
/// never a global transliteration rule. It establishes a family reference only.
fn official_alias(name: &str, family: &CatalogFamily) -> bool {
    family.id == "google-fonts:ofl/zhimangxing"
        && family_key(&family.name) == "zhi mang xing"
        && family
            .source_url
            .starts_with("https://github.com/google/fonts/")
        && family
            .files
            .iter()
            .any(|file| file.path == "ofl/zhimangxing/ZhiMangXing-Regular.ttf")
        && family_key(name) == "志莽行书"
}

fn group_id(name: &str, catalog: &[CatalogFamily]) -> String {
    let key = catalog
        .iter()
        .find(|family| official_alias(name, family))
        .map(|family| family_key(&family.name))
        .unwrap_or_else(|| family_key(name));
    format!("family:{key}")
}

fn declared_variable(file: &CatalogFile) -> Option<bool> {
    let path = file.path.to_ascii_lowercase();
    let style = file.style.to_ascii_lowercase();
    if (path.contains('[') && path.contains(']'))
        || path.contains("-vf")
        || path.contains("/variable/")
        || style.contains("variable")
    {
        Some(true)
    } else if path.contains("/static/") || declared_style(file).is_some() {
        Some(false)
    } else {
        None
    }
}
fn declared_style(file: &CatalogFile) -> Option<String> {
    let value = compact_name(&file.style);
    for style in [
        "ExtraLightItalic",
        "ExtraBoldItalic",
        "SemiBoldItalic",
        "MediumItalic",
        "BlackItalic",
        "LightItalic",
        "BoldItalic",
        "ThinItalic",
        "ExtraLight",
        "ExtraBold",
        "SemiBold",
        "Regular",
        "Medium",
        "Italic",
        "Black",
        "Light",
        "Bold",
        "Thin",
    ] {
        if value.ends_with(&style.to_ascii_lowercase()) {
            return Some(style.into());
        }
    }
    None
}
fn collection_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("ttc") || extension.eq_ignore_ascii_case("otc")
        })
}
fn collection_face(face: &FontFace) -> bool {
    collection_path(&face.path)
        || face.format.eq_ignore_ascii_case("TTC")
        || face.format.eq_ignore_ascii_case("OTC")
}
fn origin_key(origin: FontOrigin) -> u8 {
    match origin {
        FontOrigin::UserInstalled => 0,
        FontOrigin::SystemInstalled => 1,
        FontOrigin::Folder => 2,
        FontOrigin::Downloaded => 3,
    }
}
fn face_sort_key(face: &FontFace) -> (String, String, bool, String, u8, PathBuf, u32, String) {
    (
        family_key(&face.family),
        family_key(&face.subfamily),
        face.is_variable,
        face.version.clone(),
        origin_key(face.origin),
        face.path.clone(),
        face.face_index,
        face.id.clone(),
    )
}
fn physical_id(face: &FontFace) -> String {
    format!(
        "file:{}:{}",
        origin_key(face.origin),
        face.path.to_string_lossy()
    )
}
fn physical_groups(fonts: &[&FontFace]) -> Vec<PhysicalFileGroup> {
    let mut files: BTreeMap<String, Vec<&FontFace>> = BTreeMap::new();
    for face in fonts {
        files.entry(physical_id(face)).or_default().push(face);
    }
    files
        .into_iter()
        .map(|(id, faces)| {
            let first = faces[0];
            let is_collection = faces.len() > 1 || faces.iter().any(|face| collection_face(face));
            let mut families: Vec<_> = faces.iter().map(|face| face.family.clone()).collect();
            sorted_unique(&mut families);
            PhysicalFileGroup {
                id,
                path: first.path.clone(),
                sha256: first.sha256.clone(),
                origin: first.origin,
                is_collection,
                face_ids: faces.iter().map(|face| face.id.clone()).collect(),
                families,
                description: format!(
                    "{} · {} · {} 个字形{}",
                    first.path.display(),
                    first.origin.label(),
                    faces.len(),
                    if is_collection {
                        " · 整个文件共同装卸"
                    } else {
                        ""
                    }
                ),
            }
        })
        .collect()
}
fn local_entry(face: &FontFace) -> LocalFaceEntry {
    LocalFaceEntry {
        face_id: face.id.clone(),
        family: face.family.clone(),
        subfamily: face.subfamily.clone(),
        version: face.version.clone(),
        is_variable: face.is_variable,
        origin: face.origin,
        path: face.path.clone(),
        sha256: face.sha256.clone(),
        face_index: face.face_index,
        format: face.format.clone(),
        is_collection: collection_face(face),
        distribution_regions: font_core::distribution::face_regions(face),
        description: format!(
            "{} · {} · {} · {} · {} · face {}{}",
            face.family,
            face.subfamily,
            if face.is_variable { "可变" } else { "静态" },
            face.version,
            face.origin.label(),
            face.face_index,
            if collection_face(face) {
                " · 整文件集合"
            } else {
                ""
            }
        ),
    }
}
fn local_targets(ids: &[String]) -> Vec<JumpTarget> {
    ids.iter()
        .map(|face_id| JumpTarget::LocalFace {
            face_id: face_id.clone(),
        })
        .collect()
}
fn sorted_unique(values: &mut Vec<String>) {
    values.sort();
    values.dedup();
}
fn rank(state: RelationState) -> u8 {
    match state {
        RelationState::Unrelated => 0,
        RelationState::SimilarFamily => 1,
        RelationState::DifferentStyle => 2,
        RelationState::DifferentVariable => 3,
        RelationState::DifferentVersion => 4,
        RelationState::SameFamily => 5,
        RelationState::ExactAvailable => 6,
        RelationState::PartialInstalled => 7,
        RelationState::ExactInstalled => 8,
    }
}
fn better_state(a: RelationState, b: RelationState) -> RelationState {
    if rank(b) > rank(a) { b } else { a }
}

#[cfg(test)]
mod tests {
    use super::*;
    use font_core::LicenseKind;
    use std::slice;

    const REVISION: &str = "4662aa00aa3cbe69de11428b65ead922c2ab9683";

    fn face(id: &str, family: &str, sha: char, origin: FontOrigin) -> FontFace {
        FontFace {
            id: id.into(),
            path: PathBuf::from(format!("isolated/{id}.ttf")),
            face_index: 0,
            family: family.into(),
            subfamily: "Regular".into(),
            full_name: family.into(),
            postscript_name: family.replace(' ', ""),
            version: "Version 1.0".into(),
            manufacturer: String::new(),
            license_text: None,
            license_url: None,
            embedding_flags: None,
            sha256: sha.to_string().repeat(64),
            origin,
            format: "TTF".into(),
            glyph_count: 10,
            is_variable: false,
        }
    }
    fn family(name: &str) -> CatalogFamily {
        CatalogFamily {
            id: format!("official:{name}"),
            name: name.into(),
            category: String::new(),
            designer: String::new(),
            subsets: vec![],
            source_url: format!("https://github.com/google/fonts/tree/{REVISION}/ofl/example"),
            license_kind: LicenseKind::OfL,
            license_url: String::new(),
            license_text: None,
            files: vec![CatalogFile {
                path: "ofl/example/Example-Regular.ttf".into(),
                download_url: format!(
                    "https://raw.githubusercontent.com/google/fonts/{REVISION}/ofl/example/Example-Regular.ttf"
                ),
                style: "Regular".into(),
                sha256: None,
            }],
            commit: Some(REVISION.into()),
            updated_at: String::new(),
        }
    }
    fn evidence(family: &CatalogFamily, file: usize, sha: char) -> LicenseEvidence {
        LicenseEvidence {
            sha256: sha.to_string().repeat(64),
            family: family.name.clone(),
            file_path: PathBuf::from("isolated/official.ttf"),
            source_url: family.source_url.clone(),
            download_url: family.files[file].download_url.clone(),
            revision: REVISION.into(),
            license_kind: LicenseKind::OfL,
            license_text: "No license verdict is made by this index".into(),
            acquired_at: String::new(),
        }
    }
    fn candidate(family: &CatalogFamily, sha: char) -> FontVerificationCandidate {
        FontVerificationCandidate {
            family_id: family.id.clone(),
            family_name: family.name.clone(),
            revision: REVISION.into(),
            official_file_path: family.files[0].path.clone(),
            official_file_sha256: sha.to_string().repeat(64),
            evidence: evidence(family, 0, sha),
            matched: true,
        }
    }

    #[test]
    fn matching_names_without_fingerprints_remain_installable_and_link_both_ways() {
        let local = face("local", "Roboto", 'a', FontOrigin::UserInstalled);
        let family = family("Roboto");
        let index = FamilyIndex::build(
            slice::from_ref(&local),
            slice::from_ref(&family),
            &[],
            &[],
            &[],
        );
        let linked = index.catalog(&family.id).unwrap();
        assert_eq!(linked.state, RelationState::SameFamily);
        assert!(linked.exact_installed_face_ids.is_empty());
        assert!(linked.has_installable_files);
        assert_eq!(
            linked.targets,
            vec![JumpTarget::LocalFace {
                face_id: local.id.clone()
            }]
        );
        assert_eq!(
            index.local(&local.id).unwrap().targets,
            vec![JumpTarget::CatalogFamily {
                family_id: family.id
            }]
        );
    }

    #[test]
    fn immutable_evidence_recognizes_bytes_and_keeps_both_installation_scopes() {
        let family = family("Roboto");
        let user = face("user", "Roboto", 'a', FontOrigin::UserInstalled);
        let system = face("system", "Roboto", 'a', FontOrigin::SystemInstalled);
        let downloaded = face("downloaded", "Roboto", 'a', FontOrigin::Downloaded);
        let index = FamilyIndex::build(
            &[user, system, downloaded],
            slice::from_ref(&family),
            &[evidence(&family, 0, 'a')],
            &[],
            &[],
        );
        let linked = index.catalog(&family.id).unwrap();
        assert_eq!(linked.state, RelationState::ExactInstalled);
        assert_eq!(linked.exact_installed_face_ids, ["system", "user"]);
        assert!(!linked.has_installable_files);
        assert_eq!(index.groups.len(), 1);
        assert_eq!(index.groups[0].files.len(), 3);
        assert_eq!(
            index.local("downloaded").unwrap().catalog_links[0].state,
            RelationState::ExactAvailable
        );
    }

    #[test]
    fn stale_wrong_source_wrong_file_and_invalid_sha_never_prove_current_installation() {
        let family = family("Roboto");
        let local = face("local", "Roboto", 'a', FontOrigin::UserInstalled);
        let correct = evidence(&family, 0, 'a');
        for bad in 0..5 {
            let mut record = correct.clone();
            match bad {
                0 => record.revision = "0".repeat(40),
                1 => record.source_url.push_str("/other"),
                2 => record.download_url.push_str(".other"),
                3 => record.sha256 = "a".into(),
                _ => record.family = "Roboto Condensed".into(),
            }
            let index = FamilyIndex::build(
                slice::from_ref(&local),
                slice::from_ref(&family),
                &[record],
                &[],
                &[],
            );
            assert!(
                index
                    .catalog(&family.id)
                    .unwrap()
                    .exact_installed_face_ids
                    .is_empty(),
                "case {bad}"
            );
        }
        let mut mutable = family.clone();
        mutable.commit = Some("main".into());
        mutable.files[0].sha256 = Some(local.sha256.clone());
        assert!(
            FamilyIndex::build(&[local], slice::from_ref(&mutable), &[], &[], &[])
                .catalog(&mutable.id)
                .unwrap()
                .has_installable_files
        );
    }

    #[test]
    fn compared_candidates_are_scoped_to_the_current_family_revision_and_file() {
        let family = family("Roboto");
        let local = face("local", "Roboto", 'a', FontOrigin::UserInstalled);
        let correct = candidate(&family, 'a');
        let index = FamilyIndex::build(
            slice::from_ref(&local),
            slice::from_ref(&family),
            &[],
            slice::from_ref(&correct),
            &[],
        );
        assert_eq!(
            index.catalog(&family.id).unwrap().state,
            RelationState::ExactInstalled
        );
        for bad in 0..4 {
            let mut candidate = correct.clone();
            match bad {
                0 => candidate.family_id.push_str("-other"),
                1 => candidate.revision = "0".repeat(40),
                2 => candidate.official_file_path.push_str(".other"),
                _ => candidate.official_file_sha256 = "b".repeat(64),
            }
            let index = FamilyIndex::build(
                slice::from_ref(&local),
                slice::from_ref(&family),
                &[],
                &[candidate],
                &[],
            );
            assert!(
                index
                    .catalog(&family.id)
                    .unwrap()
                    .exact_installed_face_ids
                    .is_empty()
            );
        }
    }

    #[test]
    fn one_installed_style_does_not_suppress_the_other_official_files() {
        let mut family = family("Roboto");
        let mut bold = family.files[0].clone();
        bold.path = bold.path.replace("Regular", "Bold");
        bold.download_url = bold.download_url.replace("Regular", "Bold");
        bold.style = "Bold".into();
        family.files.push(bold);
        let local = face("regular", "Roboto", 'a', FontOrigin::UserInstalled);
        let index = FamilyIndex::build(
            &[local],
            slice::from_ref(&family),
            &[evidence(&family, 0, 'a')],
            &[],
            &[],
        );
        let linked = index.catalog(&family.id).unwrap();
        assert_eq!(linked.state, RelationState::PartialInstalled);
        assert!(linked.has_installable_files);
        assert_eq!(
            linked
                .files
                .iter()
                .filter(|file| file.state == RelationState::ExactInstalled)
                .count(),
            1
        );
        assert_eq!(linked.exact_installed_face_ids, ["regular"]);
    }

    #[test]
    fn fira_code_static_to_variable_is_an_explicit_separate_difference() {
        let mut family = family("Fira Code");
        family.files[0].path = "ofl/firacode/FiraCode[wght].ttf".into();
        family.files[0].style = "FiraCode[wght]".into();
        let local = face("static", "Fira Code", 'a', FontOrigin::UserInstalled);
        let mut variable = face("official", "Fira Code", 'b', FontOrigin::Downloaded);
        variable.is_variable = true;
        let index = FamilyIndex::build(
            slice::from_ref(&local),
            slice::from_ref(&family),
            &[evidence(&family, 0, 'b')],
            &[],
            slice::from_ref(&variable),
        );
        let relation = &index.local(&local.id).unwrap().catalog_links[0];
        assert_eq!(relation.state, RelationState::DifferentVariable);
        assert!(relation.differences.variable_changed);
        assert!(!relation.default_replacement_compatible);
        assert!(!replacement_compatible(&local, &variable));
        let unparsed = FamilyIndex::build(&[local], slice::from_ref(&family), &[], &[], &[]);
        assert_eq!(
            unparsed.catalog(&family.id).unwrap().state,
            RelationState::DifferentVariable
        );
    }

    #[test]
    fn roboto_version_change_preserves_default_style_but_similar_family_never_replaces() {
        let family = family("Roboto");
        let local = face("v1", "Roboto", 'a', FontOrigin::UserInstalled);
        let mut official = face("v2", "Roboto", 'b', FontOrigin::Downloaded);
        official.version = "Version 2.0".into();
        let index = FamilyIndex::build(
            slice::from_ref(&local),
            slice::from_ref(&family),
            &[evidence(&family, 0, 'b')],
            &[],
            slice::from_ref(&official),
        );
        let relation = &index.local(&local.id).unwrap().catalog_links[0];
        assert_eq!(relation.state, RelationState::DifferentVersion);
        assert!(relation.differences.version_changed);
        assert!(relation.default_replacement_compatible);
        official.family = "Roboto Condensed".into();
        assert!(!replacement_compatible(&local, &official));
        let near = self::family("Roboto Condensed");
        let index = FamilyIndex::build(&[local], slice::from_ref(&near), &[], &[], &[]);
        assert_eq!(
            index.catalog(&near.id).unwrap().state,
            RelationState::SimilarFamily
        );
        assert!(!index.local("v1").unwrap().catalog_links[0].default_replacement_compatible);
    }

    #[test]
    fn parsed_regular_version_survives_an_earlier_unparsed_italic_file() {
        let mut family = family("Roboto");
        let regular = CatalogFile {
            path: "ofl/roboto/Roboto[wdth,wght].ttf".into(),
            download_url: format!(
                "https://raw.githubusercontent.com/google/fonts/{REVISION}/ofl/roboto/Roboto[wdth,wght].ttf"
            ),
            style: "normal".into(),
            sha256: None,
        };
        let mut italic = regular.clone();
        italic.path = "ofl/roboto/Roboto-Italic[wdth,wght].ttf".into();
        italic.download_url = format!(
            "https://raw.githubusercontent.com/google/fonts/{REVISION}/ofl/roboto/Roboto-Italic[wdth,wght].ttf"
        );
        italic.style = "italic".into();
        family.files = vec![italic, regular];
        let mut local = face("old-static", "Roboto", 'a', FontOrigin::UserInstalled);
        local.version = "Version 1.100140".into();
        let mut official = face("new-variable", "Roboto", 'b', FontOrigin::Downloaded);
        official.version = "Version 3.015".into();
        official.is_variable = true;
        let record = evidence(&family, 1, 'b');
        for _ in 0..2 {
            let index = FamilyIndex::build(
                slice::from_ref(&local),
                slice::from_ref(&family),
                slice::from_ref(&record),
                &[],
                slice::from_ref(&official),
            );
            let relation = &index.local(&local.id).unwrap().catalog_links[0];
            assert_eq!(relation.state, RelationState::DifferentVariable);
            assert!(relation.differences.variable_changed);
            assert!(relation.differences.version_changed);
            assert!(!relation.differences.style_changed);
            assert!(!relation.default_replacement_compatible);
            assert!(relation.description.contains("版本不同"));
            family.files.reverse();
        }
    }

    #[test]
    fn style_variable_and_version_differences_are_all_retained() {
        let family = family("Roboto");
        let local = face("regular", "Roboto", 'a', FontOrigin::UserInstalled);
        let mut official = face("bold-v2", "Roboto", 'b', FontOrigin::Downloaded);
        official.subfamily = "Bold".into();
        official.version = "Version 2.0".into();
        official.is_variable = true;
        let index = FamilyIndex::build(
            &[local],
            slice::from_ref(&family),
            &[evidence(&family, 0, 'b')],
            &[],
            &[official],
        );
        let differences = &index.local("regular").unwrap().catalog_links[0].differences;
        assert!(
            differences.style_changed
                && differences.variable_changed
                && differences.version_changed
        );
    }

    #[test]
    fn collection_grouping_keeps_every_affected_face_and_separate_regional_families() {
        let mut cn = face("cn", "Source Han Sans SC", 'a', FontOrigin::UserInstalled);
        cn.path = PathBuf::from("isolated/source-han.ttc");
        cn.format = "TTC".into();
        let mut jp = cn.clone();
        jp.id = "jp".into();
        jp.family = "Source Han Sans".into();
        jp.face_index = 1;
        let index = FamilyIndex::build(&[cn.clone(), jp.clone()], &[], &[], &[], &[]);
        assert_eq!(index.groups.len(), 2);
        for group in &index.groups {
            assert!(group.files[0].is_collection);
            assert_eq!(group.files[0].face_ids.len(), 2);
            assert_eq!(group.files[0].families.len(), 2);
            assert_eq!(group.faces.len(), 1);
            assert!(!group.faces[0].distribution_regions.is_empty());
        }
        assert!(!replacement_compatible(&cn, &cn));
        let mut family = family("Source Han Sans SC");
        family.files[0].path = "Variable/OTC/SourceHanSans-VF.otf.ttc".into();
        let record = evidence(&family, 0, 'a');
        // Same physical SHA does not permit inventing a parsed face index.
        let mut unobserved = cn.clone();
        unobserved.face_index = 4;
        let official = cn.clone();
        let index = FamilyIndex::build(
            slice::from_ref(&unobserved),
            slice::from_ref(&family),
            slice::from_ref(&record),
            &[],
            slice::from_ref(&official),
        );
        assert!(
            index
                .catalog(&family.id)
                .unwrap()
                .exact_installed_face_ids
                .is_empty()
        );
        let index =
            FamilyIndex::build(&[cn], slice::from_ref(&family), &[record], &[], &[official]);
        assert_eq!(
            index.catalog(&family.id).unwrap().state,
            RelationState::ExactInstalled
        );
    }

    #[test]
    fn zhi_mang_xing_localized_alias_is_bound_to_its_official_family() {
        let mut family = family("Zhi Mang Xing");
        family.id = "google-fonts:ofl/zhimangxing".into();
        family.files[0].path = "ofl/zhimangxing/ZhiMangXing-Regular.ttf".into();
        let chinese = face("zh", "志莽行书", 'a', FontOrigin::UserInstalled);
        let english = face("en", "Zhi Mang Xing", 'b', FontOrigin::Folder);
        let index = FamilyIndex::build(
            &[chinese.clone(), english],
            slice::from_ref(&family),
            &[],
            &[],
            &[],
        );
        assert_eq!(index.groups.len(), 1);
        assert_eq!(
            index.catalog(&family.id).unwrap().state,
            RelationState::SameFamily
        );
        assert!(index.catalog(&family.id).unwrap().has_installable_files);
        let mut impostor = family.clone();
        impostor.id = "unrelated:zhimangxing".into();
        assert_eq!(
            FamilyIndex::build(&[chinese], slice::from_ref(&impostor), &[], &[], &[])
                .catalog(&impostor.id)
                .unwrap()
                .state,
            RelationState::Unrelated
        );
    }

    #[test]
    fn stable_groups_targets_and_summaries_do_not_depend_on_input_order() {
        let families = vec![family("Roboto"), family("Fira Code")];
        let fonts = vec![
            face("a", "Roboto", 'a', FontOrigin::UserInstalled),
            face("b", "Roboto", 'b', FontOrigin::Folder),
            face("c", "Fira Code", 'c', FontOrigin::SystemInstalled),
        ];
        let a = FamilyIndex::build(&fonts, &families, &[], &[], &[]);
        let mut reversed_fonts = fonts;
        reversed_fonts.reverse();
        let mut reversed_families = families;
        reversed_families.reverse();
        let b = FamilyIndex::build(&reversed_fonts, &reversed_families, &[], &[], &[]);
        assert_eq!(format!("{a:?}"), format!("{b:?}"));
        assert!(a.group(&a.groups[0].id).is_some());
    }
}
