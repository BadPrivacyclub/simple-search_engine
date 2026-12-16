use std::cmp::Ordering;

use rayon::prelude::*;

use crate::history::History;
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

/// Order of search results.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Order {
    /// Most relevant first: match position, name length, path depth and open history.
    #[default]
    Relevance,
    /// Index order. Stops at the limit, the cheapest mode for very broad queries.
    Index,
    /// Most recently modified first. Entries in noisy folders count as older by a month
    /// per marker, so caches do not push documents out. An empty query matches every
    /// entry in this order.
    Newest,
}

/// Запрос: все слова должны входить в имя (без учета регистра).
#[derive(Clone, Debug)]
pub struct Query {
    tokens: Vec<String>,
    /// Tokens joined by a single space, compared against whole names.
    phrase: String,
    pub scope: Scope,
    pub kind: Kind,
    pub order: Order,
    pub limit: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub mtime: i64,
    /// Relevance score, higher is better. Zero for `Order::Index` and `Order::Newest`.
    pub score: f32,
}

/// Directory fragments that mark system, cache and build output locations. Matches
/// there rank lower, they are rarely what a person looks for.
const NOISY_DIRS: [&str; 8] = [
    "\\appdata\\",
    "\\windows\\winsxs\\",
    "\\$recycle.bin\\",
    "\\node_modules\\",
    "\\.git\\",
    "\\target\\",
    "\\temp\\",
    "\\cache\\",
];

fn is_word_start(name: &str, pos: usize) -> bool {
    name[..pos]
        .chars()
        .next_back()
        .is_none_or(|c| !c.is_alphanumeric())
}

/// Score of a lowercase name against lowercase query tokens. Every token is expected
/// to occur in the name, except in `Scope::Path` where it may occur in the directory.
pub(crate) fn name_score(tokens: &[String], phrase: &str, name: &str) -> f32 {
    let mut score = 0.0;
    for token in tokens {
        score += match name.find(token.as_str()) {
            Some(0) => 30.0,
            Some(pos) if is_word_start(name, pos) => 20.0,
            Some(_) => 10.0,
            None => 2.0,
        };
    }
    let stem = match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => name,
    };
    if name == phrase {
        score += 50.0;
    } else if stem == phrase {
        score += 40.0;
    }
    let token_len: usize = tokens.iter().map(String::len).sum();
    score += 20.0 * (token_len as f32 / name.len().max(1) as f32).min(1.0);
    score
}

/// Age in seconds added to an entry per noisy marker in `Order::Newest`.
const NOISY_AGE: i64 = 30 * 24 * 60 * 60;

fn noisy_markers(dir: &str) -> usize {
    // Directories are kept without the closing backslash, so `...\appdata` itself
    // matches the marker by its end.
    NOISY_DIRS
        .iter()
        .filter(|n| dir.contains(*n) || dir.ends_with(&n[..n.len() - 1]))
        .count()
}

/// Modification time made older by a month per noisy marker of the lowercase
/// directory. Hidden folders such as `.cargo` and dot files count as one more marker
/// each: tools keep their state there and touch it all the time.
fn recency(mtime: i64, dir: &str, name: &str) -> i64 {
    let markers =
        noisy_markers(dir) + usize::from(dir.contains("\\.")) + usize::from(name.starts_with('.'));
    mtime.saturating_sub(markers as i64 * NOISY_AGE)
}

impl Hit {
    /// Sort key of `Order::Newest`, higher is newer. Lets callers merge the results
    /// of several newest-first searches in the same order.
    pub fn recency(&self) -> i64 {
        let path = self.path.to_lowercase();
        // The index keeps directories without the closing backslash.
        let (dir, name) = match path.rfind('\\') {
            Some(end) => (&path[..end], &path[end + 1..]),
            None => ("", path.as_str()),
        };
        recency(self.mtime, dir, name)
    }
}

fn path_penalty(dir: &str) -> f32 {
    let depth = dir.bytes().filter(|&b| b == b'\\').count().min(20) as f32;
    // Every marker counts: a cache folder inside AppData is noisier than AppData alone.
    let noisy = noisy_markers(dir) as f32 * 15.0;
    depth * 0.5 + noisy
}

fn by_score_desc(a: &(f64, u32), b: &(f64, u32)) -> Ordering {
    b.0.total_cmp(&a.0).then(a.1.cmp(&b.1))
}

impl Query {
    pub fn new(text: &str) -> Self {
        let tokens: Vec<String> = text.split_whitespace().map(str::to_lowercase).collect();
        Self {
            phrase: tokens.join(" "),
            tokens,
            scope: Scope::Name,
            kind: Kind::Any,
            order: Order::Relevance,
            limit: 1000,
        }
    }

    pub(crate) fn tokens(&self) -> &[String] {
        &self.tokens
    }

    pub(crate) fn phrase(&self) -> &str {
        &self.phrase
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

    fn relevance(&self, index: &Index, e: &Entry, history: Option<&History>) -> f32 {
        let name = index.name_lower(e);
        let dir = index.dir_lower(e);
        let mut score = name_score(&self.tokens, &self.phrase, name) - path_penalty(dir);
        if let Some(history) = history {
            score += history.bonus(dir, name);
        }
        score
    }

    /// Sort key of `search_ranked`, higher first. Kept in f64: Unix seconds do not fit
    /// the precision of f32.
    fn rank_key(&self, index: &Index, e: &Entry, history: Option<&History>) -> f64 {
        match self.order {
            Order::Newest => recency(e.mtime, index.dir_lower(e), index.name_lower(e)) as f64,
            _ => f64::from(self.relevance(index, e, history)),
        }
    }
}

impl Index {
    fn hit(&self, id: u32, score: f32) -> Hit {
        let e = &self.entries()[id as usize];
        Hit {
            path: self.full_path(e),
            is_dir: Index::is_dir(e),
            size: e.size,
            mtime: e.mtime,
            score,
        }
    }

    /// Параллельный поиск. Порядок результатов задается `query.order`.
    pub fn search(&self, query: &Query) -> Vec<Hit> {
        self.search_where(query, None, |_| true)
    }

    /// Search that adds the open history to relevance and keeps only hits accepted by
    /// `keep`, for example the ones the asking user is allowed to see. The filter runs
    /// on the best candidates only, more candidates are taken while results are short.
    pub fn search_where(
        &self,
        query: &Query,
        history: Option<&History>,
        keep: impl Fn(&Hit) -> bool,
    ) -> Vec<Hit> {
        let everything_allowed = query.order == Order::Newest;
        if (query.tokens.is_empty() && !everything_allowed) || query.limit == 0 {
            return Vec::new();
        }
        match query.order {
            Order::Index => self.search_in_order(query, keep),
            Order::Relevance | Order::Newest => self.search_ranked(query, history, keep),
        }
    }

    fn search_in_order(&self, query: &Query, keep: impl Fn(&Hit) -> bool) -> Vec<Hit> {
        const CHUNK: usize = 1 << 15;
        const WAVE: usize = 32;
        let mut found = Vec::new();
        let mut offset = 0usize;
        for wave in self.entries().chunks(CHUNK * WAVE) {
            let part: Vec<Vec<u32>> = wave
                .par_chunks(CHUNK)
                .enumerate()
                .map(|(i, c)| {
                    let base = offset + i * CHUNK;
                    c.iter()
                        .enumerate()
                        .filter(|(_, e)| query.matches(self, e))
                        .map(|(j, _)| (base + j) as u32)
                        .collect()
                })
                .collect();
            offset += wave.len();
            for id in part.into_iter().flatten() {
                let hit = self.hit(id, 0.0);
                if keep(&hit) {
                    found.push(hit);
                    if found.len() >= query.limit {
                        return found;
                    }
                }
            }
        }
        found
    }

    fn search_ranked(
        &self,
        query: &Query,
        history: Option<&History>,
        keep: impl Fn(&Hit) -> bool,
    ) -> Vec<Hit> {
        let mut scored: Vec<(f64, u32)> = self
            .entries()
            .par_iter()
            .enumerate()
            .filter(|(_, e)| query.matches(self, e))
            .map(|(id, e)| (query.rank_key(self, e, history), id as u32))
            .collect();
        let relevance = query.order == Order::Relevance;

        let mut found = Vec::new();
        let mut start = 0;
        let mut pool = (query.limit * 4).max(64);
        while found.len() < query.limit && start < scored.len() {
            let rest = &mut scored[start..];
            let take = pool.min(rest.len());
            if take < rest.len() {
                rest.select_nth_unstable_by(take - 1, by_score_desc);
            }
            rest[..take].sort_unstable_by(by_score_desc);
            for &(key, id) in &rest[..take] {
                let hit = self.hit(id, if relevance { key as f32 } else { 0.0 });
                if keep(&hit) {
                    found.push(hit);
                    if found.len() >= query.limit {
                        break;
                    }
                }
            }
            start += take;
            pool = pool.saturating_mul(4);
        }
        found
    }
}
