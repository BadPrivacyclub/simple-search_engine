use std::collections::HashMap;

use ntfs_reader::{
    Journal, JournalOptions, JournalPosition, NextUsn, NtfsReaderError, Reason, Volume,
};

use crate::index::JournalState;
use crate::update::{normalize, reconcile, Dirty};
use crate::Index;

const ATTRIBUTE_DIRECTORY: u32 = 0x10;

fn watched() -> Reason {
    Reason::FILE_CREATE
        | Reason::FILE_DELETE
        | Reason::RENAME_OLD_NAME
        | Reason::RENAME_NEW_NAME
        | Reason::DATA_OVERWRITE
        | Reason::DATA_EXTEND
        | Reason::DATA_TRUNCATION
}

#[derive(Debug)]
pub enum WatchError {
    /// Для тома нет сохраненной позиции журнала: нужна полная индексация.
    NoState,
    /// Журнал пересоздан или перезаписан: изменения потеряны, нужна полная индексация.
    Stale,
    Failed(String),
}

impl std::fmt::Display for WatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WatchError::NoState => write!(f, "нет сохраненной позиции журнала"),
            WatchError::Stale => write!(f, "журнал пересоздан или переполнен"),
            WatchError::Failed(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for WatchError {}

fn map_error(e: NtfsReaderError) -> WatchError {
    match e {
        NtfsReaderError::JournalIdMismatch | NtfsReaderError::JournalEntryDeleted => {
            WatchError::Stale
        }
        other => WatchError::Failed(other.to_string()),
    }
}

/// Позиция конца журнала тома. `None`, если журнал не включен или нет прав.
pub fn journal_state(letter: char) -> Option<JournalState> {
    current_state(letter)
}

pub(crate) fn current_state(letter: char) -> Option<JournalState> {
    let volume = Volume::new(format!(r"\\.\{letter}:")).ok()?;
    let journal = Journal::new(volume, JournalOptions::default()).ok()?;
    let pos = journal.position();
    Some(JournalState {
        letter: letter.to_ascii_uppercase(),
        journal_id: pos.journal_id,
        usn: pos.usn,
    })
}

#[derive(Debug, Default, Clone)]
pub struct PollStats {
    pub records: usize,
    pub paths: usize,
    /// Пути, сверенные с диском (для точечного обновления индекса содержимого).
    pub changed: Vec<String>,
}

/// Применяет изменения журнала USN тома к индексу.
pub struct Watcher {
    letter: char,
    journal: Journal,
}

impl Watcher {
    /// Открывает журнал с позиции, сохраненной в индексе.
    pub fn open(index: &Index, letter: char) -> Result<Self, WatchError> {
        let state = index.journal(letter).ok_or(WatchError::NoState)?;
        let volume = Volume::new(format!(r"\\.\{letter}:")).map_err(map_error)?;
        let options = JournalOptions {
            reason_mask: watched(),
            next_usn: NextUsn::Custom(JournalPosition {
                journal_id: state.journal_id,
                usn: state.usn,
            }),
            ..JournalOptions::default()
        };
        let journal = Journal::new(volume, options).map_err(map_error)?;
        Ok(Self {
            letter: letter.to_ascii_uppercase(),
            journal,
        })
    }

    /// Читает журнал до текущего конца и сверяет затронутые пути с диском.
    /// Позиция в индексе обновляется после каждой страницы.
    pub fn poll(&mut self, index: &mut Index) -> Result<PollStats, WatchError> {
        let mut stats = PollStats::default();
        loop {
            let page = self.journal.read_sized(1 << 20).map_err(map_error)?;
            stats.records += page.records.len();

            let mut merged = HashMap::new();
            for rec in &page.records {
                let slot = merged
                    .entry((rec.file_id, rec.parent_id, rec.name.clone()))
                    .or_insert((rec, Reason::default()));
                slot.0 = rec;
                slot.1 |= rec.reason;
            }

            let mut dirty: HashMap<String, Dirty> = HashMap::new();
            for (rec, reason) in merged.into_values() {
                let data_closed = reason.contains(Reason::CLOSE)
                    && reason.intersects(
                        Reason::DATA_OVERWRITE | Reason::DATA_EXTEND | Reason::DATA_TRUNCATION,
                    );
                let structural = reason.intersects(
                    Reason::FILE_CREATE
                        | Reason::FILE_DELETE
                        | Reason::RENAME_OLD_NAME
                        | Reason::RENAME_NEW_NAME,
                );
                if !(structural || data_closed) {
                    continue;
                }
                let Some(path) = self.journal.resolve_path(rec) else {
                    continue;
                };
                let path = normalize(&path.to_string_lossy());
                let is_dir = rec.file_attributes & ATTRIBUTE_DIRECTORY != 0;
                let rescan =
                    is_dir && reason.intersects(Reason::FILE_CREATE | Reason::RENAME_NEW_NAME);
                let slot = dirty.entry(path.clone()).or_insert(Dirty {
                    path,
                    dir_hint: false,
                    rescan: false,
                });
                slot.dir_hint |= is_dir;
                slot.rescan |= rescan;
            }

            let items: Vec<Dirty> = dirty.into_values().collect();
            stats.paths += reconcile(index, &items);
            stats.changed.extend(items.into_iter().map(|d| d.path));
            let pos = self.journal.position();
            index.set_journal(JournalState {
                letter: self.letter,
                journal_id: pos.journal_id,
                usn: pos.usn,
            });
            if page.caught_up {
                return Ok(stats);
            }
        }
    }
}
