//! Хранилище векторов на встроенном движке SeekStorm: внешние эмбеддинги, точный
//! перебор по скалярному произведению (векторы нормализованы, это косинус).

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use seekstorm::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::vectors::{FileMeta, Ranked, Span, VectorBackend};

const STATE_FILE: &str = "seekstorm_state.json";
const INDEX_DIR: &str = "seekstorm_index";
const OVERFETCH: usize = 6;

#[derive(Serialize, Deserialize, Default)]
struct State {
    model: String,
    dim: usize,
    chunks: usize,
    /// Идентификатор, который получит следующий документ.
    next_id: u64,
    files: HashMap<String, (i64, u64)>,
    /// Путь, первый идентификатор документа и фрагменты каждого файла. Документ SeekStorm
    /// соответствует одному фрагменту, идентификаторы файла идут подряд.
    ranges: HashMap<String, (String, u64, Vec<Span>)>,
}

pub struct SeekStormBackend {
    dir: PathBuf,
    runtime: tokio::runtime::Runtime,
    index: Option<IndexArc>,
    state: State,
}

impl SeekStormBackend {
    pub fn open(dir: &Path) -> Result<Self, String> {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        let state: State = fs::read(dir.join(STATE_FILE))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let index = if state.dim > 0 && dir.join(INDEX_DIR).is_dir() {
            runtime.block_on(open_index(&dir.join(INDEX_DIR))).ok()
        } else {
            None
        };
        Ok(Self {
            dir: dir.to_path_buf(),
            runtime,
            index,
            state,
        })
    }

    fn create(&mut self, dim: usize) -> Result<(), String> {
        let path = self.dir.join(INDEX_DIR);
        let _ = fs::remove_dir_all(&path);
        let config = IndexConfig {
            name: "simplesearcher".into(),
            clustering: Clustering::None,
            inference: Inference::External {
                dimensions: dim,
                precision: Precision::F32,
                quantization: Quantization::None,
                similarity: VectorSimilarity::Dot,
            },
            ..Default::default()
        };
        let schema: Vec<SchemaField> = serde_json::from_value(json!([
            { "field": "path", "field_type": "Text", "store": true, "index_lexical": false, "index_vector": false },
            { "field": "vector", "field_type": "Json", "store": false, "index_lexical": false, "index_vector": true }
        ]))
        .map_err(|e| e.to_string())?;
        let index = self
            .runtime
            .block_on(async {
                create_index(&path, config, &schema, &[])
                    .mute(true)
                    .force_shard_number(1)
                    .await
            })
            .map_err(|e| format!("SeekStorm: {e}"))?;
        self.index = Some(index);
        Ok(())
    }

    fn index(&self) -> Result<&IndexArc, String> {
        self.index
            .as_ref()
            .ok_or_else(|| "индекс SeekStorm не создан".to_string())
    }
}

impl VectorBackend for SeekStormBackend {
    fn prepare(&mut self, model: &str, dim: usize) -> Result<(), String> {
        if self.state.model != model || self.state.dim != dim || self.index.is_none() {
            self.index = None;
            self.state = State {
                model: model.to_string(),
                dim,
                ..State::default()
            };
            self.create(dim)?;
        }
        Ok(())
    }

    fn files(&self) -> HashMap<String, (i64, u64)> {
        self.state.files.clone()
    }

    fn retain(&mut self, keep: &dyn Fn(&str, (i64, u64)) -> bool) -> Result<usize, String> {
        let drop: Vec<String> = self
            .state
            .files
            .iter()
            .filter(|(k, v)| !keep(k, **v))
            .map(|(k, _)| k.clone())
            .collect();
        let mut ids: Vec<u64> = Vec::new();
        for k in &drop {
            if let Some((_, first, spans)) = self.state.ranges.remove(k) {
                ids.extend(first..first + spans.len() as u64);
            }
            self.state.files.remove(k);
        }
        if !ids.is_empty() {
            let index = self.index()?.clone();
            self.state.chunks = self.state.chunks.saturating_sub(ids.len());
            self.runtime.block_on(index.delete_documents(ids));
        }
        Ok(drop.len())
    }

    fn add_file(
        &mut self,
        meta: FileMeta,
        spans: &[Span],
        vectors: &[Vec<f32>],
    ) -> Result<(), String> {
        let index = self.index()?.clone();
        let docs: Vec<Document> = spans
            .iter()
            .zip(vectors)
            .map(|(_, v)| {
                serde_json::from_value(json!({ "path": meta.path, "vector": v }))
                    .map_err(|e| e.to_string())
            })
            .collect::<Result<_, _>>()?;
        let count = docs.len();
        let first = self.state.next_id;
        self.runtime.block_on(index.index_documents(docs));
        self.state.next_id += count as u64;
        self.state
            .ranges
            .insert(meta.key.clone(), (meta.path.clone(), first, spans.to_vec()));
        self.state.chunks += count;
        self.state.files.insert(meta.key, (meta.mtime, meta.size));
        Ok(())
    }

    fn search(&self, model: &str, query: &[f32], limit: usize) -> Result<Vec<Ranked>, String> {
        if self.state.model != model || self.state.dim != query.len() {
            return Err("индекс построен другой моделью, выполните semantic index заново".into());
        }
        if self.state.chunks == 0 {
            return Ok(Vec::new());
        }
        let index = self.index()?.clone();
        let want = limit.max(1);
        let result = self.runtime.block_on(index.search(SearchRequest {
            query_string: "",
            query_vector: Some(QueryVector::VecF32(query.to_vec())),
            length: want * OVERFETCH,
            result_type: ResultType::Topk,
            search_mode: SearchMode::Vector {
                similarity_threshold: None,
                ann_mode: AnnMode::All,
            },
            ..Default::default()
        }));
        let by_start: BTreeMap<u64, &str> = self
            .state
            .ranges
            .iter()
            .map(|(key, (_, first, _))| (*first, key.as_str()))
            .collect();
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for r in result.results {
            let id = r.doc_id as u64;
            let Some((first, key)) = by_start.range(..=id).next_back() else {
                continue;
            };
            let (path, _, spans) = &self.state.ranges[*key];
            let Some(span) = spans.get((id - first) as usize) else {
                continue;
            };
            if !seen.insert(*key) {
                continue;
            }
            out.push(Ranked {
                path: path.clone(),
                score: r.score,
                span: *span,
            });
            if out.len() >= want {
                break;
            }
        }
        Ok(out)
    }

    fn flush(&mut self) -> Result<(), String> {
        if let Some(index) = &self.index {
            let indexed = self.runtime.block_on(async {
                index.commit().await;
                index.read().await.indexed_doc_count().await
            });
            // Идентификаторы документов назначаются по порядку индексации, на этом держится
            // соответствие документов файлам. Расхождение означало бы испорченный индекс.
            if indexed as u64 != self.state.next_id {
                return Err(format!(
                    "SeekStorm: проиндексировано {indexed} документов, ожидалось {}",
                    self.state.next_id
                ));
            }
        }
        let bytes = serde_json::to_vec(&self.state).map_err(|e| e.to_string())?;
        let tmp = self.dir.join("seekstorm_state.tmp");
        fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
        fs::rename(tmp, self.dir.join(STATE_FILE)).map_err(|e| e.to_string())
    }

    fn counts(&self) -> (usize, usize) {
        (self.state.files.len(), self.state.chunks)
    }
}
