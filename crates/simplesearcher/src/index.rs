use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use serde::{Deserialize, Serialize};

const FLAG_DIR: u8 = 1;
const FLAG_DEAD: u8 = 2;

#[derive(Serialize, Deserialize, Clone, Copy)]
pub(crate) struct Entry {
    name_off: u32,
    name_len: u16,
    lower_off: u32,
    lower_len: u16,
    dir: u32,
    flags: u8,
    pub(crate) size: u64,
    pub(crate) mtime: i64,
}

/// Позиция журнала USN, до которой индекс тома актуален.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct JournalState {
    pub letter: char,
    pub journal_id: u64,
    pub usn: i64,
}

#[derive(Default)]
struct Lookup {
    dir_ids: HashMap<Box<str>, u32>,
    by_key: HashMap<u64, u32>,
}

fn entry_key(dir: u32, name_lower: &str) -> u64 {
    let mut h = DefaultHasher::new();
    dir.hash(&mut h);
    name_lower.hash(&mut h);
    h.finish()
}

/// Компактный индекс: имена лежат в двух буферах (оригинал и нижний регистр),
/// каталоги хранятся один раз и адресуются по номеру. Удаленные записи помечаются
/// флагом и вычищаются в `compact`.
#[derive(Serialize, Deserialize, Default)]
pub struct Index {
    dirs: Vec<Box<str>>,
    dirs_lower: Vec<Box<str>>,
    names: String,
    lower: String,
    entries: Vec<Entry>,
    dead: usize,
    journals: Vec<JournalState>,
    #[serde(skip)]
    lookup: Option<Lookup>,
}

impl Index {
    /// Число живых записей.
    pub fn len(&self) -> usize {
        self.entries.len() - self.dead
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(crate) fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub(crate) fn name(&self, e: &Entry) -> &str {
        &self.names[e.name_off as usize..e.name_off as usize + e.name_len as usize]
    }

    pub(crate) fn name_lower(&self, e: &Entry) -> &str {
        &self.lower[e.lower_off as usize..e.lower_off as usize + e.lower_len as usize]
    }

    pub(crate) fn dir_lower(&self, e: &Entry) -> &str {
        &self.dirs_lower[e.dir as usize]
    }

    pub(crate) fn is_dir(e: &Entry) -> bool {
        e.flags & FLAG_DIR != 0
    }

    pub(crate) fn is_dead(e: &Entry) -> bool {
        e.flags & FLAG_DEAD != 0
    }

    pub(crate) fn full_path(&self, e: &Entry) -> String {
        let dir = &self.dirs[e.dir as usize];
        let name = self.name(e);
        if dir.is_empty() {
            name.to_string()
        } else if dir.ends_with('\\') || dir.ends_with('/') {
            format!("{dir}{name}")
        } else {
            format!("{dir}\\{name}")
        }
    }

    /// Живые файлы (не каталоги) внутри перечисленных корней. Корни задаются путями
    /// каталогов в нижнем регистре, пустой список означает весь индекс.
    pub fn files_under(&self, roots_lower: &[String]) -> Vec<crate::Hit> {
        let roots: Vec<&str> = roots_lower
            .iter()
            .map(|r| r.trim_end_matches('\\'))
            .collect();
        let dir_ok: Vec<bool> = self
            .dirs_lower
            .iter()
            .map(|d| {
                roots.is_empty()
                    || roots.iter().any(|r| {
                        let d = d.trim_end_matches('\\');
                        d == *r || (d.starts_with(r) && d[r.len()..].starts_with('\\'))
                    })
            })
            .collect();
        self.entries
            .iter()
            .filter(|e| !Self::is_dead(e) && !Self::is_dir(e) && dir_ok[e.dir as usize])
            .map(|e| crate::Hit {
                path: self.full_path(e),
                is_dir: false,
                size: e.size,
                mtime: e.mtime,
                score: 0.0,
            })
            .collect()
    }

    pub fn journal(&self, letter: char) -> Option<JournalState> {
        self.journals
            .iter()
            .find(|j| j.letter.eq_ignore_ascii_case(&letter))
            .copied()
    }

    pub fn journals(&self) -> &[JournalState] {
        &self.journals
    }

    pub fn set_journal(&mut self, state: JournalState) {
        match self.journals.iter_mut().find(|j| j.letter == state.letter) {
            Some(slot) => *slot = state,
            None => self.journals.push(state),
        }
    }

    fn push(
        &mut self,
        dir: u32,
        name: &str,
        lower: &str,
        is_dir: bool,
        size: u64,
        mtime: i64,
    ) -> u32 {
        let id = self.entries.len() as u32;
        self.entries.push(Entry {
            name_off: self.names.len() as u32,
            name_len: name.len() as u16,
            lower_off: self.lower.len() as u32,
            lower_len: lower.len() as u16,
            dir,
            flags: if is_dir { FLAG_DIR } else { 0 },
            size,
            mtime,
        });
        self.names.push_str(name);
        self.lower.push_str(lower);
        id
    }

    fn ensure_lookup(&mut self) {
        if self.lookup.is_some() {
            return;
        }
        let mut lookup = Lookup::default();
        for (id, d) in self.dirs_lower.iter().enumerate() {
            lookup.dir_ids.insert(d.clone(), id as u32);
        }
        for (id, e) in self.entries.iter().enumerate() {
            if !Self::is_dead(e) {
                lookup
                    .by_key
                    .insert(entry_key(e.dir, self.name_lower(e)), id as u32);
            }
        }
        self.lookup = Some(lookup);
    }

    fn find(&self, dir_lower: &str, name_lower: &str) -> Option<u32> {
        let lookup = self.lookup.as_ref()?;
        let dir = *lookup.dir_ids.get(dir_lower)?;
        let id = *lookup.by_key.get(&entry_key(dir, name_lower))?;
        let e = &self.entries[id as usize];
        (!Self::is_dead(e) && e.dir == dir && self.name_lower(e) == name_lower).then_some(id)
    }

    fn kill(&mut self, id: u32) {
        let e = &mut self.entries[id as usize];
        if e.flags & FLAG_DEAD == 0 {
            e.flags |= FLAG_DEAD;
            self.dead += 1;
        }
    }

    /// Добавляет запись или заменяет существующую с тем же каталогом и именем.
    pub fn upsert(&mut self, dir: &str, name: &str, is_dir: bool, size: u64, mtime: i64) {
        let lower = name.to_lowercase();
        if name.len() > u16::MAX as usize || lower.len() > u16::MAX as usize {
            return;
        }
        self.ensure_lookup();
        let dir_lower = dir.to_lowercase();
        if let Some(old) = self.find(&dir_lower, &lower) {
            self.kill(old);
        }
        let dir_id = match self
            .lookup
            .as_ref()
            .and_then(|l| l.dir_ids.get(dir_lower.as_str()))
        {
            Some(&id) => id,
            None => {
                let id = self.dirs.len() as u32;
                self.dirs.push(dir.into());
                self.dirs_lower.push(dir_lower.as_str().into());
                if let Some(l) = self.lookup.as_mut() {
                    l.dir_ids.insert(dir_lower.into(), id);
                }
                id
            }
        };
        let id = self.push(dir_id, name, &lower, is_dir, size, mtime);
        if let Some(l) = self.lookup.as_mut() {
            l.by_key.insert(entry_key(dir_id, &lower), id);
        }
    }

    /// Удаляет запись. Возвращает `Some(true)`, если это был каталог.
    pub fn remove(&mut self, dir: &str, name: &str) -> Option<bool> {
        self.ensure_lookup();
        let id = self.find(&dir.to_lowercase(), &name.to_lowercase())?;
        let was_dir = Self::is_dir(&self.entries[id as usize]);
        self.kill(id);
        Some(was_dir)
    }

    /// Удаляет все записи внутри каталога `path` на любой глубине. Сам каталог остается.
    pub fn remove_tree(&mut self, path: &str) -> usize {
        let base = path.to_lowercase();
        let base = base.trim_end_matches('\\');
        let prefix = format!("{base}\\");
        let in_tree: Vec<bool> = self
            .dirs_lower
            .iter()
            .map(|d| &**d == base || d.starts_with(&prefix))
            .collect();
        let mut removed = 0;
        for e in &mut self.entries {
            if e.flags & FLAG_DEAD == 0 && in_tree[e.dir as usize] {
                e.flags |= FLAG_DEAD;
                removed += 1;
            }
        }
        self.dead += removed;
        removed
    }

    /// Доля удаленных записей, после которой имеет смысл вызывать `compact`.
    pub fn is_sparse(&self) -> bool {
        self.dead > 0 && self.dead * 5 > self.entries.len()
    }

    /// Перестраивает индекс без удаленных записей и неиспользуемых каталогов.
    pub fn compact(&mut self) {
        let mut builder = IndexBuilder::default();
        for e in self.entries.iter().filter(|e| !Self::is_dead(e)) {
            builder.add(
                &self.dirs[e.dir as usize],
                self.name(e),
                Self::is_dir(e),
                e.size,
                e.mtime,
            );
        }
        let journals = std::mem::take(&mut self.journals);
        *self = builder.finish();
        self.journals = journals;
    }
}

/// Приводит строку к нижнему регистру во временной арене. Для ASCII строка копируется
/// в арену и обрабатывается на месте, остальное идет через `str::to_lowercase`,
/// чтобы результат совпадал с разбором запросов (например, финальная сигма).
fn lowercase_in<'a>(bump: &'a bumpalo::Bump, s: &str) -> &'a str {
    if s.is_ascii() {
        let copy = bump.alloc_str(s);
        copy.make_ascii_lowercase();
        copy
    } else {
        bump.alloc_str(&s.to_lowercase())
    }
}

#[derive(Default)]
pub struct IndexBuilder {
    index: Index,
    dir_ids: HashMap<Box<str>, u32>,
    /// Временные строки одной записи. Сбрасывается после каждого `add`, поэтому
    /// на запись не приходится ни одного обращения к глобальному аллокатору.
    scratch: bumpalo::Bump,
}

impl IndexBuilder {
    pub fn len(&self) -> usize {
        self.index.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.index.entries.is_empty()
    }

    pub fn set_journal(&mut self, state: JournalState) {
        self.index.set_journal(state);
    }

    fn dir_id(&mut self, dir: &str, bump: &bumpalo::Bump) -> u32 {
        let lower = lowercase_in(bump, dir);
        if let Some(&id) = self.dir_ids.get(lower) {
            return id;
        }
        let id = self.index.dirs.len() as u32;
        self.index.dirs.push(dir.into());
        self.index.dirs_lower.push(lower.into());
        self.dir_ids.insert(lower.into(), id);
        id
    }

    /// Добавляет запись. Имена длиннее 65535 байт отбрасываются.
    pub fn add(&mut self, dir: &str, name: &str, is_dir: bool, size: u64, mtime: i64) {
        let mut bump = std::mem::take(&mut self.scratch);
        let lower = lowercase_in(&bump, name);
        if name.len() <= u16::MAX as usize && lower.len() <= u16::MAX as usize {
            let dir = self.dir_id(dir, &bump);
            self.index.push(dir, name, lower, is_dir, size, mtime);
        }
        bump.reset();
        self.scratch = bump;
    }

    pub fn finish(mut self) -> Index {
        let idx = &mut self.index;
        idx.entries.shrink_to_fit();
        idx.names.shrink_to_fit();
        idx.lower.shrink_to_fit();
        self.index
    }
}
