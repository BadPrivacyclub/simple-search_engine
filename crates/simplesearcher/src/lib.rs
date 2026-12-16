//! Движок поиска файлов для Windows.
//!
//! Ядро (всегда): индекс имен в памяти, построение по NTFS MFT или обходом каталогов,
//! обновление по журналу USN и уведомлениям файловой системы, сохранение на диск,
//! запросы к установленному Everything.
//!
//! Since 0.2: relevance ranking with open history, installed apps, recently opened
//! files and per-user visibility checks.
//!
//! Функции:
//! - `content` (по умолчанию): полнотекстовый индекс (tantivy), текст из PDF и Office,
//!   OCR изображений через Snipping Tool, поиск по содержимому без индекса (`grep`);
//! - `semantic`: поиск по смыслу (fastembed) и гибридный поиск;
//! - `qdrant`: хранилище векторов на сервере Qdrant;
//! - `seekstorm`: хранилище векторов на движке SeekStorm;
//! - `directml`: эмбеддинги на видеокарте через DirectML.

#[cfg(not(windows))]
compile_error!("simplesearcher работает только под Windows");

mod access;
mod apps;
mod com;
#[cfg(feature = "content")]
mod content;
mod everything;
#[cfg(feature = "content")]
mod extract;
mod fswatch;
#[cfg(feature = "content")]
mod grep;
mod history;
mod index;
mod mft;
mod ntwalk;
#[cfg(feature = "content")]
pub mod ocr;
#[cfg(feature = "qdrant")]
mod qdrant;
mod query;
mod recent;
#[cfg(feature = "seekstorm")]
mod seekstorm_backend;
#[cfg(feature = "semantic")]
mod semantic;
mod store;
mod sys;
mod update;
mod usn;
#[cfg(feature = "semantic")]
mod vectors;
mod walk;

pub use access::AccessChecker;
pub use apps::{
    installed_apps, packaged_apps, scan_shortcuts, search_apps, start_menu_roots, App, AppKind,
};
#[cfg(feature = "content")]
pub use content::{
    ContentError, ContentFilter, ContentHit, ContentIndex, ContentOptions, ContentStats,
};
pub use everything::Everything;
pub use fswatch::FsWatcher;
#[cfg(feature = "content")]
pub use grep::{grep, GrepHit, GrepOptions};
pub use history::History;
pub use index::{Index, IndexBuilder, JournalState};
pub use mft::scan_volume;
#[cfg(feature = "qdrant")]
pub use qdrant::QdrantBackend;
pub use query::{Hit, Kind, Order, Query, Scope};
pub use recent::{recent_files, recent_folder, recent_in, RecentItem};
#[cfg(feature = "seekstorm")]
pub use seekstorm_backend::SeekStormBackend;
#[cfg(feature = "semantic")]
pub use semantic::{
    hybrid_search, Embedder, FastEmbedder, HybridHit, SemanticHit, SemanticIndex, SemanticStats,
};
pub use store::StoreError;
pub use sys::background;
pub use update::{reconcile, Dirty};
pub use usn::{journal_state, PollStats, WatchError, Watcher};
#[cfg(feature = "semantic")]
pub use vectors::{FileMeta, LocalBackend, Ranked, Span, VectorBackend};
pub use walk::{scan_dir, set_native_walk};

use std::path::Path;

/// Источник данных для корня индексации.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// MFT для корня тома при наличии прав, иначе обычный обход.
    Auto,
    /// Только обычный обход каталогов.
    Walk,
    /// Только чтение MFT, без отката на обход.
    Mft,
}

/// Результат индексации одного корня.
#[derive(Debug)]
pub struct ScanReport {
    pub root: String,
    pub used_mft: bool,
    pub entries: usize,
    pub note: Option<String>,
}

/// Строит индекс по списку корней.
pub fn build_index(roots: &[impl AsRef<Path>], source: Source) -> (Index, Vec<ScanReport>) {
    let mut builder = IndexBuilder::default();
    let mut reports = Vec::new();
    for root in roots {
        let root = root.as_ref();
        let before = builder.len();
        let mut note = None;
        let mut used_mft = false;
        if source != Source::Walk {
            match mft::drive_letter(root) {
                Some(letter) => match scan_volume(letter, &mut builder) {
                    Ok(()) => used_mft = true,
                    Err(e) if source == Source::Mft => note = Some(e),
                    Err(e) => note = Some(format!("MFT недоступен ({e}), обычный обход")),
                },
                None if source == Source::Mft => {
                    note = Some("MFT читается только для корня тома".into())
                }
                None => {}
            }
        }
        if !used_mft && source != Source::Mft {
            scan_dir(root, &mut builder);
        }
        reports.push(ScanReport {
            root: root.display().to_string(),
            used_mft,
            entries: builder.len() - before,
            note,
        });
    }
    (builder.finish(), reports)
}
