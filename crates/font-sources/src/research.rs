//! Exact-family source research, independent of LicenseAssessment/LicenseEvidence.
//! The queue writes only its own JSON cache. HTTP documents are reading material;
//! neither a citation nor HTTP 200 authenticates or licenses installed font bytes.
use crate::{Sources, transport};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use font_core::model::FontFace;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration as StdDuration,
};
use url::Url;

const BUNDLED: &str = include_str!("../../../assets/source-research.json");
const MAX_JSON: usize = 32 * 1024 * 1024;
const MAX_BODY: u64 = 2 * 1024 * 1024;
const TTL_SECONDS: i64 = 7 * 24 * 60 * 60;
const MAX_REQUESTS: usize = 8;
static BUNDLE: OnceLock<std::result::Result<SourceResearchBundle, String>> = OnceLock::new();

/// Heterogeneous investigator findings are retained without coercing their
/// classification into an installed-file license verdict. family/name aliases
/// permit direct import of the existing per-family investigation JSON.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SourceResearchRecord {
    pub family_key: String,
    #[serde(alias = "family", alias = "name")]
    pub family_name: String,
    pub classification: String,
    pub primary_sources: Value,
    pub checks: Vec<Value>,
    pub missing: Value,
    pub next_action: Value,
    pub version_scope: Value,
    pub checked_at: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// A curated manufacturer's search or official directory. Without a query
/// parameter the fetched directory is inspected for an exact family and links.
/// Only the family name is sent in an optional search query; SHA/version stay local.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SourceResearchDiscovery {
    pub url: String,
    pub family_query_param: Option<String>,
    pub manufacturer_contains: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct SourceResearchBundle {
    pub schema_version: u32,
    pub revision: String,
    pub checked_at: Option<String>,
    /// Exact DNS hostnames. No suffix, wildcard, font-metadata or redirect trust.
    pub trusted_domains: Vec<String>,
    pub discovery: Vec<SourceResearchDiscovery>,
    pub entries: Vec<SourceResearchRecord>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}
impl Default for SourceResearchBundle {
    fn default() -> Self {
        Self {
            schema_version: 1,
            revision: String::new(),
            checked_at: None,
            trusted_domains: vec![],
            discovery: vec![],
            entries: vec![],
            extra: BTreeMap::new(),
        }
    }
}
impl SourceResearchBundle {
    pub fn from_json(json: &str) -> Result<Self> {
        ensure!(
            json.len() <= MAX_JSON,
            "source research bundle exceeds size limit"
        );
        let bundle: Self = serde_json::from_str(json).context("invalid source research bundle")?;
        bundle.validate()?;
        Ok(bundle)
    }
    fn validate(&self) -> Result<()> {
        ensure!(
            self.schema_version == 1 && self.entries.len() <= 20_000,
            "unsupported source research bundle schema or size"
        );
        let mut keys = BTreeSet::new();
        let mut names = BTreeSet::new();
        for entry in &self.entries {
            ensure!(
                !entry.family_key.trim().is_empty()
                    && !normalized(&entry.family_name).is_empty()
                    && keys.insert(&entry.family_key)
                    && names.insert(normalized(&entry.family_name)),
                "duplicate or malformed exact-family research entry"
            );
        }
        for host in &self.trusted_domains {
            ensure!(
                valid_domain(host),
                "research trust requires exact public DNS hostnames"
            );
        }
        for discovery in &self.discovery {
            validate_url(self, &discovery.url)?;
            ensure!(
                discovery
                    .family_query_param
                    .as_ref()
                    .is_none_or(|q| !q.is_empty() && q.len() <= 80),
                "invalid official discovery search parameter"
            );
        }
        Ok(())
    }
}
pub fn bundled_source_research() -> Result<&'static SourceResearchBundle> {
    BUNDLE
        .get_or_init(|| SourceResearchBundle::from_json(BUNDLED).map_err(|e| format!("{e:#}")))
        .as_ref()
        .map_err(|e| anyhow::anyhow!("{e}"))
}

/// Checked means the curated source was refreshed, never that local bytes are
/// licensed. ResearchPending may have a recent, real but inconclusive check.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceResearchState {
    #[default]
    ResearchPending,
    Checked,
    ResearchError,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SourceResearchCheck {
    pub url: String,
    pub kind: String,
    pub checked_at: String,
    pub http_status: Option<u16>,
    pub content_type: Option<String>,
    pub body_bytes: u64,
    pub body_sha256: Option<String>,
    /// Bounded plain-text excerpt, not raw HTML or a permission decision.
    pub summary: String,
    pub exact_family_mentioned: bool,
    pub error: Option<String>,
    pub reused_response: bool,
    /// These identifiers are stored locally only; never included in HTTP.
    pub input_signature: String,
    pub source_signature: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SourceResearchEntry {
    pub family_key: String,
    pub family_name: String,
    pub record: SourceResearchRecord,
    pub state: SourceResearchState,
    pub queued: bool,
    pub queue_reason: Option<String>,
    pub checked_at: Option<String>,
    pub next_retry_at: Option<String>,
    pub last_attempt_at: Option<String>,
    pub attempts: u32,
    pub last_error: Option<String>,
    pub message: String,
    pub input_signature: String,
    pub source_signature: String,
    pub http_checks: Vec<SourceResearchCheck>,
    /// Discovered reading links remain references, not accepted font assets.
    pub discovered_sources: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SourceResearchReport {
    pub bundle_revision: String,
    pub entries: Vec<SourceResearchEntry>,
    pub pending: usize,
    pub checked: usize,
    pub errors: usize,
    pub queued: usize,
    pub cancelled: bool,
}
#[derive(Clone, Debug)]
pub struct SourceResearchProgress {
    pub completed: usize,
    pub total: usize,
    pub family_key: String,
    pub family_name: String,
    pub message: String,
}

/// An injectable, isolated document boundary for deterministic tests. Queue
/// validation still enforces domain, redirect, body and cancellation checks.
#[derive(Clone, Debug)]
pub struct SourceResearchHttpResponse {
    pub final_url: String,
    pub status: u16,
    pub content_type: Option<String>,
    pub body: Vec<u8>,
}
pub trait SourceResearchTransport: Send + Sync {
    fn fetch(
        &self,
        url: &str,
        cancel: &AtomicBool,
        maximum: u64,
    ) -> Result<SourceResearchHttpResponse>;
}
struct ResearchHttpClient(reqwest::blocking::Client);
impl ResearchHttpClient {
    fn new() -> Result<Self> {
        Ok(Self(
            reqwest::blocking::Client::builder()
                .user_agent("FontManager/0.1 (official source research; reading only)")
                .https_only(true)
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(StdDuration::from_secs(6))
                .timeout(StdDuration::from_secs(20))
                .build()?,
        ))
    }
}
impl SourceResearchTransport for ResearchHttpClient {
    fn fetch(
        &self,
        target: &str,
        cancel: &AtomicBool,
        maximum: u64,
    ) -> Result<SourceResearchHttpResponse> {
        transport::check_cancel(cancel)?;
        let mut response = self
            .0
            .get(target)
            .send()
            .context("official source request failed")?;
        ensure!(
            response.content_length().is_none_or(|n| n <= maximum),
            "source research response exceeds size limit"
        );
        let final_url = response.url().to_string();
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let expected = response.content_length();
        let mut body = Vec::new();
        let mut chunk = [0; 16 * 1024];
        loop {
            transport::check_cancel(cancel)?;
            let n = response
                .read(&mut chunk)
                .context("official source body interrupted")?;
            if n == 0 {
                break;
            }
            ensure!(
                body.len() as u64 + n as u64 <= maximum,
                "source research response exceeds size limit"
            );
            body.extend_from_slice(&chunk[..n]);
        }
        ensure!(
            expected.is_none_or(|n| n == body.len() as u64),
            "official source body truncated"
        );
        Ok(SourceResearchHttpResponse {
            final_url,
            status,
            content_type,
            body,
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct QueueData {
    schema_version: u32,
    entries: BTreeMap<String, SourceResearchEntry>,
}
impl Default for QueueData {
    fn default() -> Self {
        Self {
            schema_version: 1,
            entries: BTreeMap::new(),
        }
    }
}

/// Persisted incremental work. Call on a worker with an application-owned or
/// temporary test path; no font file, database, platform or installer is touched.
/// A queue instance is used serially. Sources additionally locks its clones.
pub struct SourceResearchQueue {
    path: PathBuf,
    data: QueueData,
}
impl SourceResearchQueue {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let data = match fs::metadata(&path) {
            Ok(meta) => {
                ensure!(
                    meta.is_file() && meta.len() <= MAX_JSON as u64,
                    "invalid or oversized source research cache"
                );
                let data: QueueData =
                    serde_json::from_reader(BufReader::new(fs::File::open(&path)?))
                        .context("source research cache is corrupt; existing file preserved")?;
                ensure!(
                    data.schema_version == 1 && data.entries.len() <= 20_000,
                    "unsupported source research cache schema or size"
                );
                data
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => QueueData::default(),
            Err(e) => return Err(e).context("cannot inspect source research cache"),
        };
        Ok(Self { path, data })
    }
    fn save(&self) -> Result<()> {
        let parent = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(parent).context("cannot create source research cache directory")?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        {
            let mut writer = BufWriter::new(&mut file);
            serde_json::to_writer_pretty(&mut writer, &self.data)?;
            writer.flush()?;
        }
        ensure!(
            file.as_file().metadata()?.len() <= MAX_JSON as u64,
            "source research cache exceeds size limit"
        );
        file.flush()?;
        file.as_file().sync_all()?;
        file.persist(&self.path)
            .map_err(|e| e.error)
            .context("cannot publish source research checkpoint")?;
        Ok(())
    }

    /// Reconcile scan input without HTTP. Existing research is seeded with its
    /// actual check date, so fresh cached evidence is not re-fetched.
    pub fn snapshot(
        &mut self,
        bundle: &SourceResearchBundle,
        fonts: &[FontFace],
        now: DateTime<Utc>,
    ) -> Result<SourceResearchReport> {
        let active = self.reconcile(bundle, fonts, now)?;
        self.save()?;
        Ok(self.report(bundle, &active, false))
    }

    /// Fetch only due families. Successful requests are checkpointed separately
    /// before checking cancellation; retries resume without erasing results.
    /// The transport is injected for offline fixtures; Sources uses safe HTTPS.
    pub fn run(
        &mut self,
        bundle: &SourceResearchBundle,
        fonts: &[FontFace],
        now: DateTime<Utc>,
        network: &dyn SourceResearchTransport,
        cancel: &AtomicBool,
        mut progress: impl FnMut(SourceResearchProgress),
    ) -> Result<SourceResearchReport> {
        let active = self.reconcile(bundle, fonts, now)?;
        self.save()?;
        let work: Vec<_> = active
            .iter()
            .filter(|k| self.data.entries[*k].queued)
            .cloned()
            .collect();
        let mut memo = BTreeMap::new();
        for (completed, key) in work.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let mut entry = self.data.entries[key].clone();
            progress(SourceResearchProgress {
                completed,
                total: work.len(),
                family_key: key.clone(),
                family_name: entry.family_name.clone(),
                message: "正在查询官方来源与许可文件".into(),
            });
            let manufacturers: Vec<_> = fonts
                .iter()
                .filter(|f| normalized(&f.family) == normalized(&entry.family_name))
                .map(|f| f.manufacturer.as_str())
                .collect();
            let finished = research_entry(
                bundle,
                &mut entry,
                &manufacturers,
                now,
                network,
                cancel,
                &mut memo,
                &mut |checkpoint| {
                    self.data.entries.insert(key.clone(), checkpoint.clone());
                    self.save()
                },
            )?;
            self.data.entries.insert(key.clone(), entry.clone());
            self.save()?;
            if !finished {
                break;
            }
            progress(SourceResearchProgress {
                completed: completed + 1,
                total: work.len(),
                family_key: key.clone(),
                family_name: entry.family_name,
                message: entry.message,
            });
        }
        Ok(self.report(bundle, &active, cancel.load(Ordering::Relaxed)))
    }

    fn reconcile(
        &mut self,
        bundle: &SourceResearchBundle,
        fonts: &[FontFace],
        now: DateTime<Utc>,
    ) -> Result<Vec<String>> {
        bundle.validate()?;
        let mut grouped: BTreeMap<String, Vec<&FontFace>> = BTreeMap::new();
        for face in fonts {
            let name = normalized(&face.family);
            let key = if name.is_empty() {
                format!("unnamed:{}:{}", face.sha256, face.face_index)
            } else {
                name
            };
            grouped.entry(key).or_default().push(face);
        }
        ensure!(grouped.len() <= 20_000, "too many source research families");
        let mut active = Vec::new();
        for (name, faces) in grouped {
            let seed = bundle
                .entries
                .iter()
                .find(|e| normalized(&e.family_name) == name);
            let family_key = seed
                .map(|r| r.family_key.clone())
                .unwrap_or_else(|| digest(name.as_bytes())[..20].to_owned());
            let record = seed
                .cloned()
                .unwrap_or_else(|| pending_record(&family_key, &faces[0].family));
            let input_signature = input_signature(&faces)?;
            let manufacturers: Vec<_> = faces.iter().map(|f| f.manufacturer.as_str()).collect();
            let source_signature = digest(&serde_json::to_vec(&json!({
                "record": record, "domains": bundle.trusted_domains,
                "discovery": matching_discovery(bundle, &manufacturers),
            }))?);
            let seeded_at = seed.and_then(|record| seed_checked_at(record, bundle, now));
            let is_new = !self.data.entries.contains_key(&family_key);
            let entry = self
                .data
                .entries
                .entry(family_key.clone())
                .or_insert_with(|| {
                    let state = classification_state(&record.classification);
                    let checked_at = seeded_at.map(|t| t.to_rfc3339());
                    SourceResearchEntry {
                        family_key: family_key.clone(),
                        family_name: record.family_name.clone(),
                        record: record.clone(),
                        state,
                        checked_at: checked_at.clone(),
                        next_retry_at: seeded_at
                            .map(|t| (t + Duration::seconds(TTL_SECONDS)).to_rfc3339()),
                        input_signature: input_signature.clone(),
                        source_signature: source_signature.clone(),
                        message: if checked_at.is_some() {
                            "使用已调查的逐家族来源记录；引用不能证明本机字节授权".into()
                        } else {
                            "待查询精确家族的官方来源".into()
                        },
                        ..Default::default()
                    }
                });
            let mut reason = None;
            if entry.input_signature != input_signature {
                reason = Some("本机版本、指纹或厂家元数据变化".to_owned());
            } else if entry.source_signature != source_signature {
                entry.record = record.clone();
                reason = Some("官方来源或研究记录变化".to_owned());
            } else if entry.checked_at.is_none() && entry.next_retry_at.is_none() {
                reason = Some("新增家族或尚无实际来源检查".to_owned());
            }
            if is_new && seeded_at.is_some() && seed_version_changed(&record, &faces) {
                reason = Some("本机版本与既有研究的版本范围不同".into());
            }
            if let Some(reason) = reason {
                entry.input_signature = input_signature;
                entry.source_signature = source_signature;
                entry.state = SourceResearchState::ResearchPending;
                entry.next_retry_at = Some(now.to_rfc3339());
                entry.queue_reason = Some(reason);
                entry.attempts = 0;
                entry.last_error = None;
            }
            entry.queued = entry
                .next_retry_at
                .as_deref()
                .and_then(parse_time)
                .is_none_or(|t| t <= now);
            if entry.queued && entry.queue_reason.is_none() {
                entry.queue_reason = Some("研究结果已超过七天或失败退避已到期".into());
                if entry.state == SourceResearchState::Checked {
                    entry.state = SourceResearchState::ResearchPending;
                }
            }
            active.push(family_key);
        }
        ensure!(
            self.data.entries.len() <= 20_000,
            "source research cache family limit reached"
        );
        Ok(active)
    }
    fn report(
        &self,
        bundle: &SourceResearchBundle,
        active: &[String],
        cancelled: bool,
    ) -> SourceResearchReport {
        let entries: Vec<_> = active
            .iter()
            .filter_map(|k| self.data.entries.get(k).cloned())
            .collect();
        SourceResearchReport {
            bundle_revision: bundle.revision.clone(),
            pending: entries
                .iter()
                .filter(|e| e.state == SourceResearchState::ResearchPending)
                .count(),
            checked: entries
                .iter()
                .filter(|e| e.state == SourceResearchState::Checked)
                .count(),
            errors: entries
                .iter()
                .filter(|e| e.state == SourceResearchState::ResearchError)
                .count(),
            queued: entries.iter().filter(|e| e.queued).count(),
            entries,
            cancelled,
        }
    }
}

impl Sources {
    /// Offline bootstrap/cache snapshot. The research cache is separate from the
    /// font database, installed-file assessments and accepted LicenseEvidence.
    pub fn source_research_snapshot(&self, fonts: &[FontFace]) -> Result<SourceResearchReport> {
        let _guard = self
            .research_lock
            .lock()
            .map_err(|_| anyhow::anyhow!("source research lock poisoned"))?;
        SourceResearchQueue::open(self.paths.root.join("source-research-cache.json"))?.snapshot(
            bundled_source_research()?,
            fonts,
            Utc::now(),
        )
    }
    /// Blocking background work. UI callers supply their scan, cancellation flag
    /// and progress callback. No font bytes, hash or version metadata are uploaded.
    pub fn run_source_research(
        &self,
        fonts: &[FontFace],
        cancel: &AtomicBool,
        progress: impl FnMut(SourceResearchProgress),
    ) -> Result<SourceResearchReport> {
        let _guard = self
            .research_lock
            .lock()
            .map_err(|_| anyhow::anyhow!("source research lock poisoned"))?;
        let mut queue =
            SourceResearchQueue::open(self.paths.root.join("source-research-cache.json"))?;
        // Do not even create a network client when the whole bundle is fresh.
        let now = Utc::now();
        let snapshot = queue.snapshot(bundled_source_research()?, fonts, now)?;
        if snapshot.queued == 0 || cancel.load(Ordering::Relaxed) {
            return Ok(SourceResearchReport {
                cancelled: cancel.load(Ordering::Relaxed),
                ..snapshot
            });
        }
        queue.run(
            bundled_source_research()?,
            fonts,
            now,
            &ResearchHttpClient::new()?,
            cancel,
            progress,
        )
    }
}

fn normalized(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}
fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn parse_time(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|d| d.with_timezone(&Utc))
        .or_else(|| {
            NaiveDate::parse_from_str(value, "%Y-%m-%d")
                .ok()?
                .and_hms_opt(0, 0, 0)
                .map(|d| d.and_utc())
        })
}
fn seed_checked_at(
    record: &SourceResearchRecord,
    bundle: &SourceResearchBundle,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    if record.checks.is_empty() {
        return None;
    }
    let check_dates = record.checks.iter().filter_map(|check| {
        ["checked_at", "fetched_at", "accessed_at", "date"]
            .iter()
            .filter_map(|key| check.get(*key).and_then(Value::as_str).and_then(parse_time))
            .max()
    });
    let entry_time = check_dates
        .chain(record.checked_at.as_deref().and_then(parse_time))
        .filter(|t| *t <= now)
        .max();
    entry_time.or_else(|| {
        bundle
            .checked_at
            .as_deref()
            .and_then(parse_time)
            .filter(|t| *t <= now)
    })
}
fn classification_state(classification: &str) -> SourceResearchState {
    match classification {
        "ResearchError" => SourceResearchState::ResearchError,
        "" | "ResearchPending" => SourceResearchState::ResearchPending,
        _ => SourceResearchState::Checked,
    }
}
fn pending_record(key: &str, family: &str) -> SourceResearchRecord {
    SourceResearchRecord {
        family_key: key.into(),
        family_name: family.into(),
        classification: "ResearchPending".into(),
        primary_sources: json!([]),
        checks: vec![],
        missing: json!(["缺少精确家族的一手来源与适用版本证据"]),
        next_action: json!(
            "查询受信官方字体目录或厂家官网；仍无法定位时手动补充确切厂家和官方家族页面"
        ),
        version_scope: json!({"comparison":"Not performed"}),
        ..Default::default()
    }
}
fn input_signature(faces: &[&FontFace]) -> Result<String> {
    let mut rows = faces
        .iter()
        .map(|f| {
            serde_json::to_string(&json!([
                f.family,
                f.version,
                f.sha256,
                f.face_index,
                f.subfamily,
                f.manufacturer,
                f.license_url
            ]))
        })
        .collect::<std::result::Result<Vec<_>, _>>()?;
    rows.sort();
    rows.dedup();
    Ok(digest(&serde_json::to_vec(&rows)?))
}
fn seed_version_changed(record: &SourceResearchRecord, faces: &[&FontFace]) -> bool {
    let Some(expected) = record
        .version_scope
        .get("installed_metadata")
        .and_then(Value::as_array)
    else {
        return false;
    };
    let expected: BTreeSet<_> = expected.iter().filter_map(Value::as_str).collect();
    !expected.is_empty() && faces.iter().any(|f| !expected.contains(f.version.as_str()))
}
fn matching_discovery<'a>(
    bundle: &'a SourceResearchBundle,
    manufacturers: &[&str],
) -> Vec<&'a SourceResearchDiscovery> {
    bundle
        .discovery
        .iter()
        .filter(|rule| {
            rule.manufacturer_contains.is_empty()
                || rule.manufacturer_contains.iter().any(|needle| {
                    !needle.trim().is_empty()
                        && manufacturers
                            .iter()
                            .any(|m| normalized(m).contains(&normalized(needle)))
                })
        })
        .collect()
}
fn valid_domain(host: &str) -> bool {
    host == host.to_ascii_lowercase()
        && host.contains('.')
        && !host.ends_with('.')
        && ![
            ".local",
            ".localhost",
            ".internal",
            ".test",
            ".invalid",
            ".example",
        ]
        .iter()
        .any(|s| host.ends_with(s))
        && matches!(url::Host::parse(host), Ok(url::Host::Domain(ref d)) if d == host)
        && host.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
}
fn validate_url(bundle: &SourceResearchBundle, value: &str) -> Result<Url> {
    ensure!(value.len() <= 8192, "official research URL too long");
    let mut url = Url::parse(value).context("invalid official research URL")?;
    let host = url.host_str().unwrap_or_default();
    ensure!(
        url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && url.port_or_known_default() == Some(443)
            && valid_domain(host)
            && bundle.trusted_domains.iter().any(|allowed| allowed == host),
        "official research URL is outside bundled HTTPS domain trust"
    );
    let path = url.path().to_ascii_lowercase();
    ensure!(
        ![
            ".ttf", ".otf", ".ttc", ".otc", ".woff", ".woff2", ".zip", ".exe", ".msi", ".dmg"
        ]
        .iter()
        .any(|ext| path.ends_with(ext)),
        "font binaries and installers are not research documents"
    );
    url.set_fragment(None);
    Ok(url)
}
fn reading_urls(value: &Value, output: &mut Vec<String>) {
    match value {
        Value::String(s) if s.starts_with("https://") || s.starts_with("http://") => {
            if !output.contains(s) {
                output.push(s.clone());
            }
        }
        Value::Array(items) => {
            for v in items {
                reading_urls(v, output);
            }
        }
        Value::Object(items) => {
            for v in items.values() {
                reading_urls(v, output);
            }
        }
        _ => {}
    }
}

type DocumentMemo = BTreeMap<String, std::result::Result<Arc<SourceResearchHttpResponse>, String>>;

#[allow(clippy::too_many_arguments)]
fn research_entry(
    bundle: &SourceResearchBundle,
    entry: &mut SourceResearchEntry,
    manufacturers: &[&str],
    now: DateTime<Utc>,
    network: &dyn SourceResearchTransport,
    cancel: &AtomicBool,
    memo: &mut DocumentMemo,
    checkpoint: &mut impl FnMut(&SourceResearchEntry) -> Result<()>,
) -> Result<bool> {
    entry.last_attempt_at = Some(now.to_rfc3339());
    checkpoint(entry)?;
    let mut primary = Vec::new();
    reading_urls(&entry.record.primary_sources, &mut primary);
    if let Some(links) = entry.record.extra.get("license_urls") {
        reading_urls(links, &mut primary);
    }
    for link in &entry.discovered_sources {
        if !primary.contains(link) {
            primary.push(link.clone());
        }
    }
    let mut targets: Vec<(String, String)> = primary
        .iter()
        .take(4)
        .map(|u| (u.clone(), "official-source".into()))
        .collect();
    let needs_discovery = primary.is_empty()
        || classification_state(&entry.record.classification) != SourceResearchState::Checked;
    let discovery = matching_discovery(bundle, manufacturers);
    if needs_discovery {
        for rule in discovery.iter().take(2) {
            if let Ok(mut url) = validate_url(bundle, &rule.url) {
                if let Some(parameter) = &rule.family_query_param {
                    if entry.family_name.trim().is_empty() {
                        continue;
                    }
                    url.query_pairs_mut()
                        .append_pair(parameter, &entry.family_name);
                }
                let link = url.to_string();
                if !targets.iter().any(|(u, _)| u == &link) {
                    targets.push((link, "official-discovery".into()));
                }
            }
        }
    }
    let mut index = 0;
    let mut successes = 0;
    let mut errors = Vec::new();
    let mut primary_success = false;
    while index < targets.len() && index < MAX_REQUESTS {
        if cancel.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let (link, kind) = targets[index].clone();
        index += 1;
        // Resume a partially completed family using its per-request checkpoint.
        let prior = entry.http_checks.iter().rev().find(|check| {
            check.url == link
                && check.error.is_none()
                && check.input_signature == entry.input_signature
                && check.source_signature == entry.source_signature
                && parse_time(&check.checked_at)
                    .is_some_and(|t| t <= now && now - t < Duration::seconds(TTL_SECONDS))
        });
        let (check, document) = if let Some(check) = prior {
            (check.clone(), None)
        } else {
            let result = fetch_document(bundle, &link, network, cancel, memo);
            if result.is_err() && cancel.load(Ordering::Relaxed) {
                return Ok(false);
            }
            let (mut check, document) =
                inspect_document(&link, &kind, &entry.family_name, result, now);
            check.input_signature = entry.input_signature.clone();
            check.source_signature = entry.source_signature.clone();
            entry.http_checks.push(check.clone());
            if entry.http_checks.len() > 32 {
                entry.http_checks.remove(0);
            }
            checkpoint(entry)?;
            (check, document)
        };
        if let Some(error) = &check.error {
            errors.push(error.clone());
        } else {
            successes += 1;
            primary_success |= kind == "official-source";
            if check.exact_family_mentioned
                && !entry.discovered_sources.contains(&link)
                && kind != "official-discovery"
            {
                entry.discovered_sources.push(link.clone());
            }
            if let Some(document) = document {
                // Search results and directories are only discovery leads. An
                // exact family link is fetched separately; all hops revalidate.
                for discovered in
                    discover_family_links(bundle, &link, &document.body, &entry.family_name)
                {
                    if !entry.discovered_sources.contains(&discovered) {
                        entry.discovered_sources.push(discovered.clone());
                    }
                    if !targets.iter().any(|(u, _)| u == &discovered)
                        && targets.len() < MAX_REQUESTS
                    {
                        targets.push((discovered, "discovered-family-page".into()));
                    }
                }
                checkpoint(entry)?;
            }
        }
        // A failing known URL can still be investigated through an official
        // manufacturer/directory rather than returning catalog candidates only.
        if index == targets.len() && !primary_success && !needs_discovery {
            for rule in discovery.iter().take(2) {
                if let Ok(mut url) = validate_url(bundle, &rule.url) {
                    if let Some(parameter) = &rule.family_query_param {
                        url.query_pairs_mut()
                            .append_pair(parameter, &entry.family_name);
                    }
                    let link = url.to_string();
                    if targets.len() < MAX_REQUESTS && !targets.iter().any(|(u, _)| u == &link) {
                        targets.push((link, "official-discovery".into()));
                    }
                }
            }
        }
    }
    if cancel.load(Ordering::Relaxed) {
        return Ok(false);
    }
    entry.queued = false;
    entry.queue_reason = None;
    if !errors.is_empty() && (successes == 0 || (!primary.is_empty() && !primary_success)) {
        entry.state = SourceResearchState::ResearchError;
        entry.attempts = entry.attempts.saturating_add(1);
        let seconds =
            (300_i64 * 2_i64.pow(entry.attempts.saturating_sub(1).min(9))).min(24 * 60 * 60);
        entry.next_retry_at = Some((now + Duration::seconds(seconds)).to_rfc3339());
        entry.last_error = Some(errors.join("; ").chars().take(1600).collect());
        entry.message = "官方来源查询失败；已保存失败及检查时间，将按退避重试".into();
    } else {
        entry.attempts = 0;
        entry.last_error = None;
        entry.next_retry_at = Some((now + Duration::seconds(TTL_SECONDS)).to_rfc3339());
        if successes > 0 {
            entry.checked_at = Some(now.to_rfc3339());
            entry.state = if classification_state(&entry.record.classification)
                == SourceResearchState::Checked
                && primary_success
            {
                SourceResearchState::Checked
            } else {
                SourceResearchState::ResearchPending
            };
            entry.message = if entry.state == SourceResearchState::Checked {
                "已刷新官方来源正文摘要；本机字节及个人授权仍需独立核验".into()
            } else if entry.discovered_sources.is_empty() {
                "已实际查询官方目录，尚未定位精确家族；需补充厂家或确切官方页面".into()
            } else {
                "已发现官方家族阅读链接，仍待核对版本和适用条款；不能据此核实本机字体".into()
            };
        } else {
            entry.state = SourceResearchState::ResearchPending;
            entry.message =
                "没有可自动查询的受信官方入口；请补充确切厂家与官方家族页面后重查".into();
        }
    }
    entry.discovered_sources.truncate(24);
    checkpoint(entry)?;
    Ok(true)
}

fn fetch_document(
    bundle: &SourceResearchBundle,
    link: &str,
    network: &dyn SourceResearchTransport,
    cancel: &AtomicBool,
    memo: &mut DocumentMemo,
) -> std::result::Result<(Arc<SourceResearchHttpResponse>, bool), String> {
    let target = validate_url(bundle, link).map_err(|e| format!("{e:#}"))?;
    let canonical = target.as_str();
    if let Some(saved) = memo.get(canonical) {
        return saved.clone().map(|response| (response, true));
    }
    let result = network
        .fetch(canonical, cancel, MAX_BODY)
        .map_err(|e| format!("{e:#}"))
        .and_then(|response| {
            let final_url =
                validate_url(bundle, &response.final_url).map_err(|e| format!("{e:#}"))?;
            if final_url != target {
                return Err("official research redirect or changed URL refused".into());
            }
            if response.body.len() as u64 > MAX_BODY {
                return Err("source research response exceeds size limit".into());
            }
            Ok(Arc::new(response))
        });
    // A cancelled request is never memoized as a real research failure.
    if !cancel.load(Ordering::Relaxed) {
        memo.insert(canonical.to_owned(), result.clone());
    }
    result.map(|response| (response, false))
}
fn inspect_document(
    link: &str,
    kind: &str,
    family: &str,
    result: std::result::Result<(Arc<SourceResearchHttpResponse>, bool), String>,
    now: DateTime<Utc>,
) -> (SourceResearchCheck, Option<Arc<SourceResearchHttpResponse>>) {
    let mut check = SourceResearchCheck {
        url: link.into(),
        kind: kind.into(),
        checked_at: now.to_rfc3339(),
        ..Default::default()
    };
    match result {
        Err(error) => {
            check.error = Some(error);
            (check, None)
        }
        Ok((response, reused)) => {
            check.http_status = Some(response.status);
            check.content_type = response.content_type.clone();
            check.body_bytes = response.body.len() as u64;
            check.body_sha256 = Some(digest(&response.body));
            check.reused_response = reused;
            let kind = response
                .content_type
                .as_deref()
                .unwrap_or("")
                .to_ascii_lowercase();
            let is_font = kind.contains("font/")
                || kind.contains("font-sfnt")
                || kind.contains("font-ttf")
                || [b"OTTO".as_slice(), b"ttcf", b"wOFF", b"wOF2", &[0, 1, 0, 0]]
                    .iter()
                    .any(|magic| response.body.starts_with(magic));
            let text = if is_font {
                String::new()
            } else {
                document_text(&response.body)
            };
            check.summary = if is_font {
                "响应为字体二进制；不保存或作为来源文档处理".into()
            } else if kind.contains("pdf") || response.body.starts_with(b"%PDF") {
                "官方PDF文档；已记录正文摘要指纹，文本需人工阅读".into()
            } else {
                excerpt(&text, family)
            };
            check.exact_family_mentioned = family_mentioned(&text, family);
            if !(200..300).contains(&response.status) {
                check.error = Some(if (300..400).contains(&response.status) {
                    format!(
                        "HTTP {}: official research redirect refused",
                        response.status
                    )
                } else {
                    format!("HTTP {} from official source", response.status)
                });
            } else if is_font {
                check.error = Some("font binaries are not research documents".into());
            }
            let usable = check.error.is_none();
            (check, usable.then_some(response))
        }
    }
}
fn document_text(body: &[u8]) -> String {
    // Keep summaries inert: remove tags/script/style, collapse whitespace, and
    // cap output later. Original HTML is neither rendered nor persisted.
    let input = String::from_utf8_lossy(body);
    let mut output = String::new();
    let mut in_tag = false;
    let mut tag = String::new();
    let mut hidden = None;
    for ch in input.chars() {
        if ch == '<' {
            in_tag = true;
            tag.clear();
            continue;
        }
        if in_tag {
            if ch == '>' {
                in_tag = false;
                let token = tag.trim().to_ascii_lowercase();
                if token.starts_with("script") {
                    hidden = Some("script");
                } else if token.starts_with("style") {
                    hidden = Some("style");
                } else if hidden.is_some_and(|h| token == format!("/{h}")) {
                    hidden = None;
                }
                output.push(' ');
            } else if tag.len() < 200 {
                tag.push(ch);
            }
        } else if hidden.is_none() {
            output.push(ch);
        }
    }
    output.split_whitespace().collect::<Vec<_>>().join(" ")
}
fn family_mentioned(text: &str, family: &str) -> bool {
    let text = normalized(text);
    let family = normalized(family);
    !family.is_empty()
        && text.match_indices(&family).any(|(start, _)| {
            let end = start + family.len();
            text[..start]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_alphanumeric())
                && text[end..]
                    .chars()
                    .next()
                    .is_none_or(|c| !c.is_alphanumeric())
        })
}
fn excerpt(text: &str, family: &str) -> String {
    let chars: Vec<_> = text.chars().collect();
    let position = if family.is_empty() {
        0
    } else {
        text.to_lowercase()
            .find(&family.to_lowercase())
            .map(|i| text.to_lowercase()[..i].chars().count())
            .unwrap_or(0)
    };
    chars
        .into_iter()
        .skip(position.saturating_sub(120))
        .take(1200)
        .collect()
}
fn discover_family_links(
    bundle: &SourceResearchBundle,
    base: &str,
    body: &[u8],
    family: &str,
) -> Vec<String> {
    if family.trim().is_empty() {
        return vec![];
    }
    let Ok(base_url) = Url::parse(base) else {
        return vec![];
    };
    let input = String::from_utf8_lossy(body);
    let family_normalized = normalized(family);
    let mut links = BTreeSet::new();
    // Google Fonts' official metadata is a live discovery source independent of
    // the packaged install catalog. A match is a reference requiring review.
    let json_text = input
        .trim_start()
        .strip_prefix(")]}'")
        .unwrap_or(input.trim_start())
        .trim_start();
    if base_url.host_str() == Some("fonts.google.com")
        && base_url.path() == "/metadata/fonts"
        && let Ok(data) = serde_json::from_str::<Value>(json_text)
        && data
            .get("familyMetadataList")
            .and_then(Value::as_array)
            .is_some_and(|list| {
                list.iter().any(|entry| {
                    entry
                        .get("family")
                        .and_then(Value::as_str)
                        .is_some_and(|n| normalized(n) == family_normalized)
                })
            })
    {
        let mut url = base_url.clone();
        url.set_path("/specimen/");
        if let Ok(mut segments) = url.path_segments_mut() {
            segments.pop_if_empty().push(family);
        }
        url.set_query(None);
        if validate_url(bundle, url.as_str()).is_ok() {
            links.insert(url.to_string());
        }
    }
    // Match the complete visible label, not substring family guesses. This
    // handles official font directories without an HTML/parser dependency.
    let lower = input.to_ascii_lowercase();
    let mut offset = 0;
    while let Some(found) = lower[offset..].find("<a ") {
        let start = offset + found;
        let Some(tag_end_delta) = lower[start..].find('>') else {
            break;
        };
        let tag_end = start + tag_end_delta;
        let Some(end_delta) = lower[tag_end..].find("</a>") else {
            break;
        };
        let end = tag_end + end_delta;
        offset = end + 4;
        let label = document_text(input[tag_end + 1..end].as_bytes())
            .replace("&amp;", "&")
            .replace("&#39;", "'");
        if normalized(&label) != family_normalized {
            continue;
        }
        let tag = &input[start..tag_end];
        let tag_lower = tag.to_ascii_lowercase();
        let Some(href_at) = tag_lower.find("href=") else {
            continue;
        };
        let rest = tag[href_at + 5..].trim_start();
        let Some(quote) = rest
            .chars()
            .next()
            .filter(|q| *q == char::from(39) || *q == '"')
        else {
            continue;
        };
        let Some(stop) = rest[1..].find(quote) else {
            continue;
        };
        if let Ok(url) = base_url.join(&rest[1..stop + 1].replace("&amp;", "&"))
            && let Ok(url) = validate_url(bundle, url.as_str())
        {
            links.insert(url.to_string());
        }
        if links.len() >= 4 {
            break;
        }
    }
    links.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use font_core::model::FontOrigin;
    use std::sync::Mutex;
    fn now() -> DateTime<Utc> {
        parse_time("2026-12-08T06:00:00Z").unwrap()
    }
    fn face(name: &str) -> FontFace {
        FontFace {
            id: name.into(),
            path: PathBuf::from("never-read.ttf"),
            face_index: 0,
            family: name.into(),
            subfamily: "Regular".into(),
            full_name: name.into(),
            postscript_name: name.into(),
            version: "Version 1.0".into(),
            manufacturer: "Test Manufacturer".into(),
            license_text: None,
            license_url: None,
            embedding_flags: None,
            sha256: "a".repeat(64),
            origin: FontOrigin::Folder,
            format: "TTF".into(),
            glyph_count: 10,
            is_variable: false,
        }
    }
    fn bundle(names: &[&str], checked: Option<DateTime<Utc>>) -> SourceResearchBundle {
        SourceResearchBundle { revision: "fixture-v1".into(), trusted_domains: vec!["official.fonts.com".into()],
            entries: names.iter().map(|name| SourceResearchRecord {
                family_key: digest(normalized(name).as_bytes())[..20].into(), family_name: (*name).into(),
                classification: "OpenUpstreamReference".into(), primary_sources: json!([format!("https://official.fonts.com/{name}")]),
                checks: checked.map(|t| vec![json!({"operation":"web_fetch","checked_at":t.to_rfc3339()})]).unwrap_or_default(),
                version_scope: json!({"installed_metadata":["Version 1.0"],"comparison":"Not performed"}),
                ..Default::default() }).collect(), ..Default::default() }
    }
    fn response(url: &str, status: u16, body: &str) -> SourceResearchHttpResponse {
        SourceResearchHttpResponse {
            final_url: url.into(),
            status,
            content_type: Some("text/html".into()),
            body: body.as_bytes().to_vec(),
        }
    }
    #[derive(Default)]
    struct Fixture {
        responses: BTreeMap<String, SourceResearchHttpResponse>,
        calls: Mutex<Vec<String>>,
        cancel_after: Option<usize>,
    }
    impl Fixture {
        fn docs(docs: &[(&str, u16, &str)]) -> Self {
            Self {
                responses: docs
                    .iter()
                    .map(|(u, s, b)| ((*u).into(), response(u, *s, b)))
                    .collect(),
                ..Default::default()
            }
        }
        fn count(&self) -> usize {
            self.calls.lock().unwrap().len()
        }
    }
    impl SourceResearchTransport for Fixture {
        fn fetch(
            &self,
            url: &str,
            cancel: &AtomicBool,
            _: u64,
        ) -> Result<SourceResearchHttpResponse> {
            let mut calls = self.calls.lock().unwrap();
            calls.push(url.into());
            if self.cancel_after == Some(calls.len()) {
                cancel.store(true, Ordering::Relaxed);
            }
            self.responses
                .get(url)
                .cloned()
                .with_context(|| format!("unexpected fixture request: {url}"))
        }
    }
    struct NoNetwork;
    impl SourceResearchTransport for NoNetwork {
        fn fetch(&self, _: &str, _: &AtomicBool, _: u64) -> Result<SourceResearchHttpResponse> {
            panic!("fresh research must not perform HTTP")
        }
    }
    #[test]
    fn heterogeneous_findings_keep_family_alias_and_original_evidence() {
        let parsed = SourceResearchBundle::from_json(&json!({"schema_version":1,"entries":[{
            "family_key":"exact","family":"A-Book","classification":"OfficialVersionMissing",
            "primary_sources":[{"url":"https://official.fonts.com/a","evidence":{"status":200}}],
            "checks":[{"query":"A-Book","checked_at":"2026-12-08T05:00:00Z"}],"missing":["revision"],
            "next_action":{"manual":"receipt"},"version_scope":{"local":"1.0"},"publisher":"Publisher A"}]}).to_string()).unwrap();
        assert_eq!(parsed.entries[0].family_name, "A-Book");
        assert_eq!(parsed.entries[0].extra["publisher"], "Publisher A");
        assert!(parsed.entries[0].next_action.is_object());
        assert_ne!(normalized("A-Book"), normalized("ABook"));
        assert!(bundled_source_research().is_ok());
    }
    #[test]
    fn public_bundle_has_no_personal_records_and_queues_local_families() {
        let seed = bundled_source_research().unwrap();
        assert!(seed.entries.is_empty());
        assert!(seed.checked_at.is_none());
        assert!(seed.extra.is_empty());
        assert!(!seed.discovery.is_empty());
        let temp = tempfile::tempdir().unwrap();
        let mut queue = SourceResearchQueue::open(temp.path().join("queue.json")).unwrap();
        let report = queue
            .snapshot(seed, &[face("Example Family")], now())
            .unwrap();
        assert_eq!(report.entries.len(), 1);
        assert_eq!(report.queued, 1);
        assert_eq!(report.checked, 0);
    }
    #[test]
    fn fresh_family_seed_uses_no_http_and_survives_restart() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("queue.json");
        let names: Vec<_> = (0..64).map(|i| format!("Family{i}")).collect();
        let refs: Vec<_> = names.iter().map(String::as_str).collect();
        let mut seed = bundle(&refs, Some(now() - Duration::hours(1)));
        seed.entries[0].classification = "ResearchPending".into();
        let fonts: Vec<_> = names.iter().map(|n| face(n)).collect();
        let report = SourceResearchQueue::open(&path)
            .unwrap()
            .run(
                &seed,
                &fonts,
                now(),
                &NoNetwork,
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap();
        assert_eq!(
            (
                report.entries.len(),
                report.checked,
                report.pending,
                report.queued
            ),
            (64, 63, 1, 0)
        );
        assert_eq!(
            SourceResearchQueue::open(&path)
                .unwrap()
                .snapshot(&seed, &fonts, now() + Duration::days(6))
                .unwrap()
                .queued,
            0
        );
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    }
    #[test]
    fn version_sha_source_changes_and_seven_day_ttl_queue_exact_families() {
        let temp = tempfile::tempdir().unwrap();
        let seed = bundle(&["A", "A-Book", "ABook"], Some(now()));
        let mut fonts = vec![face("A"), face("A-Book"), face("ABook")];
        let mut queue = SourceResearchQueue::open(temp.path().join("queue.json")).unwrap();
        assert_eq!(queue.snapshot(&seed, &fonts, now()).unwrap().queued, 0);
        fonts[0].version = "Version 2.0".into();
        let report = queue.snapshot(&seed, &fonts, now()).unwrap();
        assert_eq!(report.queued, 1);
        assert_eq!(
            report
                .entries
                .iter()
                .find(|e| e.queued)
                .unwrap()
                .family_name,
            "A"
        );
        fonts[1].sha256 = "b".repeat(64);
        assert_eq!(queue.snapshot(&seed, &fonts, now()).unwrap().queued, 2);
        let mut changed = seed.clone();
        changed.entries[2].primary_sources = json!(["https://official.fonts.com/revised"]);
        assert_eq!(queue.snapshot(&changed, &fonts, now()).unwrap().queued, 3);
        let temp2 = tempfile::tempdir().unwrap();
        let mut fresh = SourceResearchQueue::open(temp2.path().join("queue.json")).unwrap();
        let original = vec![face("A"), face("A-Book"), face("ABook")];
        fresh.snapshot(&seed, &original, now()).unwrap();
        assert_eq!(
            fresh
                .snapshot(
                    &seed,
                    &original,
                    now() + Duration::days(7) - Duration::seconds(1)
                )
                .unwrap()
                .queued,
            0
        );
        assert_eq!(
            fresh
                .snapshot(&seed, &original, now() + Duration::days(7))
                .unwrap()
                .queued,
            3
        );
    }
    #[test]
    fn order_relocation_and_duplicate_faces_do_not_trigger_research() {
        let temp = tempfile::tempdir().unwrap();
        let seed = bundle(&["A"], Some(now()));
        let mut a = face("A");
        let mut b = face("A");
        b.face_index = 1;
        let mut queue = SourceResearchQueue::open(temp.path().join("queue.json")).unwrap();
        queue
            .snapshot(&seed, &[a.clone(), b.clone()], now())
            .unwrap();
        a.path = "elsewhere.ttf".into();
        a.id = "new-ui-id".into();
        assert_eq!(
            queue
                .snapshot(&seed, &[b, a.clone(), a], now())
                .unwrap()
                .queued,
            0
        );
    }
    #[test]
    fn unknown_family_discovers_and_fetches_exact_official_page_without_promoting_rights() {
        let temp = tempfile::tempdir().unwrap();
        let mut seed = bundle(&[], None);
        seed.discovery.push(SourceResearchDiscovery {
            url: "https://official.fonts.com/directory".into(),
            ..Default::default()
        });
        let network = Fixture::docs(&[
            (
                "https://official.fonts.com/directory",
                200,
                "<a href='/other'>New Family Extra</a><a href='/new'>New Family</a><a href='https://evil.fonts.com/bad'>New Family</a>",
            ),
            (
                "https://official.fonts.com/new",
                200,
                "<h1>New Family</h1>Official terms<script>hidden script</script>",
            ),
        ]);
        let report = SourceResearchQueue::open(temp.path().join("queue.json"))
            .unwrap()
            .run(
                &seed,
                &[face("New Family")],
                now(),
                &network,
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap();
        let entry = &report.entries[0];
        assert_eq!(network.count(), 2);
        assert_eq!(entry.state, SourceResearchState::ResearchPending);
        assert_eq!(entry.record.classification, "ResearchPending");
        assert_eq!(entry.discovered_sources, ["https://official.fonts.com/new"]);
        assert_eq!(entry.http_checks.len(), 2);
        assert_eq!(entry.http_checks[1].http_status, Some(200));
        assert!(!entry.http_checks[1].summary.contains("hidden script"));
        for url in network.calls.lock().unwrap().iter() {
            assert!(!url.contains("Version"));
            assert!(!url.contains(&"a".repeat(64)));
        }
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    }
    #[test]
    fn official_metadata_is_live_exact_discovery_and_shared_per_run() {
        let temp = tempfile::tempdir().unwrap();
        let mut seed = bundle(&[], None);
        seed.trusted_domains.push("fonts.google.com".into());
        seed.discovery.push(SourceResearchDiscovery {
            url: "https://fonts.google.com/metadata/fonts".into(),
            ..Default::default()
        });
        let network = Fixture::docs(&[
            (
                "https://fonts.google.com/metadata/fonts",
                200,
                ")]}'\n{\"familyMetadataList\":[{\"family\":\"New Family\"}]}",
            ),
            (
                "https://fonts.google.com/specimen/New%20Family",
                200,
                "New Family official reference",
            ),
        ]);
        let report = SourceResearchQueue::open(temp.path().join("queue.json"))
            .unwrap()
            .run(
                &seed,
                &[face("New Family"), face("New")],
                now(),
                &network,
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap();
        assert_eq!(network.count(), 2);
        assert_eq!(report.pending, 2);
        assert!(
            report
                .entries
                .iter()
                .find(|e| e.family_name == "New")
                .unwrap()
                .discovered_sources
                .is_empty()
        );
        let found = report
            .entries
            .iter()
            .find(|e| e.family_name == "New Family")
            .unwrap();
        assert_eq!(
            found.discovered_sources,
            ["https://fonts.google.com/specimen/New%20Family"]
        );
        assert!(found.http_checks[0].reused_response);
    }
    #[test]
    fn http_failure_summary_and_backoff_persist_across_restart() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("queue.json");
        let seed = bundle(&["A"], None);
        let network = Fixture::docs(&[(
            "https://official.fonts.com/A",
            503,
            "Temporary official service failure",
        )]);
        let cancel = AtomicBool::new(false);
        let mut queue = SourceResearchQueue::open(&path).unwrap();
        let report = queue
            .run(&seed, &[face("A")], now(), &network, &cancel, |_| {})
            .unwrap();
        let entry = &report.entries[0];
        assert_eq!(report.errors, 1);
        assert_eq!(entry.http_checks[0].http_status, Some(503));
        assert!(entry.http_checks[0].summary.contains("Temporary official"));
        assert_eq!(
            parse_time(entry.next_retry_at.as_ref().unwrap()).unwrap(),
            now() + Duration::minutes(5)
        );
        let mut restarted = SourceResearchQueue::open(&path).unwrap();
        restarted
            .run(
                &seed,
                &[face("A")],
                now() + Duration::minutes(4),
                &NoNetwork,
                &cancel,
                |_| {},
            )
            .unwrap();
        let retry = restarted
            .run(
                &seed,
                &[face("A")],
                now() + Duration::minutes(5),
                &network,
                &cancel,
                |_| {},
            )
            .unwrap();
        assert_eq!(network.count(), 2);
        assert_eq!(retry.entries[0].attempts, 2);
        assert_eq!(
            parse_time(retry.entries[0].next_retry_at.as_ref().unwrap()).unwrap(),
            now() + Duration::minutes(15)
        );
    }
    #[test]
    fn cancellation_checkpoints_successful_requests_and_resumes_remaining_work() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("queue.json");
        let seed = bundle(&["A", "B"], None);
        let mut network = Fixture::docs(&[
            ("https://official.fonts.com/A", 200, "Family A terms"),
            ("https://official.fonts.com/B", 200, "Family B terms"),
        ]);
        network.cancel_after = Some(1);
        let cancel = AtomicBool::new(false);
        let fonts = vec![face("A"), face("B")];
        let stopped = SourceResearchQueue::open(&path)
            .unwrap()
            .run(&seed, &fonts, now(), &network, &cancel, |_| {})
            .unwrap();
        assert!(stopped.cancelled);
        assert_eq!(network.count(), 1);
        assert_eq!(
            stopped
                .entries
                .iter()
                .map(|e| e.http_checks.len())
                .sum::<usize>(),
            1
        );
        cancel.store(false, Ordering::Relaxed);
        let resumed = SourceResearchQueue::open(&path)
            .unwrap()
            .run(&seed, &fonts, now(), &network, &cancel, |_| {})
            .unwrap();
        assert_eq!(network.count(), 2);
        assert_eq!(resumed.checked, 2);
        assert_eq!(resumed.queued, 0);
        assert!(!resumed.cancelled);
        assert!(
            resumed
                .entries
                .iter()
                .all(|e| e.record.classification == "OpenUpstreamReference")
        );
    }
    #[test]
    fn no_trusted_discovery_remains_pending_without_a_fake_check() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("queue.json");
        let seed = bundle(&[], None);
        let report = SourceResearchQueue::open(&path)
            .unwrap()
            .run(
                &seed,
                &[face("Unidentified")],
                now(),
                &NoNetwork,
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap();
        let entry = &report.entries[0];
        assert_eq!(entry.state, SourceResearchState::ResearchPending);
        assert!(entry.checked_at.is_none() && entry.http_checks.is_empty());
        assert!(entry.message.contains("请补充"));
        assert_eq!(report.queued, 0);
        SourceResearchQueue::open(&path)
            .unwrap()
            .run(
                &seed,
                &[face("Unidentified")],
                now() + Duration::hours(1),
                &NoNetwork,
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap();
    }
    #[test]
    fn strict_https_domain_assets_and_redirect_limits_apply_to_injected_transport_too() {
        let seed = bundle(&[], None);
        for url in [
            "http://official.fonts.com/page",
            "https://official.fonts.com.evil.com/page",
            "https://user@official.fonts.com/page",
            "https://127.0.0.1/page",
            "https://official.fonts.com:444/page",
            "https://official.fonts.com/a.ttf",
            "https://official.fonts.com/a.woff2",
            "https://official.fonts.com/a.exe",
        ] {
            assert!(validate_url(&seed, url).is_err(), "{url}");
        }
        let network = Fixture {
            responses: BTreeMap::from([(
                "https://official.fonts.com/page".into(),
                response("https://official.fonts.com/redirected", 200, "redirect"),
            )]),
            ..Default::default()
        };
        assert!(
            fetch_document(
                &seed,
                "https://official.fonts.com/page",
                &network,
                &AtomicBool::new(false),
                &mut BTreeMap::new()
            )
            .unwrap_err()
            .contains("redirect")
        );
        let (check, _) = inspect_document(
            "https://official.fonts.com/page",
            "official-source",
            "A",
            Ok((
                Arc::new(response("https://official.fonts.com/page", 302, "Moved")),
                false,
            )),
            now(),
        );
        assert_eq!(check.http_status, Some(302));
        assert!(check.error.unwrap().contains("redirect"));
    }
    #[test]
    fn oversized_and_disguised_font_bodies_are_not_reading_evidence() {
        let seed = bundle(&[], None);
        let mut data = response("https://official.fonts.com/page", 200, "");
        data.body.resize(MAX_BODY as usize + 1, b'x');
        let network = Fixture {
            responses: BTreeMap::from([("https://official.fonts.com/page".into(), data)]),
            ..Default::default()
        };
        assert!(
            fetch_document(
                &seed,
                "https://official.fonts.com/page",
                &network,
                &AtomicBool::new(false),
                &mut BTreeMap::new()
            )
            .unwrap_err()
            .contains("size limit")
        );
        let (check, doc) = inspect_document(
            "https://official.fonts.com/page",
            "official-source",
            "A",
            Ok((
                Arc::new(response(
                    "https://official.fonts.com/page",
                    200,
                    "OTTOdisguisedfont",
                )),
                false,
            )),
            now(),
        );
        assert!(doc.is_none());
        assert!(check.error.unwrap().contains("font binaries"));
    }

    #[test]
    fn per_entry_check_dates_override_bundle_date_and_pending_versions_do_not_hot_loop() {
        let temp = tempfile::tempdir().unwrap();
        let mut seed = bundle(&["A"], Some(now() - Duration::days(8)));
        seed.checked_at = Some(now().to_rfc3339());
        let mut queue = SourceResearchQueue::open(temp.path().join("old.json")).unwrap();
        assert_eq!(
            queue.snapshot(&seed, &[face("A")], now()).unwrap().queued,
            1
        );
        seed.entries[0].primary_sources = json!([]);
        seed.entries[0].checks =
            vec![json!({"operation":"web_fetch","checked_at":now().to_rfc3339()})];
        let mut new_face = face("A");
        new_face.version = "Version 2.0".into();
        let path = temp.path().join("changed.json");
        let first = SourceResearchQueue::open(&path)
            .unwrap()
            .run(
                &seed,
                &[new_face.clone()],
                now(),
                &NoNetwork,
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap();
        assert_eq!(first.pending, 1);
        assert_eq!(first.queued, 0);
        let second = SourceResearchQueue::open(&path)
            .unwrap()
            .run(
                &seed,
                &[new_face],
                now() + Duration::hours(1),
                &NoNetwork,
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap();
        assert_eq!(second.queued, 0);
        assert!(!family_mentioned("ArialNarrow and ABook", "Arial"));
        assert!(!family_mentioned("ABook", "A"));
        assert!(family_mentioned("The A-Book family", "A-Book"));
    }

    #[test]
    fn corrupt_cache_is_reported_without_overwriting_prior_contents() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("queue.json");
        fs::write(&path, "{broken checkpoint").unwrap();
        assert!(SourceResearchQueue::open(&path).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "{broken checkpoint");
    }
}
