//! Explicitly triggered acceptance against actual font bytes. Only the report and a
//! fresh temporary catalog directory are written. Transactions use MemoryBatch;
//! this module never constructs FontManager, opens Store, or calls a native API.
use crate::{
    batch::{
        self, BatchBackend, BatchDisposition, BatchOptions, BatchResultStatus, BatchSelection,
    },
    linkage::{FamilyIndex, RelationState, replacement_compatible},
};
use anyhow::{Context, Result, bail, ensure};
use font_core::{AppPaths, CatalogFamily, FontFace, FontOrigin, LicenseEvidence};
use font_platform::{InstallScope, OperationKind, OperationRecord, OperationStatus};
use font_sources::{DownloadProgress, OfficialFontTransport, Sources};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{BufReader, Read},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

/// Opt-in entry point; an ignored test calls this without running application main.
/// Missing samples and failed assertions are written before the returned error.
pub fn run_from_environment() -> Result<()> {
    let output = PathBuf::from(
        std::env::var_os("FONT_MANAGER_ACCEPTANCE_REPORT")
            .context("set FONT_MANAGER_ACCEPTANCE_REPORT to a dedicated JSON report path")?,
    );
    ensure!(
        output
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("json")),
        "report must be a JSON file"
    );
    for (root, _) in font_platform::installed_roots() {
        let root = path_key(&root);
        ensure!(
            path_key(&output) != root && !path_key(&output).starts_with(&(root + "/")),
            "report must be outside installed font directories"
        );
    }
    let inventory = std::env::var_os("FONT_MANAGER_ACCEPTANCE_INVENTORY").map(PathBuf::from);
    let evidence = std::env::var_os("FONT_MANAGER_ACCEPTANCE_EVIDENCE").map(PathBuf::from);
    for source in inventory.iter().chain(evidence.iter()) {
        ensure!(
            path_key(&output) != path_key(source),
            "report must not overwrite a baseline input"
        );
    }
    let mut report = AcceptanceReport::new(inventory.clone(), evidence.clone());
    let outcome = inventory
        .as_deref()
        .context("set FONT_MANAGER_ACCEPTANCE_INVENTORY to fonts-before.json")
        .and_then(|input| inspect_actual_samples(input, evidence.as_deref(), &mut report));
    if let Err(error) = outcome {
        report.check(
            "runner_completed",
            false,
            json!({"error": format!("{error:#}")}),
        );
    }
    report.passed = !report.checks.is_empty()
        && report.checks.iter().all(|c| c.passed)
        && report.samples.len() == 4
        && report.samples.iter().all(|s| !s.faces.is_empty());
    let failures: Vec<_> = report
        .checks
        .iter()
        .filter(|c| !c.passed)
        .map(|c| c.id.clone())
        .collect();
    if let Some(parent) = output.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    fs::write(&output, serde_json::to_vec_pretty(&report)?)
        .with_context(|| format!("write acceptance report {}", output.display()))?;
    eprintln!(
        "actual-font acceptance: {} checks, {} failures; {}",
        report.checks.len(),
        failures.len(),
        output.display()
    );
    ensure!(
        report.passed,
        "actual-font acceptance failed: {} (see {})",
        failures.join(", "),
        output.display()
    );
    Ok(())
}

#[derive(Serialize)]
struct AcceptanceReport {
    schema_version: u32,
    passed: bool,
    inventory_path: Option<PathBuf>,
    evidence_path: Option<PathBuf>,
    generated_at_unix_seconds: u64,
    safety: Value,
    catalog: Value,
    samples: Vec<SampleReport>,
    checks: Vec<Check>,
    batch_runs: Vec<Value>,
}
#[derive(Serialize)]
struct Check {
    id: String,
    passed: bool,
    details: Value,
}
#[derive(Serialize)]
struct SampleReport {
    id: String,
    missing: bool,
    faces: Vec<Value>,
}
impl AcceptanceReport {
    fn new(inventory_path: Option<PathBuf>, evidence_path: Option<PathBuf>) -> Self {
        Self {
            schema_version: 1,
            passed: false,
            inventory_path,
            evidence_path,
            generated_at_unix_seconds: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            safety: json!({"mode":"actual-font-read-only", "transaction_backend":"in-memory-only", "native_font_operations":0,
                "database_opened":false,"network_allowed":false,"application_main_executed":false,
                "writes":"requested JSON report and isolated temporary Sources directory only"}),
            catalog: Value::Null,
            samples: Vec::new(),
            checks: Vec::new(),
            batch_runs: Vec::new(),
        }
    }
    fn check(&mut self, id: impl Into<String>, passed: bool, details: Value) {
        self.checks.push(Check {
            id: id.into(),
            passed,
            details,
        });
    }
}

const SAMPLES: [&str; 4] = ["zhi_mang_xing", "fira_code", "roboto", "source_han_ttc"];
fn sample(face: &FontFace) -> Option<&'static str> {
    let family = name_key(&face.family);
    let file = name_key(&face.path.file_name().unwrap_or_default().to_string_lossy());
    if family.contains("志莽") || family == "zhimangxing" || file.starts_with("zhimangxing") {
        Some(SAMPLES[0])
    } else if family == "firacode" || file.starts_with("firacode") {
        Some(SAMPLES[1])
    } else if family.starts_with("roboto") || file.starts_with("roboto") {
        Some(SAMPLES[2])
    } else if is_collection(face)
        && (file.starts_with("sourcehan")
            || family.starts_with("sourcehan")
            || family.contains("思源"))
    {
        Some(SAMPLES[3])
    } else {
        None
    }
}
fn is_collection(face: &FontFace) -> bool {
    face.path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("ttc") || e.eq_ignore_ascii_case("otc"))
}
fn name_key(value: &str) -> String {
    value
        .chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}
fn path_key(path: &Path) -> String {
    fs::canonicalize(path)
        .unwrap_or_else(|_| {
            if path.is_absolute() {
                path.to_path_buf()
            } else {
                std::env::current_dir().unwrap_or_default().join(path)
            }
        })
        .to_string_lossy()
        .replace(char::from(92), "/")
        .trim_start_matches("//?/")
        .to_lowercase()
}
fn installed(face: &FontFace) -> bool {
    matches!(
        face.origin,
        FontOrigin::UserInstalled | FontOrigin::SystemInstalled
    )
}
fn scope(face: &FontFace) -> InstallScope {
    if face.origin == FontOrigin::SystemInstalled {
        InstallScope::Global
    } else {
        InstallScope::User
    }
}
fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let file = File::open(path).with_context(|| format!("read {}", path.display()))?;
    ensure!(
        file.metadata()?.len() <= 64 * 1024 * 1024,
        "baseline exceeds 64 MiB"
    );
    serde_json::from_reader(BufReader::new(file))
        .with_context(|| format!("decode {}", path.display()))
}
fn file_hash(path: &Path) -> Result<String> {
    let mut reader = File::open(path)?;
    let mut hash = Sha256::new();
    let mut bytes = [0u8; 64 * 1024];
    loop {
        let count = reader.read(&mut bytes)?;
        if count == 0 {
            break;
        }
        hash.update(&bytes[..count]);
    }
    Ok(format!("{:x}", hash.finalize()))
}
fn face_key(face: &FontFace) -> Value {
    json!({"index":face.face_index,"sha256":face.sha256,"family":face.family,"style":face.subfamily,
        "version":face.version,"format":face.format,"variable":face.is_variable})
}
fn catalog_for<'a>(catalog: &'a [CatalogFamily], name: &str) -> Option<&'a CatalogFamily> {
    catalog
        .iter()
        .find(|family| name_key(&family.name) == name_key(name))
}

fn inspect_actual_samples(
    input: &Path,
    evidence_path: Option<&Path>,
    report: &mut AcceptanceReport,
) -> Result<()> {
    let input_hash = file_hash(input)?;
    let baseline: Vec<FontFace> = read_json(input)?;
    let evidence: Vec<LicenseEvidence> = evidence_path
        .map(read_json)
        .transpose()?
        .unwrap_or_default();
    let evidence_hash = evidence_path.map(file_hash).transpose()?;
    let mut requested: BTreeMap<String, (PathBuf, FontOrigin)> = BTreeMap::new();
    for face in baseline.iter().filter(|face| sample(face).is_some()) {
        requested
            .entry(path_key(&face.path))
            .or_insert((face.path.clone(), face.origin));
    }
    // Evidence may identify cached official files absent from the old inventory.
    for record in &evidence {
        let family = name_key(&record.family);
        let file = record
            .file_path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        if family == "zhimangxing"
            || family == "firacode"
            || family.starts_with("roboto")
            || (family.starts_with("sourcehan")
                && (file.ends_with(".ttc") || file.ends_with(".otc")))
        {
            requested
                .entry(path_key(&record.file_path))
                .or_insert((record.file_path.clone(), FontOrigin::Downloaded));
        }
    }
    let cancel = AtomicBool::new(false);
    let mut current = Vec::new();
    let mut parsed = BTreeMap::new();
    for (key, (path, origin)) in requested {
        let scan = font_core::scan::scan_paths(&[(path.clone(), origin)], &cancel);
        let complete =
            scan.completed && !scan.cancelled && scan.issues.is_empty() && !scan.faces.is_empty();
        report.check(format!("fresh_parse:{}", path.display()), complete,
            json!({"path":path,"faces":scan.faces.len(),"issues":scan.issues,"completed":scan.completed}));
        if !complete {
            continue;
        }
        let old: Vec<_> = baseline
            .iter()
            .filter(|f| path_key(&f.path) == key)
            .collect();
        if !old.is_empty() {
            let unchanged = old.len() == scan.faces.len()
                && old.iter().all(|old| {
                    scan.faces
                        .iter()
                        .any(|fresh| face_key(old) == face_key(fresh))
                });
            report.check(format!("baseline_matches:{}", path.display()), unchanged,
                json!({"path":path,"baseline_faces":old.len(),"fresh_faces":scan.faces.len(),"comparison":"fresh hash, face index, family, style, version, format and static/variable metadata"}));
        }
        current.extend(scan.faces.clone());
        parsed.insert(key, scan.faces);
    }
    current.sort_by(|a, b| {
        path_key(&a.path)
            .cmp(&path_key(&b.path))
            .then(a.face_index.cmp(&b.face_index))
    });
    let roots = font_platform::installed_roots();
    let scope_rows: Vec<_> = parsed.values().filter_map(|faces| faces.first()).filter(|face| installed(face)).map(|face| {
        let matches = roots.iter().any(|(root, origin)| *origin == face.origin
            && face.path.parent().is_some_and(|parent| path_key(parent) == path_key(root)));
        json!({"path":face.path,"origin":face.origin,"scope":scope(face),"matches_standard_root":matches})
    }).collect();
    report.check(
        "actual_installed_scope_matches_standard_roots",
        !scope_rows.is_empty()
            && scope_rows
                .iter()
                .all(|row| row["matches_standard_root"] == true),
        json!(scope_rows),
    );
    let fresh_evidence: Vec<_> = evidence
        .into_iter()
        .filter(|record| {
            parsed
                .get(&path_key(&record.file_path))
                .is_some_and(|faces| {
                    faces
                        .iter()
                        .all(|f| f.sha256.eq_ignore_ascii_case(&record.sha256))
                })
        })
        .collect();
    let temp = CatalogTemp::new()?;
    let sources = Sources::with_transport(AppPaths::new(temp.0.clone()), Arc::new(NoNetwork))?;
    let catalog = sources.load_catalog()?;
    report.catalog = json!({"source":"embedded snapshot in a fresh temporary Sources root", "families":catalog.len(),
        "sha256":format!("{:x}",Sha256::digest(serde_json::to_vec(&catalog)?)), "fresh_evidence_records":fresh_evidence.len()});
    let official: Vec<_> = current
        .iter()
        .filter(|f| f.origin == FontOrigin::Downloaded)
        .cloned()
        .collect();
    let index = FamilyIndex::build(&current, &catalog, &fresh_evidence, &[], &official);
    for id in SAMPLES {
        let faces: Vec<_> = current.iter().filter(|f| sample(f) == Some(id)).collect();
        let present = !faces.is_empty() && faces.iter().any(|f| installed(f));
        report.check(format!("sample_present:{id}"), present,
            json!({"fresh_faces":faces.len(),"installed_faces":faces.iter().filter(|f| installed(f)).count(),"missing_is_failure":true}));
        report.samples.push(SampleReport { id:id.into(), missing:!present, faces:faces.iter().map(|face| {
            let links: Vec<_> = index.local(&face.id).map(|entry| entry.catalog_links.iter().map(|link| json!({
                "catalog_family_id":link.family_id,"state":format!("{:?}",link.state),"description":link.description,
                "default_replacement_compatible":link.default_replacement_compatible,
                "differences":{"family":link.differences.family_changed,"style":link.differences.style_changed,
                    "variable":link.differences.variable_changed,"version":link.differences.version_changed,
                    "collection":link.differences.collection_changed,"bytes_differ":link.differences.bytes_differ}
            })).collect()).unwrap_or_default();
            json!({"path":face.path,"face_index":face.face_index,"sha256":face.sha256,"family":face.family,
                "style":face.subfamily,"full_name":face.full_name,"postscript_name":face.postscript_name,
                "version":face.version,"is_variable":face.is_variable,"format":face.format,"origin":face.origin,
                "distribution_regions":face.distribution_regions(),"catalog_links":links,
                "license_assessment":font_core::license::assess(face,&fresh_evidence,&catalog)})
        }).collect() });
    }
    check_exact_and_variants(&current, &catalog, &index, report);
    check_collection_regions(&current, &index, report);
    if let Err(error) = check_batch_workflows(&current, &catalog, &fresh_evidence, &parsed, report)
    {
        report.check(
            "batch_workflows_completed",
            false,
            json!({"error":format!("{error:#}")}),
        );
    }
    let unchanged: Vec<_> = parsed
        .values()
        .filter_map(|faces| faces.first())
        .map(|face| {
            let after = file_hash(&face.path);
            let matches = after
                .as_ref()
                .is_ok_and(|hash| hash.eq_ignore_ascii_case(&face.sha256));
            json!({"path":face.path,"before_sha256":face.sha256,"after_sha256":after.as_ref().ok(),
            "unchanged":matches,"error":after.err().map(|e|e.to_string())})
        })
        .collect();
    report.check(
        "actual_sample_bytes_unchanged",
        !unchanged.is_empty() && unchanged.iter().all(|v| v["unchanged"] == true),
        json!(unchanged),
    );
    report.check(
        "baseline_inputs_unchanged",
        file_hash(input)? == input_hash
            && evidence_path.map(file_hash).transpose()? == evidence_hash,
        json!({"inventory_sha256":input_hash,"evidence_sha256":evidence_hash}),
    );
    report.check("runner_completed", true, json!({"actual_physical_files":parsed.len(),"actual_faces":current.len(),"database_or_native_backend_used":false}));
    Ok(())
}

fn check_exact_and_variants(
    fonts: &[FontFace],
    catalog: &[CatalogFamily],
    index: &FamilyIndex,
    report: &mut AcceptanceReport,
) {
    let zhi = catalog_for(catalog, "Zhi Mang Xing");
    let exact = zhi.and_then(|family| index.catalog(&family.id));
    report.check("zhi_mang_xing_exact_installed_suppresses_install", exact.is_some_and(|link| link.state == RelationState::ExactInstalled && !link.has_installable_files),
        json!({"catalog_family":zhi.map(|f|&f.id),"state":exact.map(|l|format!("{:?}",l.state)),
            "has_installable_files":exact.map(|l|l.has_installable_files),"exact_face_ids":exact.map(|l|&l.exact_installed_face_ids)}));
    for name in ["Fira Code", "Roboto"] {
        let family = catalog_for(catalog, name);
        let locals: Vec<_> = fonts
            .iter()
            .filter(|face| installed(face) && name_key(&face.family) == name_key(name))
            .collect();
        let candidates: Vec<_> = fonts
            .iter()
            .filter(|face| {
                face.origin == FontOrigin::Downloaded
                    && name_key(&face.family) == name_key(name)
                    && face.is_variable
            })
            .collect();
        let relations: Vec<_> = locals.iter().filter_map(|face| {
            let link = index.local(&face.id)?.catalog_links.iter().find(|link| family.is_some_and(|f| f.id == link.family_id))?;
            let actual_versions: Vec<_> = candidates.iter().map(|candidate| candidate.version.as_str()).collect();
            let expected_version_changed = candidates.iter().any(|candidate| !face.version.is_empty()
                && !candidate.version.is_empty() && face.version != candidate.version);
            let expected_variable_changed = candidates.iter().any(|candidate| face.is_variable != candidate.is_variable);
            Some(json!({"installed_version":face.version,"official_versions":actual_versions,
                "state":format!("{:?}",link.state),"variable_changed":link.differences.variable_changed,
                "expected_variable_changed":expected_variable_changed,"version_changed":link.differences.version_changed,
                "expected_version_changed":expected_version_changed,"default_replacement_compatible":link.default_replacement_compatible,
                "passed":!candidates.is_empty() && expected_variable_changed && link.differences.variable_changed
                    && link.differences.version_changed == expected_version_changed && !link.default_replacement_compatible
                    && link.state != RelationState::ExactInstalled}))
        }).collect();
        let installable = family
            .and_then(|family| index.catalog(&family.id))
            .is_some_and(|link| link.has_installable_files);
        report.check(format!("{}_static_variable_and_version_are_explicit",name_key(name)),!locals.is_empty()
            && relations.len() == locals.len() && relations.iter().all(|row|row["passed"] == true) && installable,
            json!({"installed_static_faces":locals.len(),"actual_official_candidates":candidates.len(),
                "related_rows":relations.len(),"official_install_still_offered":installable,"relations":relations}));
    }
    let similar: Vec<_> = fonts
        .iter()
        .filter(|f| installed(f) && name_key(&f.family) == "roboto")
        .flat_map(|face| {
            index.local(&face.id).into_iter().flat_map(|entry| {
                entry
                    .catalog_links
                    .iter()
                    .filter(|link| link.state == RelationState::SimilarFamily)
            })
        })
        .collect();
    report.check("roboto_similar_families_never_default_replacement", !similar.is_empty() && similar.iter().all(|link|!link.default_replacement_compatible),
        json!({"relations":similar.iter().map(|link|json!({"family_id":link.family_id,"description":link.description,
            "default_replacement_compatible":link.default_replacement_compatible})).collect::<Vec<_>>() }));
    let roboto = fonts
        .iter()
        .find(|f| installed(f) && name_key(&f.family) == "roboto");
    let near = fonts.iter().find(|f| name_key(&f.family) == "robotoslab");
    report.check(
        "roboto_actual_near_family_is_incompatible",
        roboto
            .zip(near)
            .is_some_and(|(a, b)| !replacement_compatible(a, b)),
        json!({"installed":roboto.map(face_key),"near_candidate":near.map(face_key)}),
    );
}

fn expected_source_han_region(
    face: &FontFace,
) -> Option<font_core::distribution::DistributionRegion> {
    use font_core::distribution::DistributionRegion::*;
    let key = name_key(&face.postscript_name);
    let rest = key
        .strip_prefix("sourcehansanshw")
        .or_else(|| key.strip_prefix("sourcehansans"))
        .or_else(|| key.strip_prefix("sourcehanserif"))?;
    if rest.starts_with("sc") || rest.starts_with("cn") {
        Some(SimplifiedChinese)
    } else if rest.starts_with("tc") || rest.starts_with("tw") {
        Some(TraditionalChineseTaiwan)
    } else if rest.starts_with("hc") || rest.starts_with("hk") {
        Some(TraditionalChineseHongKong)
    } else if rest.starts_with('k') {
        Some(Korean)
    } else {
        Some(Japanese)
    }
}
fn check_collection_regions(
    fonts: &[FontFace],
    index: &FamilyIndex,
    report: &mut AcceptanceReport,
) {
    use font_core::distribution::DistributionRegion;
    let faces: Vec<_> = fonts
        .iter()
        .filter(|f| sample(f) == Some(SAMPLES[3]))
        .collect();
    let observed: BTreeSet<_> = faces
        .iter()
        .filter_map(|f| expected_source_han_region(f))
        .collect();
    let region_rows: Vec<_> = faces.iter().map(|face| {
        let expected = expected_source_han_region(face);
        let actual = face.distribution_regions();
        json!({"path":face.path,"index":face.face_index,"postscript_name":face.postscript_name,
            "expected_face_region":expected,"actual_regions":actual,
            "passed":expected.is_some_and(|value|actual.contains(&value)) && actual.contains(&DistributionRegion::PanCjk)})
    }).collect();
    report.check(
        "source_han_ttc_keeps_each_face_region_and_pan_cjk_package",
        !region_rows.is_empty()
            && observed.len() == 5
            && region_rows.iter().all(|v| v["passed"] == true),
        json!({"observed_regions":observed,"faces":region_rows}),
    );
    let mut physical: BTreeMap<String, Vec<&FontFace>> = BTreeMap::new();
    for face in &faces {
        physical.entry(path_key(&face.path)).or_default().push(face);
    }
    let groups: Vec<_> = physical.values().map(|faces| {
        let indices:BTreeSet<_> = faces.iter().map(|f|f.face_index).collect();
        let complete = faces.iter().all(|face|index.local(&face.id).and_then(|local|index.group(&local.group_id))
            .is_some_and(|group|group.files.iter().any(|file|path_key(&file.path) == path_key(&face.path)
                && file.face_ids.len() == faces.len() && file.face_ids.iter().all(|id|faces.iter().any(|f|f.id == *id)))));
        json!({"path":faces[0].path,"face_count":faces.len(),"indices":indices,"whole_physical_group":complete})
    }).collect();
    report.check(
        "source_han_ttc_family_index_keeps_whole_physical_file",
        !groups.is_empty()
            && groups.iter().all(|g| {
                g["whole_physical_group"] == true && g["face_count"].as_u64().unwrap_or(0) > 1
            }),
        json!(groups),
    );
}

#[derive(Serialize)]
struct MemoryMutation {
    kind: &'static str,
    source: PathBuf,
    scope: InstallScope,
    keep_backup: bool,
}
/// All parsed bytes are actual samples; installation state and mutations live only here.
struct MemoryBatch {
    installed: Vec<FontFace>,
    files: BTreeMap<String, Vec<FontFace>>,
    evidence: Vec<LicenseEvidence>,
    mutations: Vec<MemoryMutation>,
    fail_path: Option<String>,
    cancel_during_transaction: Option<Arc<AtomicBool>>,
}
impl MemoryBatch {
    fn new(
        fonts: &[FontFace],
        files: &BTreeMap<String, Vec<FontFace>>,
        evidence: &[LicenseEvidence],
    ) -> Self {
        Self {
            installed: fonts.iter().filter(|f| installed(f)).cloned().collect(),
            files: files.clone(),
            evidence: evidence.to_vec(),
            mutations: Vec::new(),
            fail_path: None,
            cancel_during_transaction: None,
        }
    }
    fn record(
        &self,
        face: &FontFace,
        kind: OperationKind,
        install_scope: InstallScope,
        keep_backup: bool,
    ) -> OperationRecord {
        OperationRecord {
            id: format!("memory-{}", self.mutations.len()),
            created_at: "memory-only".into(),
            kind,
            scope: install_scope,
            status: OperationStatus::Completed,
            path: face.path.clone(),
            sha256: face.sha256.clone(),
            backup_path: keep_backup.then(|| PathBuf::from("memory-only-backup")),
            registry_entries: Vec::new(),
            replacement_sha256: None,
            replacement_registry_entries: Vec::new(),
            quarantine_path: None,
            removed_resource_count: 0,
            related_record_id: None,
            message: "simulated transaction; actual file unchanged".into(),
        }
    }
}
impl BatchBackend for MemoryBatch {
    fn installed_faces(&mut self, _: &AtomicBool) -> Result<Vec<FontFace>> {
        Ok(self.installed.clone())
    }
    fn scan_file(
        &mut self,
        path: &Path,
        origin: FontOrigin,
        cancel: &AtomicBool,
    ) -> Result<Vec<FontFace>> {
        ensure!(!cancel.load(Ordering::Relaxed), "cancelled read");
        let mut faces = self
            .files
            .get(&path_key(path))
            .context("missing freshly parsed actual sample")?
            .clone();
        for face in &mut faces {
            face.origin = origin;
        }
        Ok(faces)
    }
    fn download_family(
        &mut self,
        family: &CatalogFamily,
        cancel: &AtomicBool,
        _: &mut dyn FnMut(DownloadProgress),
    ) -> Result<Vec<LicenseEvidence>> {
        ensure!(
            !cancel.load(Ordering::Relaxed),
            "cancelled official preparation"
        );
        Ok(family
            .files
            .iter()
            .filter_map(|file| {
                self.evidence
                    .iter()
                    .find(|record| {
                        record.source_url == family.source_url
                            && family.commit.as_deref() == Some(record.revision.as_str())
                            && record.download_url == file.download_url
                    })
                    .cloned()
            })
            .collect())
    }
    fn preflight_install(&mut self, _: &FontFace, _: InstallScope) -> Result<()> {
        Ok(())
    }
    fn preflight_uninstall(&mut self, face: &FontFace) -> Result<InstallScope> {
        let original = self
            .installed
            .iter()
            .find(|f| path_key(&f.path) == path_key(&face.path))
            .context("not installed in memory")?;
        Ok(scope(original))
    }
    fn install(&mut self, face: &FontFace, install_scope: InstallScope) -> Result<OperationRecord> {
        self.mutations.push(MemoryMutation {
            kind: "install",
            source: face.path.clone(),
            scope: install_scope,
            keep_backup: true,
        });
        if let Some(cancel) = &self.cancel_during_transaction {
            cancel.store(true, Ordering::Relaxed);
        }
        ensure!(
            self.fail_path.as_ref() != Some(&path_key(&face.path)),
            "injected memory transaction failure"
        );
        let mut faces = self
            .files
            .get(&path_key(&face.path))
            .context("missing in-memory font file")?
            .clone();
        for font in &mut faces {
            font.origin = if install_scope == InstallScope::Global {
                FontOrigin::SystemInstalled
            } else {
                FontOrigin::UserInstalled
            };
        }
        self.installed.extend(faces);
        Ok(self.record(face, OperationKind::Install, install_scope, true))
    }
    fn uninstall(&mut self, face: &FontFace, keep_backup: bool) -> Result<OperationRecord> {
        let install_scope = self.preflight_uninstall(face)?;
        self.mutations.push(MemoryMutation {
            kind: "uninstall",
            source: face.path.clone(),
            scope: install_scope,
            keep_backup,
        });
        if let Some(cancel) = &self.cancel_during_transaction {
            cancel.store(true, Ordering::Relaxed);
        }
        ensure!(
            self.fail_path.as_ref() != Some(&path_key(&face.path)),
            "injected memory transaction failure"
        );
        self.installed
            .retain(|f| path_key(&f.path) != path_key(&face.path));
        Ok(self.record(face, OperationKind::Uninstall, install_scope, keep_backup))
    }
}
fn prepare(
    backend: &mut MemoryBatch,
    selections: &[BatchSelection],
    fonts: &[FontFace],
    cancel: &AtomicBool,
) -> Result<batch::BatchPlan> {
    batch::prepare_batch(
        backend,
        selections,
        fonts,
        BatchOptions::default(),
        cancel,
        |_| {},
    )
}
fn check_batch_workflows(
    fonts: &[FontFace],
    catalog: &[CatalogFamily],
    evidence: &[LicenseEvidence],
    files: &BTreeMap<String, Vec<FontFace>>,
    report: &mut AcceptanceReport,
) -> Result<()> {
    let cancel = AtomicBool::new(false);
    let mut backend = MemoryBatch::new(fonts, files, evidence);
    if let Some(family) = catalog_for(catalog, "Zhi Mang Xing") {
        let plan = prepare(
            &mut backend,
            &[BatchSelection::InstallCatalog(family.clone())],
            fonts,
            &cancel,
        )?;
        let mut callbacks = Vec::new();
        let execution =
            batch::execute_batch(&mut backend, &plan, &cancel, |row| callbacks.push(row));
        report.check("batch_official_exact_installed_is_skip",!plan.items.is_empty() && plan.items.iter().all(|i|i.disposition==BatchDisposition::Skip)
            && backend.mutations.is_empty() && callbacks.len()==plan.items.len(),json!({"items":plan.items.len(),"callbacks":callbacks.len(),"mutations":backend.mutations.len()}));
        report.batch_runs.push(json!({"name":"official_exact_skip","plan":plan,"execution":execution,"memory_mutations":backend.mutations}));
        // Actual official bytes on a simulated clean machine; this Vec is memory only.
        let mut fresh_machine = MemoryBatch::new(fonts, files, evidence);
        fresh_machine.installed.clear();
        let install_plan = prepare(
            &mut fresh_machine,
            &[BatchSelection::InstallCatalog(family.clone())],
            fonts,
            &cancel,
        )?;
        let mut install_callbacks = Vec::new();
        let install_execution =
            batch::execute_batch(&mut fresh_machine, &install_plan, &cancel, |row| {
                install_callbacks.push(row)
            });
        report.check("batch_official_install_succeeds_in_memory_only", !install_plan.items.is_empty()
            && install_plan.items.iter().all(|item| item.disposition == BatchDisposition::Ready)
            && install_execution.results.iter().all(|row| row.status == BatchResultStatus::Succeeded)
            && install_callbacks.len() == install_plan.items.len() && fresh_machine.mutations.len() == install_plan.items.len(),
            json!({"scenario":"simulated clean machine; actual file parsed fresh","callbacks":install_callbacks.len(),"memory_mutations":fresh_machine.mutations.len(),"actual_native_operations":0}));
        report.batch_runs.push(json!({"name":"official_fresh_machine_install_memory_only","plan":install_plan,"execution":install_execution,"memory_mutations":fresh_machine.mutations}));
    } else {
        report.check(
            "batch_official_exact_installed_is_skip",
            false,
            json!({"missing_catalog":"Zhi Mang Xing"}),
        );
    }
    for name in ["Fira Code", "Roboto"] {
        let candidate = fonts.iter().find(|f| {
            f.origin == FontOrigin::Downloaded
                && f.is_variable
                && name_key(&f.family) == name_key(name)
        });
        if let Some(candidate) = candidate {
            let mut backend = MemoryBatch::new(fonts, files, evidence);
            let plan = prepare(
                &mut backend,
                &[BatchSelection::InstallLocal(candidate.clone())],
                fonts,
                &cancel,
            )?;
            let execution = batch::execute_batch(&mut backend, &plan, &cancel, |_| {});
            report.check(format!("batch_{}_conflict_blocks_replacement",name_key(name)),plan.items.len()==1
                && plan.items[0].disposition==BatchDisposition::Blocked && !plan.items[0].reasons.is_empty() && backend.mutations.is_empty(),
                json!({"candidate":face_key(candidate),"disposition":plan.items.first().map(|i|i.disposition),"mutations":backend.mutations.len()}));
            report.batch_runs.push(json!({"name":format!("{}_collision_blocked",name_key(name)),"plan":plan,"execution":execution}));
        } else {
            report.check(
                format!("batch_{}_conflict_blocks_replacement", name_key(name)),
                false,
                json!({"missing_actual_official_candidate":name}),
            );
        }
    }
    let mut installed_collections: BTreeMap<String, &FontFace> = BTreeMap::new();
    for face in fonts
        .iter()
        .filter(|f| installed(f) && sample(f) == Some(SAMPLES[3]))
    {
        installed_collections
            .entry(path_key(&face.path))
            .or_insert(face);
    }
    let selected: Vec<_> = installed_collections.values().copied().collect();
    if !selected.is_empty() {
        let mut backend = MemoryBatch::new(fonts, files, evidence);
        let mut plan = prepare(
            &mut backend,
            &[BatchSelection::UninstallLocal(selected[0].clone())],
            fonts,
            &cancel,
        )?;
        let selections: Vec<_> = fonts
            .iter()
            .filter(|f| installed(f) && sample(f) == Some(SAMPLES[3]))
            .map(|f| BatchSelection::UninstallLocal(f.clone()))
            .collect();
        let other = prepare(&mut backend, &selections, fonts, &cancel)?;
        plan.merge(other);
        let complete = plan.items.len() == selected.len()
            && plan.items.iter().all(|item| {
                let expected = files.get(&path_key(&item.path));
                item.disposition == BatchDisposition::Ready
                    && item.keep_backup
                    && item.scope == scope(&item.faces[0])
                    && expected.is_some_and(|known| {
                        known.len() == item.faces.len()
                            && known
                                .iter()
                                .all(|a| item.faces.iter().any(|b| face_key(a) == face_key(b)))
                    })
            });
        report.check("batch_ttc_merge_deduplicates_whole_files_preserves_scope_backup",complete,
            json!({"physical_files":selected.len(),"items":plan.items.len(),"listed_faces":plan.items.iter().map(|i|i.faces.len()).sum::<usize>()}));
        let mut callbacks = Vec::new();
        let execution =
            batch::execute_batch(&mut backend, &plan, &cancel, |row| callbacks.push(row));
        report.check("batch_ttc_executes_once_per_physical_file_memory_only",complete && callbacks.len()==plan.items.len()
            && execution.results.iter().all(|r|r.status==BatchResultStatus::Succeeded)
            && backend.mutations.len()==selected.len() && backend.mutations.iter().all(|m|m.keep_backup),
            json!({"callbacks":callbacks.len(),"transactions":backend.mutations.len(),"actual_native_operations":0}));
        report.batch_runs.push(json!({"name":"ttc_whole_file_memory_uninstall","plan":plan,"execution":execution,"memory_mutations":backend.mutations}));
        let mut backend = MemoryBatch::new(fonts, files, evidence);
        let plan = prepare(&mut backend, &selections, fonts, &cancel)?;
        let mut changed = plan.clone();
        changed.items[0].faces[0]
            .version
            .push_str(" unconfirmed change");
        let execution = batch::execute_batch(&mut backend, &changed, &cancel, |_| {});
        report.check(
            "batch_changed_confirmation_cannot_execute",
            backend.mutations.is_empty()
                && execution
                    .results
                    .iter()
                    .all(|row| row.status == BatchResultStatus::Failed),
            json!({"results":execution.results,"mutations":backend.mutations.len()}),
        );
    } else {
        report.check(
            "batch_ttc_merge_deduplicates_whole_files_preserves_scope_backup",
            false,
            json!({"missing":"actual installed Source Han TTC"}),
        );
    }
    if selected.len() >= 2 {
        let mut backend = MemoryBatch::new(fonts, files, evidence);
        let selections: Vec<_> = selected
            .iter()
            .map(|f| BatchSelection::UninstallLocal((*f).clone()))
            .collect();
        let cancel = Arc::new(AtomicBool::new(false));
        let plan = prepare(&mut backend, &selections, fonts, &cancel)?;
        backend.cancel_during_transaction = Some(cancel.clone());
        let mut callbacks = Vec::new();
        let execution =
            batch::execute_batch(&mut backend, &plan, &cancel, |row| callbacks.push(row));
        let first = &plan.items[0].path;
        let first_completed = !backend
            .installed
            .iter()
            .any(|f| path_key(&f.path) == path_key(first));
        report.check("batch_cancel_finishes_in_flight_keeps_completed_and_reports_remaining",execution.cancelled && backend.mutations.len()==1
            && callbacks.len()==plan.items.len() && execution.results[0].status==BatchResultStatus::Succeeded
            && execution.results.iter().skip(1).all(|r|r.status==BatchResultStatus::Cancelled) && first_completed,
            json!({"results":execution.results,"callbacks":callbacks.len(),"completed_not_rolled_back":first_completed,"transactions":backend.mutations.len()}));
        report.batch_runs.push(json!({"name":"ttc_cancel_memory_only","plan":plan,"execution":execution,"memory_mutations":backend.mutations}));
        let mut backend = MemoryBatch::new(fonts, files, evidence);
        let cancel = AtomicBool::new(false);
        let plan = prepare(&mut backend, &selections, fonts, &cancel)?;
        backend.fail_path = Some(path_key(&plan.items[0].path));
        let mut callbacks = Vec::new();
        let execution =
            batch::execute_batch(&mut backend, &plan, &cancel, |row| callbacks.push(row));
        report.check(
            "batch_failure_reports_each_item_and_continues_independent_files",
            callbacks.len() == plan.items.len()
                && execution.results[0].status == BatchResultStatus::Failed
                && execution
                    .results
                    .iter()
                    .skip(1)
                    .all(|r| r.status == BatchResultStatus::Succeeded),
            json!({"results":execution.results,"callbacks":callbacks.len()}),
        );
        report.batch_runs.push(json!({"name":"ttc_failure_memory_only","plan":plan,"execution":execution,"memory_mutations":backend.mutations}));
    } else {
        report.check(
            "batch_cancel_finishes_in_flight_keeps_completed_and_reports_remaining",
            false,
            json!({"missing":"two actual installed TTC physical files"}),
        );
        report.check(
            "batch_failure_reports_each_item_and_continues_independent_files",
            false,
            json!({"missing":"two actual installed TTC physical files"}),
        );
    }
    Ok(())
}

struct NoNetwork;
impl OfficialFontTransport for NoNetwork {
    fn fetch(&self, _: &str, _: &AtomicBool, _: u64) -> Result<Vec<u8>> {
        bail!("network is disabled in actual-font acceptance")
    }
}
struct CatalogTemp(PathBuf);
impl CatalogTemp {
    fn new() -> Result<Self> {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let path = std::env::temp_dir().join(format!(
            "font-manager-readonly-acceptance-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}
impl Drop for CatalogTemp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "Requires explicit actual-font baseline/report environment variables"]
    fn actual_font_workflow_acceptance() -> anyhow::Result<()> {
        super::run_from_environment()
    }
}
