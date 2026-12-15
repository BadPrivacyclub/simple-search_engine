use rayon::prelude::*;

use crate::index::{Entry, Index};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Scope {
    /// Совпадение только по имени.
    #[default]
    Name,
    /// Совпадение по имени или по пути каталога.
    Path,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Kind {
    #[default]
    Any,
    Files,
    Dirs,
}

/// Запрос: все слова должны входить в имя (без учета регистра).
#[derive(Clone, Debug)]
pub struct Query {
    tokens: Vec<String>,
    pub scope: Scope,
    pub kind: Kind,
    pub limit: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub mtime: i64,
}

impl Query {
    pub fn new(text: &str) -> Self {
        Self {
            tokens: text.split_whitespace().map(str::to_lowercase).collect(),
            scope: Scope::Name,
            kind: Kind::Any,
            limit: 1000,
        }
    }

    fn matches(&self, index: &Index, e: &Entry) -> bool {
        if Index::is_dead(e) {
            return false;
        }
        match self.kind {
            Kind::Files if Index::is_dir(e) => return false,
            Kind::Dirs if !Index::is_dir(e) => return false,
            _ => {}
        }
        let name = index.name_lower(e);
        match self.scope {
            Scope::Name => self.tokens.iter().all(|t| name.contains(t.as_str())),
            Scope::Path => {
                let dir = index.dir_lower(e);
                self.tokens
                    .iter()
                    .all(|t| name.contains(t.as_str()) || dir.contains(t.as_str()))
            }
        }
    }
}

impl Index {
    /// Параллельный поиск. Порядок результатов совпадает с порядком в индексе.
    pub fn search(&self, query: &Query) -> Vec<Hit> {
        if query.tokens.is_empty() || query.limit == 0 {
            return Vec::new();
        }
        const CHUNK: usize = 1 << 15;
        const WAVE: usize = 32;
        let mut found: Vec<&Entry> = Vec::new();
        for wave in self.entries().chunks(CHUNK * WAVE) {
            let part: Vec<Vec<&Entry>> = wave
                .par_chunks(CHUNK)
                .map(|c| c.iter().filter(|e| query.matches(self, e)).collect())
                .collect();
            found.extend(part.into_iter().flatten());
            if found.len() >= query.limit {
                found.truncate(query.limit);
                break;
            }
        }
        found
            .into_iter()
            .map(|e| Hit {
                path: self.full_path(e),
                is_dir: Index::is_dir(e),
                size: e.size,
                mtime: e.mtime,
            })
            .collect()
    }
}
