use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::UNIX_EPOCH;

use rayon::prelude::*;

use crate::IndexBuilder;

static NATIVE: AtomicBool = AtomicBool::new(false);

/// Выбор способа чтения каталогов: `true` для `NtQueryDirectoryFileEx`, `false` для
/// `std::fs::read_dir` (по умолчанию). Результат одинаков. На дереве в 442 тысячи записей
/// оба способа заняли около 64 секунд, выигрыша нет, поэтому по умолчанию выбран простой.
pub fn set_native_walk(enabled: bool) {
    NATIVE.store(enabled, Ordering::Relaxed);
}

pub(crate) struct Item {
    /// Имя лежит в `Batch::names` по смещению и длине.
    pub(crate) off: u32,
    pub(crate) len: u32,
    pub(crate) is_dir: bool,
    pub(crate) size: u64,
    pub(crate) mtime: i64,
}

/// Содержимое одного каталога. Все имена хранятся в одной строке, поэтому на запись
/// не выделяется отдельная память.
pub(crate) struct Batch {
    pub(crate) dir: String,
    pub(crate) names: String,
    pub(crate) items: Vec<Item>,
}

impl Batch {
    pub(crate) fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_string_lossy().into_owned(),
            names: String::new(),
            items: Vec::new(),
        }
    }

    pub(crate) fn push(&mut self, name: &str, is_dir: bool, size: u64, mtime: i64) {
        self.items.push(Item {
            off: self.names.len() as u32,
            len: name.len() as u32,
            is_dir,
            size,
            mtime,
        });
        self.names.push_str(name);
    }

    /// Добавляет запись, декодируя имя прямо в общий буфер. Записи `.` и `..` отбрасываются,
    /// в этом случае возвращается `None`, иначе имя добавленной записи.
    pub(crate) fn push_utf16(
        &mut self,
        units: impl Iterator<Item = u16>,
        is_dir: bool,
        size: u64,
        mtime: i64,
    ) -> Option<&str> {
        let off = self.names.len();
        self.names
            .extend(char::decode_utf16(units).map(|r| r.unwrap_or('\u{FFFD}')));
        let name = &self.names[off..];
        if name == "." || name == ".." {
            self.names.truncate(off);
            return None;
        }
        self.items.push(Item {
            off: off as u32,
            len: (self.names.len() - off) as u32,
            is_dir,
            size,
            mtime,
        });
        Some(&self.names[off..])
    }

    pub(crate) fn name(&self, item: &Item) -> &str {
        &self.names[item.off as usize..(item.off + item.len) as usize]
    }
}

fn read_level_std(path: &Path) -> (Batch, Vec<PathBuf>) {
    let mut batch = Batch::new(path);
    let mut subdirs = Vec::new();
    if let Ok(read) = fs::read_dir(path) {
        for entry in read.flatten() {
            let Ok(ft) = entry.file_type() else { continue };
            let is_dir = ft.is_dir();
            if is_dir && !ft.is_symlink() {
                subdirs.push(entry.path());
            }
            let (size, mtime) = entry.metadata().ok().map_or((0, 0), |m| {
                let (_, size, mtime) = meta_fields(&m);
                (size, mtime)
            });
            batch.push(&entry.file_name().to_string_lossy(), is_dir, size, mtime);
        }
    }
    (batch, subdirs)
}

fn read_level(path: &Path) -> (Batch, Vec<PathBuf>) {
    #[cfg(windows)]
    if NATIVE.load(Ordering::Relaxed) {
        if let Some(result) = crate::ntwalk::read_level(path) {
            return result;
        }
    }
    read_level_std(path)
}

/// Поля записи индекса по метаданным: признак каталога, размер, время изменения.
pub(crate) fn meta_fields(meta: &fs::Metadata) -> (bool, u64, i64) {
    let is_dir = meta.is_dir();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs() as i64);
    (is_dir, if is_dir { 0 } else { meta.len() }, mtime)
}

/// Параллельный обход каталога по уровням: рекурсия не используется, глубина дерева
/// не влияет на стек. Символические ссылки и junction не разворачиваются.
/// Приемник получает каталог, имя, признак каталога, размер и время изменения.
pub(crate) fn scan_with(root: &Path, mut sink: impl FnMut(&str, &str, bool, u64, i64)) {
    let mut level = vec![root.to_path_buf()];
    while !level.is_empty() {
        let read: Vec<(Batch, Vec<PathBuf>)> = level.par_iter().map(|d| read_level(d)).collect();
        let mut next = Vec::new();
        for (batch, subdirs) in read {
            for it in &batch.items {
                sink(&batch.dir, batch.name(it), it.is_dir, it.size, it.mtime);
            }
            next.extend(subdirs);
        }
        level = next;
    }
}

pub fn scan_dir(root: &Path, builder: &mut IndexBuilder) {
    scan_with(root, |dir, name, is_dir, size, mtime| {
        builder.add(dir, name, is_dir, size, mtime)
    });
}
