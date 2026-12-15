use std::path::{Component, Path, Prefix};

use ntfs_reader::{DefaultPathCache, FileInfo, Mft, Volume};

use crate::update::normalize;
use crate::usn::current_state;
use crate::IndexBuilder;

/// Буква диска, если путь является корнем тома (`C:` или `C:\`).
pub(crate) fn drive_letter(root: &Path) -> Option<char> {
    let mut parts = root.components();
    let Some(Component::Prefix(p)) = parts.next() else {
        return None;
    };
    let Prefix::Disk(letter) = p.kind() else {
        return None;
    };
    match (parts.next(), parts.next()) {
        (None, _) | (Some(Component::RootDir), None) => Some(letter as char),
        _ => None,
    }
}

/// Читает MFT тома напрямую. Требует права администратора.
pub fn scan_volume(letter: char, builder: &mut IndexBuilder) -> Result<(), String> {
    let device = format!(r"\\.\{letter}:");
    let volume = Volume::new(&device).map_err(|e| e.to_string())?;
    // Позиция журнала берется до чтения MFT: изменения во время сканирования
    // будут применены повторно при первом обновлении.
    let journal_state = current_state(letter);
    let mft = Mft::new_compact(volume).map_err(|e| e.to_string())?;
    let mut cache = DefaultPathCache::new();
    for file in mft.files() {
        let info = FileInfo::with_cache(&file, &mut cache);
        if info.is_deleted {
            continue;
        }
        let Some(path) = info.path else { continue };
        let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        let Some(parent) = path.parent() else {
            continue;
        };
        let dir = normalize(&parent.to_string_lossy());
        let mtime = info.modified.map_or(0, |t| t.unix_timestamp());
        builder.add(&dir, &name, info.is_directory, info.size, mtime);
    }
    if let Some(state) = journal_state {
        builder.set_journal(state);
    }
    Ok(())
}
