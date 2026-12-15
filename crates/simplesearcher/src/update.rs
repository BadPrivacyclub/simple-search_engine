use std::fs;
use std::path::Path;

use crate::walk::{meta_fields, scan_with};
use crate::Index;

/// Путь, состояние которого могло измениться и требует сверки с файловой системой.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dirty {
    pub path: String,
    /// Путь был или мог быть каталогом (нужно, когда его уже нет на диске).
    pub dir_hint: bool,
    /// Содержимое каталога нужно прочитать заново (создание или перемещение).
    pub rescan: bool,
}

/// Приводит путь тома к виду `C:\dir\name`: убирает префикс `\\.\` или `\\?\`,
/// корню тома возвращает завершающий разделитель.
pub(crate) fn normalize(path: &str) -> String {
    let path = path
        .strip_prefix(r"\\.\")
        .or_else(|| path.strip_prefix(r"\\?\"))
        .unwrap_or(path);
    if path.ends_with(':') {
        format!("{path}\\")
    } else {
        path.to_string()
    }
}

/// Делит путь на каталог и имя. Корень тома остается с разделителем (`C:\`).
pub(crate) fn split_path(path: &str) -> Option<(String, &str)> {
    let i = path.rfind('\\')?;
    let (dir, name) = (&path[..i], &path[i + 1..]);
    if name.is_empty() {
        return None;
    }
    Some((normalize(dir), name))
}

/// Приводит индекс в соответствие с диском для перечисленных путей. Результат
/// не зависит от порядка и повторов, поэтому один и тот же путь можно сверять многократно.
pub fn reconcile(index: &mut Index, items: &[Dirty]) -> usize {
    let mut touched = 0;
    for item in items {
        let Some((dir, name)) = split_path(&item.path) else {
            continue;
        };
        match fs::symlink_metadata(Path::new(&item.path)) {
            Ok(meta) => {
                let (is_dir, size, mtime) = meta_fields(&meta);
                index.upsert(&dir, name, is_dir, size, mtime);
                if is_dir && item.rescan {
                    index.remove_tree(&item.path);
                    scan_with(Path::new(&item.path), |d, n, is_dir, size, mtime| {
                        index.upsert(d, n, is_dir, size, mtime)
                    });
                }
            }
            Err(_) => {
                let was_dir = index.remove(&dir, name).unwrap_or(false);
                if was_dir || item.dir_hint {
                    index.remove_tree(&item.path);
                }
            }
        }
        touched += 1;
    }
    touched
}
