use crate::verification::{AuditOptions, run_audit};
use anyhow::{Context, Result};
use font_core::{AppPaths, FontOrigin, store::Store};
use font_sources::Sources;
use std::{path::PathBuf, sync::atomic::AtomicBool};

pub fn run() -> Result<bool> {
    let args: Vec<String> = std::env::args().collect();
    let Some(command) = args.get(1).map(String::as_str) else {
        return Ok(false);
    };
    if command == "--smoke" {
        return Ok(false);
    }
    let paths = AppPaths::discover();
    paths.ensure()?;
    match command {
        "scan" => {
            let roots = if args.len() > 2 {
                args[2..]
                    .iter()
                    .map(|p| (PathBuf::from(p), FontOrigin::Folder))
                    .collect()
            } else {
                font_platform::installed_roots()
            };
            let result = font_core::scan::scan_paths(&roots, &AtomicBool::new(false));
            let store = Store::open(&paths)?;
            let catalog = Sources::new(paths.clone())?.load_catalog()?;
            let evidence = store.load_evidence()?;
            let faces: Vec<_> = result.faces.iter().map(|face| serde_json::json!({"family":face.family,"style":face.subfamily,"index":face.face_index,"sha256":face.sha256,"assessment":font_core::license::assess(face,&evidence,&catalog)})).collect();
            println!(
                "{}",
                serde_json::to_string_pretty(
                    &serde_json::json!({"fonts":faces,"issues":result.issues})
                )?
            );
        }
        "verify" => {
            let mut options = AuditOptions::default();
            let mut requested_roots = Vec::new();
            let mut update_library = false;
            let mut literal_paths = false;
            for argument in &args[2..] {
                match argument.as_str() {
                    "--" if !literal_paths => literal_paths = true,
                    "--force" if !literal_paths => options.force = true,
                    "--offline" if !literal_paths => options.offline = true,
                    "--update-library" if !literal_paths => update_library = true,
                    value if !literal_paths && value.starts_with("--") => {
                        anyhow::bail!(
                            "未知 verify 参数 {value}；支持 --offline、--force、--update-library 和目录或文件"
                        )
                    }
                    _ => requested_roots.push((PathBuf::from(argument), FontOrigin::Folder)),
                }
            }
            if update_library && !requested_roots.is_empty() {
                anyhow::bail!("--update-library 仅支持默认本机扫描，不能与自定义目录或文件混用");
            }
            let roots = if requested_roots.is_empty() {
                font_platform::installed_roots()
            } else {
                requested_roots
            };
            let cancel = AtomicBool::new(false);
            let scanned = font_core::scan::scan_paths(&roots, &cancel);
            let store = Store::open(&paths)?;
            if update_library {
                let origins: Vec<_> = [FontOrigin::UserInstalled, FontOrigin::SystemInstalled]
                    .into_iter()
                    .filter(|origin| scanned.can_replace_origin(*origin))
                    .collect();
                let complete_faces: Vec<_> = scanned
                    .faces
                    .iter()
                    .filter(|face| origins.contains(&face.origin))
                    .cloned()
                    .collect();
                store.replace_scan_origins(&origins, &complete_faces)?;
                store.save_fonts(&scanned.faces)?;
            }
            let source = Sources::new(paths)?;
            let report = run_audit(
                &store,
                &source,
                &scanned.faces,
                options,
                &cancel,
                |update| eprintln!("[{}/{}] {}", update.completed, update.total, update.message),
            )?;
            let mut output = serde_json::to_value(&report)?;
            output["scan_issues"] = serde_json::to_value(scanned.issues)?;
            println!("{}", serde_json::to_string_pretty(&output)?);
        }
        "catalog" => {
            let source = Sources::new(paths)?;
            let catalog = if args.iter().any(|s| s == "--refresh") {
                source.refresh_catalog(&AtomicBool::new(false))?
            } else {
                source.load_catalog()?
            };
            println!("{}", serde_json::to_string_pretty(&catalog)?);
        }
        "download" => {
            let name = args
                .get(2)
                .context("用法: FontManager download <字体名或ID> [--refresh]")?;
            let source = Sources::new(paths.clone())?;
            let mut catalog = source.load_catalog()?;
            if args.iter().any(|s| s == "--refresh") {
                catalog = source.refresh_catalog(&AtomicBool::new(false))?;
            }
            let family = catalog
                .iter()
                .find(|f| f.name.eq_ignore_ascii_case(name) || f.id == *name)
                .context("目录中没有此字体，可先运行 catalog --refresh")?;
            let evidence = source.download(family, &AtomicBool::new(false), |p| {
                eprintln!("{}: {} bytes", p.message, p.received)
            })?;
            let store = Store::open(&paths)?;
            for e in &evidence {
                store.add_evidence(e)?;
            }
            println!("{}", serde_json::to_string_pretty(&evidence)?);
        }
        "doctor" => {
            let store = Store::open(&paths)?;
            let catalog = Sources::new(paths.clone())?.load_catalog()?;
            println!(
                "{}",
                serde_json::to_string_pretty(
                    &serde_json::json!({"app":"字集 FontManager","version":env!("CARGO_PKG_VERSION"),"platform":std::env::consts::OS,"data_directory":paths.root,"catalog_families":catalog.len(),"saved_faces":store.load_fonts()?.len(),"evidence":store.load_evidence()?.len(),"scan_roots":font_platform::installed_roots()})
                )?
            );
        }
        "--help" | "help" => println!(
            "字集 FontManager\n直接运行打开桌面应用。\nscan [目录或文件...]  只读扫描与授权评估(JSON)\nverify [目录或文件...] [--offline] [--force] [--update-library]  增量核查与持久缓存(JSON)，含具体文件候选和单列资料参考；参考不代表当前文件已核实；默认扫描本机；不安装\n  --update-library  将默认本机扫描结果更新到字体库，仅完整来源清除旧记录；不能与自定义路径混用\ncatalog [--refresh]   查看或更新官方目录\ndownload <名称或ID>   仅下载，不安装（命令行安全默认）\ndoctor               环境与数据状态\nFONTMANAGER_DATA_DIR 可指定隔离数据目录。"
        ),
        _ => anyhow::bail!("未知命令 {command}，运行 FontManager help 查看帮助"),
    }
    Ok(true)
}
