//! Per-session GDI resources. A single owner accounts for manual and project use.
use anyhow::{Result, ensure};
use fm_core::{FontFace, FontOrigin, Library, Workspace, scan};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};
pub mod install;
mod permanent;
mod windows;
pub use windows::{Windows, registered_paths, standard_scan_roots};

pub trait Resources: Send {
    fn load(&mut self, path: &Path) -> Result<()>;
    fn release(&mut self, path: &Path) -> Result<()>;
    fn notify(&self);
}
#[derive(Debug, Clone, Default)]
pub struct Status {
    pub loaded: BTreeSet<String>,
    pub errors: Vec<String>,
}
pub struct Session<R: Resources> {
    backend: R,
    held: BTreeMap<String, PathBuf>,
}
impl<R: Resources> Session<R> {
    pub fn new(backend: R) -> Self {
        Self {
            backend,
            held: BTreeMap::new(),
        }
    }
    pub fn reconcile(&mut self, lib: &Library, workspace: &Workspace) -> Status {
        let mut wanted = BTreeMap::new();
        let mut errors = vec![];
        for id in workspace.manual.iter().chain(
            workspace
                .projects
                .iter()
                .filter(|p| workspace.active.contains(&p.id))
                .flat_map(|p| p.draft.instances().map(|s| &s.id)),
        ) {
            match lib.faces.get(id) {
                Some(f) => {
                    if !lib.installed(&f.sha256) {
                        wanted.insert(f.sha256.clone(), f);
                    }
                }
                None => errors.push(format!("原件缺失 · {id}")),
            }
        }
        let mut changed = false;
        self.held.retain(|hash, path| {
            if wanted.get(hash).is_some_and(|f| f.path == *path) {
                return true;
            }
            match self.backend.release(path) {
                Ok(()) => {
                    changed = true;
                    false
                }
                Err(e) => {
                    errors.push(format!("停用 {} · {e}", path.display()));
                    true
                }
            }
        });
        for (hash, f) in wanted {
            if self.held.contains_key(&hash) {
                continue;
            }
            let result = scan::mapped(&f.path, |bytes| {
                ensure!(scan::digest(bytes) == hash, "原文件已变动");
                self.backend.load(&f.path)
            });
            match result {
                Ok(()) => {
                    self.held.insert(hash, f.path.clone());
                    changed = true;
                }
                Err(e) => errors.push(format!("{} · {e}", f.full_name)),
            }
        }
        if changed {
            self.backend.notify();
        }
        Status {
            loaded: self.held.keys().cloned().collect(),
            errors,
        }
    }
}
impl<R: Resources> Drop for Session<R> {
    fn drop(&mut self) {
        if !self.held.is_empty() {
            for path in self.held.values() {
                let _ = self.backend.release(path);
            }
            self.backend.notify();
        }
    }
}
pub fn conflict(lib: &Library, face: &FontFace) -> bool {
    lib.groups
        .get(&face.family.to_lowercase())
        .into_iter()
        .flatten()
        .any(|id| {
            let other = &lib.faces[id];
            other.sha256 != face.sha256
                && other.subfamily.eq_ignore_ascii_case(&face.subfamily)
                && lib.installed(&other.sha256)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use fm_core::{Instance, Project};
    use std::sync::{Arc, Mutex};
    #[derive(Default)]
    struct Fake {
        calls: Arc<Mutex<Vec<bool>>>,
        fail: bool,
    }
    impl Resources for Fake {
        fn load(&mut self, _: &Path) -> Result<()> {
            ensure!(!self.fail, "fixture failed");
            self.calls.lock().unwrap().push(true);
            Ok(())
        }
        fn release(&mut self, _: &Path) -> Result<()> {
            ensure!(!self.fail, "fixture failed");
            self.calls.lock().unwrap().push(false);
            Ok(())
        }
        fn notify(&self) {}
    }
    fn fixture(dir: &Path) -> (Library, Workspace) {
        let p = dir.join("external.ttf");
        std::fs::copy(r"C:\Windows\Fonts\segoeui.ttf", &p).unwrap();
        let f = scan::scan_single_file(&p, "ttf", FontOrigin::Folder)
            .unwrap()
            .remove(0);
        let mut lib = Library::default();
        let mut w = Workspace::default();
        for name in ["a", "b"] {
            let mut project = Project::new(name.into());
            project.draft.toggle(Instance::of(&f));
            w.active.insert(project.id.clone());
            w.projects.push(project);
        }
        lib.extend([f]);
        (lib, w)
    }
    #[test]
    fn last_owner_releases_exactly_once_even_after_retries() {
        let dir = tempfile::tempdir().unwrap();
        let (lib, mut w) = fixture(dir.path());
        let backend = Fake::default();
        let calls = backend.calls.clone();
        let mut session = Session::new(backend);
        assert_eq!(session.reconcile(&lib, &w).loaded.len(), 1);
        w.active.remove(&w.projects[0].id);
        assert_eq!(session.reconcile(&lib, &w).loaded.len(), 1);
        w.manual.insert(lib.faces.keys().next().unwrap().clone());
        w.active.clear();
        session.reconcile(&lib, &w);
        assert_eq!(*calls.lock().unwrap(), [true]);
        w.manual.clear();
        session.backend.fail = true;
        assert_eq!(session.reconcile(&lib, &w).errors.len(), 1);
        session.backend.fail = false;
        assert!(session.reconcile(&lib, &w).loaded.is_empty());
        drop(session);
        assert_eq!(*calls.lock().unwrap(), [true, false]);
    }
    #[test]
    fn missing_or_changed_font_is_not_loaded_and_exit_releases_owned_reference() {
        let dir = tempfile::tempdir().unwrap();
        let (lib, mut w) = fixture(dir.path());
        let backend = Fake::default();
        let calls = backend.calls.clone();
        let mut session = Session::new(backend);
        w.manual.insert("lost".into());
        let s = session.reconcile(&lib, &w);
        assert_eq!(s.errors.len(), 1);
        assert_eq!(s.loaded.len(), 1);
        drop(session);
        assert_eq!(*calls.lock().unwrap(), [true, false]);
        std::fs::write(dir.path().join("external.ttf"), b"changed").unwrap();
        let mut session = Session::new(Fake::default());
        assert!(session.reconcile(&lib, &w).loaded.is_empty());
        assert!(session.backend.calls.lock().unwrap().is_empty());
    }
}
