use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};

use notify::event::{CreateKind, ModifyKind, RemoveKind, RenameMode};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::update::{normalize, reconcile, Dirty};
use crate::{Index, PollStats};

/// Наблюдатель за каталогами через уведомления файловой системы
/// (`ReadDirectoryChangesW`). Нужен для томов без журнала USN и сетевых путей.
/// Результат применяется к индексу той же сверкой с диском, что и для журнала.
pub struct FsWatcher {
    roots: Vec<PathBuf>,
    rx: Receiver<notify::Result<Event>>,
    _watcher: RecommendedWatcher,
}

impl FsWatcher {
    pub fn new(roots: &[PathBuf]) -> Result<Self, String> {
        let (tx, rx) = channel();
        let mut watcher = notify::recommended_watcher(move |event| {
            let _ = tx.send(event);
        })
        .map_err(|e| e.to_string())?;
        for root in roots {
            watcher
                .watch(root, RecursiveMode::Recursive)
                .map_err(|e| format!("{}: {e}", root.display()))?;
        }
        Ok(Self {
            roots: roots.to_vec(),
            rx,
            _watcher: watcher,
        })
    }

    fn rescan_roots(&self, dirty: &mut HashMap<String, Dirty>) {
        for root in &self.roots {
            merge(dirty, root.to_string_lossy().as_ref(), true, true);
        }
    }

    /// Разбирает накопленные события и сверяет затронутые пути с диском.
    pub fn poll(&mut self, index: &mut Index) -> PollStats {
        let mut stats = PollStats::default();
        let mut dirty: HashMap<String, Dirty> = HashMap::new();
        while let Ok(event) = self.rx.try_recv() {
            stats.records += 1;
            let Ok(event) = event else {
                // Ошибка наблюдателя (например, переполнение буфера): события могли потеряться.
                self.rescan_roots(&mut dirty);
                continue;
            };
            if event.need_rescan() {
                self.rescan_roots(&mut dirty);
                continue;
            }
            let (is_dir, rescan) = match event.kind {
                EventKind::Access(_) => continue,
                EventKind::Create(kind) => (kind == CreateKind::Folder, true),
                EventKind::Remove(kind) => (kind == RemoveKind::Folder, false),
                EventKind::Modify(ModifyKind::Name(mode)) => (
                    false,
                    matches!(mode, RenameMode::To | RenameMode::Both | RenameMode::Any),
                ),
                EventKind::Modify(_) | EventKind::Any | EventKind::Other => (false, false),
            };
            for path in &event.paths {
                merge(&mut dirty, path.to_string_lossy().as_ref(), is_dir, rescan);
            }
        }
        let items: Vec<Dirty> = dirty.into_values().collect();
        stats.paths = reconcile(index, &items);
        stats.changed = items.into_iter().map(|d| d.path).collect();
        stats
    }
}

fn merge(dirty: &mut HashMap<String, Dirty>, path: &str, dir_hint: bool, rescan: bool) {
    let path = normalize(path);
    let slot = dirty.entry(path.clone()).or_insert(Dirty {
        path,
        dir_hint: false,
        rescan: false,
    });
    slot.dir_hint |= dir_hint;
    slot.rescan |= rescan;
}
