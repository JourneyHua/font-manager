//! Console commands and window measurements. No command installs a font.
use crate::{App, preview, workspace};
use anyhow::{Result, ensure};
use fm_core::{AppPaths, CatalogIndex, FontOrigin, Library, Store, library, scan};
use serde_json::json;
use std::{path::PathBuf, sync::atomic::AtomicBool, time::Instant};
pub static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
#[derive(Default)]
pub struct UiBench {
    first: Option<u128>,
    begin: Option<Instant>,
    frames: u32,
}
impl App {
    pub fn bench_frame(&mut self, at: Instant) -> Result<iced::Task<crate::Msg>> {
        let Some(state) = &mut self.bench else {
            return Ok(iced::Task::none());
        };
        let elapsed = START.get().unwrap().elapsed().as_millis();
        state.first.get_or_insert(elapsed);
        if (self.coverage.len() == self.lib.faces.len() && self.workers == 0 && elapsed >= 2000)
            || state.begin.is_some()
            || elapsed > 9000
        {
            let begin = *state.begin.get_or_insert(at);
            state.frames += 1;
            if state.frames > 120 {
                println!(
                    "{}",
                    json!({"first_frame_ms":state.first,"scroll_fps":120./at.duration_since(begin).as_secs_f32(),"image_bytes":self.cache_bytes,"faces":self.lib.faces.len()})
                );
                return Ok(iced::exit());
            }
            let y = state.frames as f32 * 18.;
            return Ok(self.scroll(y));
        }
        Ok(iced::Task::none())
    }
}

pub fn cli(cmd: &str) -> Result<()> {
    let paths = AppPaths::discover();
    let mut store = Store::open(&paths)?;
    let args: Vec<String> = std::env::args().skip(2).collect();
    match cmd {
        "sources" => {
            let roots = Library::roots(
                &paths,
                &store.workspace()?,
                fm_platform::standard_scan_roots(),
            );
            let report = fm_core::provenance::audit(&paths, roots)?;
            if let Some(dest) = args.first() {
                fm_core::project::write_new(
                    std::path::Path::new(dest),
                    &serde_json::to_vec_pretty(&report)?,
                )?;
                println!(
                    "{}",
                    json!({"families":report["family_counts"],"faces":report["faces"],"files":report["files"],"issues":report["issues"]})
                );
            } else {
                println!("{report}");
            }
        }
        "sources-update" => println!("{}", fm_core::catalog::update(&paths)?),
        "scan" => {
            let roots = Library::roots(
                &paths,
                &store.workspace()?,
                fm_platform::standard_scan_roots(),
            );
            let t = Instant::now();
            let r = library::refresh(
                &roots,
                store.records()?,
                args.iter().any(|v| v == "--force"),
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap();
            if r.changed {
                store.save_records(&r.records)?;
            }
            println!(
                "{}",
                json!({"indexed":r.library.faces.len(),"files":r.records.len(),"families":r.library.groups.len(),"rehashed":r.hashed.len(),"offline":r.library.offline.len(),"issues":r.library.issues.len(),"ms":t.elapsed().as_millis()})
            );
        }
        "verify" => {
            let mut catalog = CatalogIndex::load(&paths)?;
            catalog.restore_downloads(&paths)?;
            let w = store.workspace()?;
            let roots = if args.is_empty() {
                Library::roots(&paths, &w, fm_platform::standard_scan_roots())
            } else {
                args.into_iter()
                    .map(|s| (PathBuf::from(s), FontOrigin::Folder))
                    .collect()
            };
            let r = scan::scan_paths(&roots, &AtomicBool::new(false));
            let facts: Vec<_> = r.faces.iter().map(|f| {
                let e = fm_core::evidence::explain(&catalog, f, true, &w.grants, w.project());
                json!({"id":f.id,"name":f.full_name,"source":e.source,
                    "references":e.references.len(),"records":e.applicable.len(),"conflict":e.conflict})
            }).collect();
            println!("{}", json!({"faces":facts,"issues":r.issues}));
        }
        "catalog-sync" => {
            ensure!(args.len() == 1, "请提供一个 HTTPS 地址");
            println!("{}", fm_core::catalog::sync_references(&paths, &args[0])?);
        }
        "benchmark" => {
            let start = Instant::now();
            let app = App::new(paths)?;
            let init = start.elapsed();
            let mut lib = (*app.lib).clone();
            ensure!(!lib.faces.is_empty(), "请先 scan");
            let n = args
                .first()
                .map(|s| s.parse::<usize>())
                .transpose()?
                .unwrap_or(lib.faces.len());
            ensure!(n <= 100_000, "最多模拟十万字面");
            let original = lib.faces.len();
            if n > original {
                let seeds = lib.faces.values().cloned().collect::<Vec<_>>();
                lib.extend((original..n).map(|i| {
                    let mut f = seeds[i % original].clone();
                    f.id = format!("bench-{i}");
                    f.family = format!("{} {i}", f.family);
                    f
                }));
            }
            let mut ui = workspace::Ui::default();
            let mut coverage = std::collections::HashMap::new();
            let mut hits = 0;
            let mut third = None;
            let t = Instant::now();
            for id in lib.groups.values().flatten() {
                let f = &lib.faces[id];
                let result =
                    preview::check(f, "春季新品上市 Studio 2026", &[]).map_err(|e| e.to_string());
                if result.as_ref().is_ok_and(|c| c.is_complete()) {
                    hits += 1;
                    if hits == 3 {
                        third = Some(t.elapsed().as_millis());
                    }
                }
                coverage.insert(id.clone(), result);
            }
            let elapsed = t.elapsed();
            let search = Instant::now();
            let mut count = 0;
            for term in ["", "思源", "a", "regular", "mono"] {
                ui.filters.query = term.into();
                count += workspace::rows(&lib, &app.w, &ui, &coverage, &app.evidence, true).len();
            }
            println!(
                "{}",
                json!({"faces":lib.faces.len(),"real":original,"load_ms":init.as_millis(),"coverage_ms":elapsed.as_millis(),"third_ms":third,"complete":hits,"failures":coverage.values().filter(|c|c.is_err()).count(),"mean_search_us":search.elapsed().as_micros()/5,"rows":count})
            );
        }
        _ => anyhow::bail!(
            "支持 scan [--force]、verify [路径]、sources [文件]、sources-update、benchmark [字面数]、catalog-sync <HTTPS>"
        ),
    }
    Ok(())
}
