//! Хранилища векторов фрагментов: общий интерфейс и встроенная реализация
//! (int8, полный перебор).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

const STORE_FILE: &str = "vectors.bin";
const MAGIC: &[u8; 4] = b"SSVX";
/// Версия 2: формат postcard вместо bincode.
const VERSION: u32 = 2;

/// Файл в хранилище: путь, ключ (путь в нижнем регистре), время изменения и размер.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct FileMeta {
    pub path: String,
    pub key: String,
    pub mtime: i64,
    pub size: u64,
}

/// Фрагмент текста: смещение и длина в байтах извлеченного текста файла.
#[derive(Serialize, Deserialize, Clone, Copy, Debug)]
pub struct Span {
    pub start: u32,
    pub len: u32,
}

/// Результат поиска: лучший фрагмент файла и его близость к запросу.
#[derive(Clone, Debug)]
pub struct Ranked {
    pub path: String,
    pub score: f32,
    pub span: Span,
}

/// Хранилище векторов. Векторы приходят нормализованными, близость это косинус.
pub trait VectorBackend: Send {
    /// Готовит хранилище к работе с моделью. При смене модели или размерности
    /// прежнее содержимое сбрасывается.
    fn prepare(&mut self, model: &str, dim: usize) -> Result<(), String>;
    /// Известные файлы: ключ, (время изменения, размер).
    fn files(&self) -> HashMap<String, (i64, u64)>;
    /// Оставляет файлы, для которых `keep` истинно. Возвращает число удаленных.
    fn retain(&mut self, keep: &dyn Fn(&str, (i64, u64)) -> bool) -> Result<usize, String>;
    fn add_file(
        &mut self,
        meta: FileMeta,
        spans: &[Span],
        vectors: &[Vec<f32>],
    ) -> Result<(), String>;
    /// Лучшие фрагменты, по одному на файл, по убыванию близости.
    fn search(&self, model: &str, query: &[f32], limit: usize) -> Result<Vec<Ranked>, String>;
    fn flush(&mut self) -> Result<(), String>;
    /// Число файлов и фрагментов.
    fn counts(&self) -> (usize, usize);
}

#[derive(Serialize, Deserialize, Clone, Copy)]
struct ChunkRec {
    file: u32,
    span: Span,
    scale: f32,
}

/// Векторы фрагментов, квантованные в int8 с масштабом на каждый вектор.
#[derive(Serialize, Deserialize, Default)]
struct Store {
    model: String,
    dim: usize,
    files: Vec<FileMeta>,
    chunks: Vec<ChunkRec>,
    vecs: Vec<i8>,
}

impl Store {
    fn push(&mut self, file: u32, span: Span, vector: &[f32]) {
        let max = vector.iter().fold(0f32, |m, v| m.max(v.abs()));
        let scale = if max > 0.0 { max / 127.0 } else { 1.0 };
        self.vecs.extend(
            vector
                .iter()
                .map(|v| (v / scale).round().clamp(-127.0, 127.0) as i8),
        );
        self.chunks.push(ChunkRec { file, span, scale });
    }

    /// Оставляет только файлы, для которых `keep` истинно, и перенумеровывает остальное.
    fn retain_files(&mut self, keep: impl Fn(&FileMeta) -> bool) -> usize {
        let before = self.files.len();
        let mut remap: Vec<Option<u32>> = Vec::with_capacity(before);
        let mut files = Vec::new();
        for f in std::mem::take(&mut self.files) {
            if keep(&f) {
                remap.push(Some(files.len() as u32));
                files.push(f);
            } else {
                remap.push(None);
            }
        }
        let dim = self.dim;
        let mut chunks = Vec::new();
        let mut vecs = Vec::new();
        for (i, c) in self.chunks.iter().enumerate() {
            if let Some(new) = remap[c.file as usize] {
                chunks.push(ChunkRec { file: new, ..*c });
                vecs.extend_from_slice(&self.vecs[i * dim..(i + 1) * dim]);
            }
        }
        let removed = before - files.len();
        self.files = files;
        self.chunks = chunks;
        self.vecs = vecs;
        removed
    }
}

/// Встроенное хранилище: все векторы в памяти и в одном файле, поиск полным перебором.
pub struct LocalBackend {
    dir: PathBuf,
    store: Store,
}

impl LocalBackend {
    pub fn open(dir: &Path) -> Result<Self, String> {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let store = fs::read(dir.join(STORE_FILE))
            .ok()
            .filter(|b| b.len() > 8 && &b[..4] == MAGIC && b[4..8] == VERSION.to_le_bytes())
            .and_then(|b| postcard::from_bytes(&b[8..]).ok())
            .unwrap_or_default();
        Ok(Self {
            dir: dir.to_path_buf(),
            store,
        })
    }
}

impl VectorBackend for LocalBackend {
    fn prepare(&mut self, model: &str, dim: usize) -> Result<(), String> {
        if self.store.model != model || self.store.dim != dim {
            self.store = Store {
                model: model.to_string(),
                dim,
                ..Store::default()
            };
        }
        Ok(())
    }

    fn files(&self) -> HashMap<String, (i64, u64)> {
        self.store
            .files
            .iter()
            .map(|f| (f.key.clone(), (f.mtime, f.size)))
            .collect()
    }

    fn retain(&mut self, keep: &dyn Fn(&str, (i64, u64)) -> bool) -> Result<usize, String> {
        Ok(self.store.retain_files(|f| keep(&f.key, (f.mtime, f.size))))
    }

    fn add_file(
        &mut self,
        meta: FileMeta,
        spans: &[Span],
        vectors: &[Vec<f32>],
    ) -> Result<(), String> {
        let file = self.store.files.len() as u32;
        self.store.files.push(meta);
        for (span, v) in spans.iter().zip(vectors) {
            self.store.push(file, *span, v);
        }
        Ok(())
    }

    fn search(&self, model: &str, query: &[f32], limit: usize) -> Result<Vec<Ranked>, String> {
        let store = &self.store;
        if store.chunks.is_empty() {
            return Ok(Vec::new());
        }
        if store.dim != query.len() || store.model != model {
            return Err("индекс построен другой моделью, выполните semantic index заново".into());
        }
        let dim = store.dim;
        let scores: Vec<f32> = store
            .chunks
            .par_iter()
            .enumerate()
            .map(|(i, c)| {
                let v = &store.vecs[i * dim..(i + 1) * dim];
                let dot: f32 = v.iter().zip(query).map(|(a, b)| *a as f32 * b).sum();
                dot * c.scale
            })
            .collect();
        let mut order: Vec<u32> = (0..scores.len() as u32).collect();
        order.sort_unstable_by(|a, b| scores[*b as usize].total_cmp(&scores[*a as usize]));

        let mut seen = HashSet::new();
        let mut hits = Vec::new();
        for i in order {
            let chunk = store.chunks[i as usize];
            if !seen.insert(chunk.file) {
                continue;
            }
            hits.push(Ranked {
                path: store.files[chunk.file as usize].path.clone(),
                score: scores[i as usize],
                span: chunk.span,
            });
            if hits.len() >= limit.max(1) {
                break;
            }
        }
        Ok(hits)
    }

    fn flush(&mut self) -> Result<(), String> {
        let mut bytes = MAGIC.to_vec();
        bytes.extend_from_slice(&VERSION.to_le_bytes());
        let bytes = postcard::to_extend(&self.store, bytes).map_err(|e| e.to_string())?;
        let tmp = self.dir.join("vectors.tmp");
        fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
        fs::rename(tmp, self.dir.join(STORE_FILE)).map_err(|e| e.to_string())
    }

    fn counts(&self) -> (usize, usize) {
        (self.store.files.len(), self.store.chunks.len())
    }
}
