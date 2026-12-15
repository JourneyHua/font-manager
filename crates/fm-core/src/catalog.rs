//! Only the embedded manifest and checked project releases identify files. Imported
//! snapshots are reference material and have no path to the download worker.
use crate::{
    AppPaths, CatalogFamily, CatalogSnapshot, FontFace, LicenseKind, project::write_new, scan,
};
use anyhow::{Context, Result, ensure};
use flate2::read::GzDecoder;
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashMap},
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};
use uuid::Uuid;

const BUILTIN: &[u8] = include_bytes!("../../../assets/catalog-v3.json.gz");
const MAX: usize = 32 * 1024 * 1024;
fn bounded(r: impl Read, n: usize) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    r.take(n as u64 + 1).read_to_end(&mut buf)?;
    ensure!(!buf.is_empty() && buf.len() <= n, "内容为空或超出限制");
    Ok(buf)
}
fn decode(bytes: &[u8]) -> Result<CatalogSnapshot> {
    let data = if bytes.starts_with(&[0x1f, 0x8b]) {
        bounded(GzDecoder::new(bytes), MAX)?
    } else {
        bounded(bytes, MAX)?
    };
    let s: CatalogSnapshot = serde_json::from_slice(&data)?;
    ensure!(matches!(s.schema_version, 2 | 3), "目录格式不支持");
    Ok(s)
}
pub(crate) fn normalize(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '-' | '_'))
        .flat_map(char::to_lowercase)
        .collect()
}
fn client() -> Result<Client> {
    Ok(Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(90))
        .connect_timeout(Duration::from_secs(12))
        .user_agent("FontManager/3.0")
        .build()?)
}
fn get(c: &Client, url: &str, n: usize) -> Result<Vec<u8>> {
    let resp = c.get(url).send()?;
    ensure!(resp.status().is_success(), "HTTP {}", resp.status());
    bounded(resp, n)
}
const RELEASES: &str = "https://api.github.com/repos/JourneyHua/font-manager/releases?per_page=30";
const ASSET: &str = "FontManager-sources-v3.json.gz";
fn verified_update(data: &[u8], expected: &str) -> Result<CatalogSnapshot> {
    ensure!(
        scan::digest(data) == expected,
        "来源包摘要与 GitHub 发行记录不一致"
    );
    let snapshot = decode(data)?;
    ensure!(
        snapshot.schema_version == 3
            && snapshot.provenance.revision > 0
            && !snapshot.families.is_empty(),
        "来源包版本不支持"
    );
    for family in &snapshot.families {
        ensure!(
            family.documents.len() == family.document_hashes.len()
                && family.document_hashes.iter().all(|h| scan::valid_hash(h)),
            "许可摘要缺失"
        );
        for url in family
            .documents
            .iter()
            .chain(family.files.iter().map(|f| &f.download_url))
        {
            let u = url::Url::parse(url)?;
            ensure!(
                https(url)
                    && u.host_str() == Some("raw.githubusercontent.com")
                    && u.path()
                        .split('/')
                        .nth(3)
                        .is_some_and(|v| v.len() == 40 && v.bytes().all(|c| c.is_ascii_hexdigit())),
                "下载地址没有固定提交"
            );
        }
        for file in &family.files {
            ensure!(
                scan::font_extension(Path::new(&file.path)).is_some()
                    && !file.path.contains([':', '\\', '\0'])
                    && file.path.split('/').all(|p| !matches!(p, "" | "." | ".."))
                    && (file.sha256.is_empty() || scan::valid_hash(&file.sha256)),
                "无效的发行文件"
            );
        }
    }
    Ok(snapshot)
}
fn local_update(p: &AppPaths) -> Result<CatalogSnapshot> {
    let db = rusqlite::Connection::open_with_flags(
        &p.database,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let (data, sha): (Vec<u8>, String) = db.query_row(
        "SELECT body,digest FROM source_pack WHERE id=1 AND length(body)<=33554432",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    verified_update(&data, &sha)
}
#[test]
fn offline_pack_refresh_checks_digest_and_falls_back_on_corruption() {
    let temp = tempfile::tempdir().unwrap();
    let p = AppPaths::new(temp.path().into());
    let store = crate::Store::open(&p).unwrap();
    let mut pack = verified_update(BUILTIN, &scan::digest(BUILTIN)).unwrap();
    let original = pack.snapshot_id.clone();
    pack.provenance.revision += 1;
    pack.snapshot_id = "test-update".into();
    let bytes = serde_json::to_vec(&pack).unwrap();
    let sha = scan::digest(&bytes);
    store
        .db
        .execute(
            "INSERT INTO source_pack VALUES(1,?1,?2,?3)",
            rusqlite::params![bytes, sha, pack.provenance.revision],
        )
        .unwrap();
    assert_eq!(
        CatalogIndex::load(&p).unwrap().snapshot.snapshot_id,
        "test-update"
    );
    store
        .db
        .execute("UPDATE source_pack SET digest='changed'", [])
        .unwrap();
    assert_eq!(
        CatalogIndex::load(&p).unwrap().snapshot.snapshot_id,
        original
    );
}
pub fn update(p: &AppPaths) -> Result<String> {
    let api: Vec<serde_json::Value> =
        serde_json::from_slice(&get(&client()?, RELEASES, 4 * 1024 * 1024)?)?;
    let asset = api
        .iter()
        .filter(|r| r["draft"] == false && r["prerelease"] == false)
        .filter_map(|r| r["assets"].as_array())
        .flatten()
        .find(|a| a["name"] == ASSET)
        .context("尚无兼容的正式来源包")?;
    let sha = asset["digest"]
        .as_str()
        .and_then(|v| v.strip_prefix("sha256:"))
        .context("缺少 GitHub 文件摘要")?;
    let url = asset["browser_download_url"]
        .as_str()
        .context("没有下载地址")?;
    ensure!(
        url.starts_with("https://github.com/JourneyHua/font-manager/releases/download/")
            && scan::valid_hash(sha),
        "发行地址或摘要不符"
    );
    let download = Client::builder()
        .https_only(true)
        .timeout(Duration::from_secs(60))
        .user_agent("FontManager/3.0")
        .redirect(reqwest::redirect::Policy::custom(|a| {
            if a.previous().len() < 4
                && matches!(
                    a.url().host_str(),
                    Some(
                        "release-assets.githubusercontent.com"
                            | "objects.githubusercontent.com"
                            | "github.com"
                    )
                )
            {
                a.follow()
            } else {
                a.stop()
            }
        }))
        .build()?;
    let bytes = get(&download, url, MAX)?;
    let pack = verified_update(&bytes, sha)?;
    let current = CatalogIndex::load(p)?.snapshot;
    if pack.provenance.revision <= current.provenance.revision {
        return Ok(format!("已是最新来源包 · {}", current.snapshot_id));
    }
    let db = crate::Store::open(p)?.db;
    db.execute("INSERT INTO source_pack VALUES(1,?1,?2,?3) ON CONFLICT(id) DO UPDATE SET body=excluded.body,digest=excluded.digest,revision=excluded.revision WHERE excluded.revision>source_pack.revision",rusqlite::params![bytes,sha,pack.provenance.revision])?;
    Ok(format!("已更新来源包 · {}", pack.snapshot_id))
}
fn check_document(family: &CatalogFamily, index: usize, bytes: &[u8]) -> Result<()> {
    let expected = family
        .document_hashes
        .get(index)
        .context("目录缺少许可摘要")?;
    let text = std::str::from_utf8(bytes)?.trim();
    ensure!(
        !text.is_empty() && scan::digest(text.as_bytes()) == *expected,
        "许可与所选修订不一致"
    );
    Ok(())
}
pub fn https(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| {
        u.scheme() == "https"
            && u.host_str().is_some()
            && u.username().is_empty()
            && u.password().is_none()
    })
}
pub fn sync_references(p: &AppPaths, url: &str) -> Result<usize> {
    ensure!(https(url), "请提供 HTTPS 地址");
    let data = get(&client()?, url, MAX)?;
    let n = decode(&data)?.families.len();
    let tmp = p.root.join(format!("{}.tmp", Uuid::new_v4()));
    write_new(&tmp, &data)?;
    fs::rename(tmp, &p.catalog_cache)?;
    Ok(n)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Receipt {
    pub url: String,
    pub sha256: String,
    pub documents: Vec<(String, String)>,
    pub when: String,
}
#[derive(Debug, Clone)]
pub struct Download {
    pub path: PathBuf,
    pub receipt: Receipt,
    pub reused: bool,
}
pub struct CatalogIndex {
    pub(crate) lookup: crate::provenance::Lookup,
    pub snapshot: CatalogSnapshot,
    official: usize,
    hashes: HashMap<String, Vec<(usize, usize)>>,
    names: HashMap<String, Vec<usize>>,
    pub cached: HashMap<(usize, usize), Download>,
}
impl CatalogIndex {
    pub fn bundled() -> Result<Self> {
        Self::from_snapshot(decode(BUILTIN)?)
    }
    fn from_snapshot(snapshot: CatalogSnapshot) -> Result<Self> {
        let official = snapshot.families.len();
        let mut index = Self {
            lookup: crate::provenance::Lookup::build(&snapshot.provenance),
            snapshot,
            official,
            hashes: HashMap::new(),
            names: HashMap::new(),
            cached: HashMap::new(),
        };
        for (i, family) in index.snapshot.families.iter().enumerate() {
            for name in std::iter::once(&family.name).chain(&family.aliases) {
                index.names.entry(normalize(name)).or_default().push(i);
            }
            for (j, file) in family.files.iter().enumerate() {
                if scan::valid_hash(&file.sha256) {
                    index
                        .hashes
                        .entry(file.sha256.clone())
                        .or_default()
                        .push((i, j));
                }
            }
        }
        Ok(index)
    }
    pub fn load(paths: &AppPaths) -> Result<Self> {
        let mut snapshot = decode(BUILTIN)?;
        if paths.database.is_file()
            && let Ok(newer) = local_update(paths)
            && newer.provenance.revision > snapshot.provenance.revision
        {
            snapshot = newer;
        }
        let mut idx = Self::from_snapshot(snapshot)?;
        if let Ok(f) = fs::File::open(&paths.catalog_cache)
            && let Ok(data) = bounded(f, MAX)
            && let Ok(snapshot) = decode(&data)
        {
            for mut fam in snapshot.families {
                fam.files.clear();
                fam.documents.clear();
                fam.license_kind = LicenseKind::Unknown;
                fam.license_summary = "自定义来源 · 仅供参考".into();
                idx.snapshot.families.push(fam);
            }
        }
        Ok(idx)
    }
    pub fn family(&self, i: usize) -> &CatalogFamily {
        &self.snapshot.families[i]
    }
    pub fn is_official(&self, i: usize) -> bool {
        i < self.official
    }
    pub fn references(&self, face: &FontFace) -> Vec<usize> {
        std::iter::once(&face.family)
            .chain(&face.aliases)
            .filter_map(|n| self.names.get(&normalize(n)))
            .flatten()
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }
    pub fn matches(&self, hash: &str) -> Vec<(usize, usize)> {
        self.hashes.get(hash).cloned().unwrap_or_default()
    }
    fn entry(&self, i: usize, j: usize) -> Result<(&CatalogFamily, &crate::CatalogFile)> {
        ensure!(i < self.official, "自定义来源只能参考");
        let fam = self.family(i);
        let file = fam.files.get(j).context("样式不存在")?;
        ensure!(
            fam.license_kind != LicenseKind::Unknown && !fam.documents.is_empty(),
            "未取得许可资料"
        );
        Ok((fam, file))
    }
    fn remember(&mut self, i: usize, j: usize, item: Download) -> Result<()> {
        let (_, f) = self.entry(i, j)?;
        ensure!(item.receipt.url == f.download_url, "来源记录不匹配");
        let set = self.hashes.entry(item.receipt.sha256.clone()).or_default();
        if !set.contains(&(i, j)) {
            set.push((i, j));
        }
        self.cached.insert((i, j), item);
        Ok(())
    }
    pub fn restore_downloads(&mut self, p: &AppPaths) -> Result<usize> {
        self.cached.clear();
        self.hashes.clear();
        let mut known = HashMap::new();
        for (i, fam) in self.snapshot.families[..self.official].iter().enumerate() {
            for (j, f) in fam.files.iter().enumerate() {
                if scan::valid_hash(&f.sha256) {
                    self.hashes
                        .entry(f.sha256.clone())
                        .or_default()
                        .push((i, j));
                }
                known.insert(scan::digest(f.download_url.as_bytes()), (i, j));
            }
        }
        let mut invalid = 0;
        for dir in fs::read_dir(&p.downloads)? {
            let dir = dir?;
            let name = dir.file_name().to_string_lossy().into_owned();
            if let Some(&(i, j)) = known.get(&name) {
                match self.validate(p, &dir.path(), i, j) {
                    Ok(item) => self.remember(i, j, item)?,
                    Err(_) => invalid += 1,
                }
            }
        }
        Ok(invalid)
    }
    fn validate(&self, paths: &AppPaths, dir: &Path, i: usize, j: usize) -> Result<Download> {
        let (fam, file) = self.entry(i, j)?;
        let meta = fs::symlink_metadata(dir)?;
        ensure!(
            meta.is_dir() && !scan::is_reparse_or_symlink(&meta),
            "下载位置已改变"
        );
        let raw = bounded(fs::File::open(dir.join("receipt.json"))?, 1024 * 1024)?;
        let receipt: Receipt = serde_json::from_slice(&raw)?;
        ensure!(
            receipt.url == file.download_url
                && (file.sha256.is_empty() || file.sha256 == receipt.sha256)
                && receipt.documents.len() == fam.documents.len(),
            "来源或修订已变化"
        );
        if file.sha256.is_empty() {
            ensure!(
                crate::Store::has_receipt(paths, &file.download_url, &scan::digest(&raw))?,
                "未找到对应的固定来源下载记录"
            );
        }
        for (n, (url, hash)) in receipt.documents.iter().enumerate() {
            let bytes = bounded(
                fs::File::open(dir.join(format!("license-{n}.txt")))?,
                2 * 1024 * 1024,
            )?;
            ensure!(
                *url == fam.documents[n] && scan::digest(&bytes) == *hash,
                "许可文件改变"
            );
            check_document(fam, n, &bytes)?;
        }
        let path = dir.join(
            Path::new(&file.path)
                .file_name()
                .context("字体文件名缺失")?,
        );
        scan::mapped(&path, |b| {
            ensure!(
                scan::digest(b) == receipt.sha256 && ttf_parser::Face::parse(b, 0).is_ok(),
                "字体缓存已改变"
            );
            Ok(())
        })?;
        Ok(Download {
            path,
            receipt,
            reused: true,
        })
    }
    pub fn download(&self, p: &AppPaths, i: usize, j: usize) -> Result<Download> {
        let (fam, file) = self.entry(i, j)?;
        let dir = p.downloads.join(scan::digest(file.download_url.as_bytes()));
        if dir.exists() {
            return self.validate(p, &dir, i, j);
        }
        let client = client()?;
        let tmp = p.root.join("v3").join(format!("{}.part", Uuid::new_v4()));
        fs::create_dir(&tmp)?;
        let result = (|| {
            let mut docs = vec![];
            for (n, url) in fam.documents.iter().enumerate() {
                let bytes = get(&client, url, 2 * 1024 * 1024)?;
                check_document(fam, n, &bytes)?;
                write_new(&tmp.join(format!("license-{n}.txt")), &bytes)?;
                docs.push((url.clone(), scan::digest(&bytes)));
            }
            let bytes = get(&client, &file.download_url, 128 * 1024 * 1024)?;
            let sha256 = scan::digest(&bytes);
            ensure!(
                file.sha256.is_empty() || sha256 == file.sha256,
                "官方文件摘要不匹配"
            );
            let name = Path::new(&file.path).file_name().context("无效文件名")?;
            let font = tmp.join(name);
            let ext = scan::font_extension(&font).context("格式不支持")?;
            scan::parse_bytes(&font, &ext, crate::FontOrigin::Downloaded, &bytes)?;
            write_new(&font, &bytes)?;
            let receipt = Receipt {
                url: file.download_url.clone(),
                sha256,
                documents: docs,
                when: crate::project::now(),
            };
            let raw = serde_json::to_vec_pretty(&receipt)?;
            write_new(&tmp.join("receipt.json"), &raw)?;
            if file.sha256.is_empty() {
                crate::Store::open(p)?.record_receipt(&receipt.url, &scan::digest(&raw))?;
            }
            fs::rename(&tmp, &dir)?;
            Ok(Download {
                path: dir.join(name),
                receipt,
                reused: false,
            })
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(tmp);
        }
        result
    }
}
