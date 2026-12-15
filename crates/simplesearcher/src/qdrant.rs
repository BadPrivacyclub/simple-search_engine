//! Хранилище векторов на сервере Qdrant (или совместимом с его REST API, например DistX).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::vectors::{FileMeta, Ranked, Span, VectorBackend};

const QDRANT_STATE_FILE: &str = "qdrant_state.json";
const QDRANT_POINT_BATCH: usize = 64;
const QDRANT_DELETE_BATCH: usize = 500;
const QDRANT_OVERFETCH: usize = 6;

#[derive(Serialize, Deserialize, Default)]
struct QdrantState {
    model: String,
    dim: usize,
    next_id: u64,
    chunks: usize,
    files: HashMap<String, (i64, u64)>,
    /// Первый идентификатор точки и число точек каждого файла. Точки файла
    /// получают подряд идущие идентификаторы, поэтому удаление идет по списку id,
    /// а не по фильтру: фильтры поддерживаются не всеми совместимыми серверами.
    ranges: HashMap<String, (u64, usize)>,
}

/// Хранилище на сервере Qdrant (или совместимом с его REST API). Сервер хранит
/// векторы и ищет по ним, локально ведется только список учтенных файлов.
pub struct QdrantBackend {
    agent: ureq::Agent,
    base: String,
    collection: String,
    api_key: Option<String>,
    dir: PathBuf,
    state: QdrantState,
}

impl QdrantBackend {
    /// `url` вида `http://127.0.0.1:6333`. Шифрованное соединение не поддерживается,
    /// сервер должен быть доступен по HTTP. `dir` хранит локальное состояние.
    pub fn open(
        dir: &Path,
        url: &str,
        collection: &str,
        api_key: Option<String>,
    ) -> Result<Self, String> {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        if !url.starts_with("http://") {
            return Err("поддерживается только адрес вида http://хост:порт".into());
        }
        let state = fs::read(dir.join(QDRANT_STATE_FILE))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Ok(Self {
            agent: ureq::Agent::config_builder()
                .timeout_global(Some(std::time::Duration::from_secs(120)))
                .http_status_as_error(false)
                .build()
                .into(),
            base: url.trim_end_matches('/').to_string(),
            collection: collection.to_string(),
            api_key,
            dir: dir.to_path_buf(),
            state,
        })
    }

    /// Выполняет запрос. `Ok(None)` означает ответ 404.
    fn call(&self, method: &str, path: &str, body: Option<Value>) -> Result<Option<Value>, String> {
        let url = format!("{}{}", self.base, path);
        let mut builder = ureq::http::Request::builder().method(method).uri(&url);
        if let Some(key) = &self.api_key {
            builder = builder.header("api-key", key);
        }
        let sent = match body {
            Some(b) => {
                let bytes = serde_json::to_vec(&b).map_err(|e| e.to_string())?;
                let request = builder
                    .header("content-type", "application/json")
                    .body(bytes)
                    .map_err(|e| e.to_string())?;
                self.agent.run(request)
            }
            None => {
                let request = builder.body(()).map_err(|e| e.to_string())?;
                self.agent.run(request)
            }
        };
        let mut response = sent.map_err(|e| format!("Qdrant недоступен ({}): {e}", self.base))?;
        let status = response.status().as_u16();
        if status == 404 {
            return Ok(None);
        }
        if !(200..300).contains(&status) {
            let text = response.body_mut().read_to_string().unwrap_or_default();
            return Err(format!("Qdrant {method} {path}: {status} {text}"));
        }
        response
            .body_mut()
            .read_json::<Value>()
            .map(Some)
            .map_err(|e| e.to_string())
    }

    fn coll(&self, suffix: &str) -> String {
        format!("/collections/{}{}", self.collection, suffix)
    }
}

impl VectorBackend for QdrantBackend {
    fn prepare(&mut self, model: &str, dim: usize) -> Result<(), String> {
        let model_changed = self.state.model != model || self.state.dim != dim;
        if model_changed {
            self.call("DELETE", &self.coll(""), None)?;
            self.state = QdrantState {
                model: model.to_string(),
                dim,
                ..QdrantState::default()
            };
        }
        if self.call("GET", &self.coll(""), None)?.is_none() {
            // Коллекции нет (новая или сервер сброшен): учтенные файлы недействительны.
            self.state.files.clear();
            self.state.ranges.clear();
            self.state.chunks = 0;
            self.call(
                "PUT",
                &self.coll(""),
                Some(json!({ "vectors": { "size": dim, "distance": "Cosine" } })),
            )?;
            self.call(
                "PUT",
                &self.coll("/index?wait=true"),
                Some(json!({ "field_name": "key", "field_schema": "keyword" })),
            )?;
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
            if let Some((first, count)) = self.state.ranges.remove(k) {
                ids.extend(first..first + count as u64);
            }
        }
        for group in ids.chunks(QDRANT_DELETE_BATCH) {
            self.call(
                "POST",
                &self.coll("/points/delete?wait=true"),
                Some(json!({ "points": group })),
            )?;
        }
        for k in &drop {
            self.state.files.remove(k);
        }
        self.state.chunks = self.state.chunks.saturating_sub(ids.len());
        Ok(drop.len())
    }

    fn add_file(
        &mut self,
        meta: FileMeta,
        spans: &[Span],
        vectors: &[Vec<f32>],
    ) -> Result<(), String> {
        let points: Vec<Value> = spans
            .iter()
            .zip(vectors)
            .enumerate()
            .map(|(i, (span, v))| {
                json!({
                    "id": self.state.next_id + i as u64,
                    "vector": v,
                    "payload": { "path": meta.path, "key": meta.key, "start": span.start, "len": span.len },
                })
            })
            .collect();
        for group in points.chunks(QDRANT_POINT_BATCH) {
            self.call(
                "PUT",
                &self.coll("/points?wait=true"),
                Some(json!({ "points": group })),
            )?;
        }
        self.state
            .ranges
            .insert(meta.key.clone(), (self.state.next_id, points.len()));
        self.state.next_id += points.len() as u64;
        self.state.chunks += points.len();
        self.state.files.insert(meta.key, (meta.mtime, meta.size));
        Ok(())
    }

    fn search(&self, model: &str, query: &[f32], limit: usize) -> Result<Vec<Ranked>, String> {
        if self.state.model != model || self.state.dim != query.len() {
            return Err("индекс построен другой моделью, выполните semantic index заново".into());
        }
        let want = limit.max(1);
        let response = self
            .call(
                "POST",
                &self.coll("/points/search"),
                Some(json!({
                    "vector": query,
                    "limit": want * QDRANT_OVERFETCH,
                    "with_payload": true,
                })),
            )?
            .ok_or("коллекция Qdrant не найдена, выполните semantic index")?;
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for item in response["result"].as_array().into_iter().flatten() {
            let payload = &item["payload"];
            let (Some(path), Some(key)) = (payload["path"].as_str(), payload["key"].as_str())
            else {
                continue;
            };
            if !seen.insert(key.to_string()) {
                continue;
            }
            out.push(Ranked {
                path: path.to_string(),
                score: item["score"].as_f64().unwrap_or(0.0) as f32,
                span: Span {
                    start: payload["start"].as_u64().unwrap_or(0) as u32,
                    len: payload["len"].as_u64().unwrap_or(0) as u32,
                },
            });
            if out.len() >= want {
                break;
            }
        }
        Ok(out)
    }

    fn flush(&mut self) -> Result<(), String> {
        let bytes = serde_json::to_vec(&self.state).map_err(|e| e.to_string())?;
        let tmp = self.dir.join("qdrant_state.tmp");
        fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
        fs::rename(tmp, self.dir.join(QDRANT_STATE_FILE)).map_err(|e| e.to_string())
    }

    fn counts(&self) -> (usize, usize) {
        (self.state.files.len(), self.state.chunks)
    }
}
