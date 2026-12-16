//! Open history: how often and how recently each path was opened ("frecency").
//! Feeds a bonus into search relevance and lists the most used items.

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::update::split_path;

const MAGIC: &[u8; 4] = b"SSHI";
const VERSION: u32 = 1;
/// Timestamps kept per path. Older visits only count toward the total.
const KEPT_VISITS: usize = 10;
const DAY: i64 = 86_400;

#[derive(Serialize, Deserialize, Clone, Debug)]
struct Visits {
    path: String,
    count: u32,
    recent: Vec<i64>,
}

impl Visits {
    /// Visit count weighted by the average age of the recent visits.
    fn frecency(&self, now: i64) -> f32 {
        if self.recent.is_empty() {
            return 0.0;
        }
        let total: f32 = self.recent.iter().map(|&t| visit_weight(now - t)).sum();
        total / self.recent.len() as f32 * self.count as f32
    }
}

fn visit_weight(age_secs: i64) -> f32 {
    match age_secs / DAY {
        d if d <= 4 => 100.0,
        d if d <= 14 => 70.0,
        d if d <= 31 => 50.0,
        d if d <= 90 => 30.0,
        _ => 10.0,
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Lowercase directory and name of a path, in the form the name index uses.
fn index_key(path: &str) -> Option<(String, String)> {
    split_path(path).map(|(dir, name)| (dir.to_lowercase(), name.to_lowercase()))
}

#[derive(Serialize, Deserialize, Default)]
pub struct History {
    /// Keyed by the lowercase path.
    visits: HashMap<String, Visits>,
    /// Lowercase name to (lowercase directory, relevance bonus), rebuilt on change.
    #[serde(skip)]
    bonuses: HashMap<String, Vec<(String, f32)>>,
}

impl History {
    /// Loads the history. A missing or unreadable file gives an empty history.
    pub fn load(path: &Path) -> Self {
        let mut history: History = fs::read(path)
            .ok()
            .filter(|b| b.len() > 8 && &b[..4] == MAGIC && b[4..8] == VERSION.to_le_bytes())
            .and_then(|b| postcard::from_bytes(&b[8..]).ok())
            .unwrap_or_default();
        history.refresh();
        history
    }

    /// Writes the history through a temporary file and a rename.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut bytes = MAGIC.to_vec();
        bytes.extend_from_slice(&VERSION.to_le_bytes());
        let bytes = postcard::to_extend(self, bytes)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let tmp = path.with_extension("tmp");
        fs::write(&tmp, bytes)?;
        fs::rename(tmp, path)
    }

    pub fn len(&self) -> usize {
        self.visits.len()
    }

    pub fn is_empty(&self) -> bool {
        self.visits.is_empty()
    }

    pub fn record_open(&mut self, path: &str) {
        self.record_open_at(path, now());
    }

    /// Records an open at a given Unix time. Useful for imports and tests.
    pub fn record_open_at(&mut self, path: &str, when: i64) {
        let visits = self
            .visits
            .entry(path.to_lowercase())
            .or_insert_with(|| Visits {
                path: path.to_string(),
                count: 0,
                recent: Vec::new(),
            });
        visits.path = path.to_string();
        visits.count += 1;
        visits.recent.push(when);
        visits.recent.sort_unstable();
        if visits.recent.len() > KEPT_VISITS {
            let extra = visits.recent.len() - KEPT_VISITS;
            visits.recent.drain(..extra);
        }
        self.refresh();
    }

    pub fn forget(&mut self, path: &str) {
        if self.visits.remove(&path.to_lowercase()).is_some() {
            self.refresh();
        }
    }

    pub fn frecency(&self, path: &str) -> f32 {
        self.visits
            .get(&path.to_lowercase())
            .map_or(0.0, |v| v.frecency(now()))
    }

    /// Paths ordered by frecency, the most used first.
    pub fn most_used(&self, limit: usize) -> Vec<(String, f32)> {
        let now = now();
        let mut all: Vec<(String, f32)> = self
            .visits
            .values()
            .map(|v| (v.path.clone(), v.frecency(now)))
            .filter(|(_, f)| *f > 0.0)
            .collect();
        all.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        all.truncate(limit);
        all
    }

    /// Recomputes relevance bonuses for the current time. Bonuses are fixed between
    /// calls, so a long running process refreshes them from time to time.
    pub fn refresh(&mut self) {
        let now = now();
        self.bonuses.clear();
        for v in self.visits.values() {
            let frecency = v.frecency(now);
            if frecency <= 0.0 {
                continue;
            }
            if let Some((dir, name)) = index_key(&v.path) {
                let bonus = 15.0 * (1.0 + frecency / 10.0).ln();
                self.bonuses.entry(name).or_default().push((dir, bonus));
            }
        }
    }

    /// Relevance bonus for an entry given as lowercase directory and name.
    pub(crate) fn bonus(&self, dir_lower: &str, name_lower: &str) -> f32 {
        self.bonuses
            .get(name_lower)
            .and_then(|list| list.iter().find(|(dir, _)| dir == dir_lower))
            .map_or(0.0, |(_, bonus)| *bonus)
    }

    /// Relevance bonus for a full path.
    pub(crate) fn bonus_for_path(&self, path: &str) -> f32 {
        index_key(path).map_or(0.0, |(dir, name)| self.bonus(&dir, &name))
    }
}
