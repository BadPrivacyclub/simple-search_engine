use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rayon::prelude::*;

use crate::content::{select_files, size_limit};
use crate::extract::extract;
use crate::vectors::{FileMeta, LocalBackend, Ranked, Span, VectorBackend};
use crate::{ContentIndex, ContentOptions, Index};

const CHUNK_CHARS: usize = 900;
const OVERLAP_CHARS: usize = 100;
const MAX_CHUNKS_PER_FILE: usize = 40;
const EMBED_BATCH: usize = 32;
const FILES_PER_SAVE: usize = 300;
const QUERY_CACHE: usize = 256;
const RRF_K: f32 = 60.0;

/// Источник векторных представлений текста.
pub trait Embedder {
    /// Идентификатор модели. Индекс, построенный другой моделью, не используется.
    fn model_id(&self) -> String;
    fn dim(&self) -> usize;
    fn embed_passages(&mut self, texts: &[&str]) -> Result<Vec<Vec<f32>>, String>;
    fn embed_query(&mut self, text: &str) -> Result<Vec<f32>, String>;
}

const MODEL_NAME: &str = "multilingual-e5-small";
const MODEL_URL: &str = "https://huggingface.co/intfloat/multilingual-e5-small/resolve/main/";
const MODEL_FILES: [&str; 5] = [
    "onnx/model.onnx",
    "tokenizer.json",
    "config.json",
    "special_tokens_map.json",
    "tokenizer_config.json",
];

/// Скачивает файлы модели в `dir`, если их еще нет. Загрузка идет через системный
/// `curl.exe`: он использует хранилище сертификатов Windows и работает за корпоративным
/// прокси, где встроенный загрузчик `hf-hub` отвергает сертификат.
pub fn download_model(dir: &Path) -> Result<PathBuf, String> {
    let target = dir.join(MODEL_NAME);
    for file in MODEL_FILES {
        let path = target.join(file);
        if path.metadata().is_ok_and(|m| m.len() > 0) {
            continue;
        }
        fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
        let partial = path.with_extension("part");
        let status = std::process::Command::new("curl.exe")
            .args([
                "--location",
                "--fail",
                "--retry",
                "3",
                "--silent",
                "--show-error",
                "--output",
            ])
            .arg(&partial)
            .arg(format!("{MODEL_URL}{file}"))
            .status()
            .map_err(|e| format!("curl.exe: {e}"))?;
        if !status.success() {
            let _ = fs::remove_file(&partial);
            return Err(format!("не удалось скачать {file}, код {status}"));
        }
        fs::rename(&partial, &path).map_err(|e| e.to_string())?;
    }
    Ok(target)
}

/// Локальная модель на ONNX Runtime (multilingual-e5-small). Файлы модели
/// скачиваются при первом запуске в `cache_dir`, см. `download_model`.
pub struct FastEmbedder {
    model: fastembed::TextEmbedding,
}

impl FastEmbedder {
    pub fn new(cache_dir: &Path) -> Result<Self, String> {
        Self::with_gpu(cache_dir, false)
    }

    /// `gpu = true` запускает модель на видеокарте через DirectML. Требует сборки
    /// с функцией `directml`, иначе возвращается ошибка.
    pub fn with_gpu(cache_dir: &Path, gpu: bool) -> Result<Self, String> {
        let options = fastembed::InitOptionsUserDefined::new();
        #[cfg(feature = "directml")]
        let options = if gpu {
            options.with_execution_providers(vec![ort::ep::DirectML::default().build()])
        } else {
            options
        };
        #[cfg(not(feature = "directml"))]
        if gpu {
            return Err("сборка без функции directml, пересоберите с --features directml".into());
        }
        let dir = download_model(cache_dir)?;
        let read = |name: &str| fs::read(dir.join(name)).map_err(|e| format!("{name}: {e}"));
        let tokenizer = fastembed::TokenizerFiles {
            tokenizer_file: read("tokenizer.json")?,
            config_file: read("config.json")?,
            special_tokens_map_file: read("special_tokens_map.json")?,
            tokenizer_config_file: read("tokenizer_config.json")?,
        };
        let model = fastembed::UserDefinedEmbeddingModel::new(read("onnx/model.onnx")?, tokenizer)
            .with_pooling(fastembed::Pooling::Mean);
        let model = fastembed::TextEmbedding::try_new_from_user_defined(model, options)
            .map_err(|e| format!("{e}: {e:?}"))?;
        Ok(Self { model })
    }
}

impl Embedder for FastEmbedder {
    fn model_id(&self) -> String {
        "multilingual-e5-small".into()
    }

    fn dim(&self) -> usize {
        384
    }

    fn embed_passages(&mut self, texts: &[&str]) -> Result<Vec<Vec<f32>>, String> {
        let prefixed: Vec<String> = texts.iter().map(|t| format!("passage: {t}")).collect();
        self.model
            .embed(prefixed, Some(EMBED_BATCH))
            .map_err(|e| e.to_string())
    }

    fn embed_query(&mut self, text: &str) -> Result<Vec<f32>, String> {
        let mut out = self
            .model
            .embed(vec![format!("query: {text}")], None)
            .map_err(|e| e.to_string())?;
        out.pop().ok_or_else(|| "пустой ответ модели".to_string())
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SemanticStats {
    pub indexed: usize,
    pub skipped: usize,
    pub deleted: usize,
    pub unchanged: usize,
    pub chunks: usize,
}

#[derive(Debug, Clone)]
pub struct SemanticHit {
    pub path: String,
    /// Косинусная близость лучшего фрагмента.
    pub score: f32,
    pub snippet: String,
}

#[derive(Debug, Clone)]
pub struct HybridHit {
    pub path: String,
    /// Сумма вкладов по рангам в обоих списках (Reciprocal Rank Fusion).
    pub score: f32,
    pub snippet: String,
    pub in_text: bool,
    pub in_semantic: bool,
}

/// Семантический индекс: фрагменты файлов с векторами, поиск по близости.
pub struct SemanticIndex {
    dir: PathBuf,
    backend: Mutex<Box<dyn VectorBackend>>,
    queries: Mutex<HashMap<String, Vec<f32>>>,
}

fn normalize(v: &mut [f32]) {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        v.iter_mut().for_each(|x| *x /= norm);
    }
}

/// Извлеченный текст файла и его фрагменты (смещение и длина в байтах).
type Extracted = (String, Vec<(usize, usize)>);

/// Делит текст на перекрывающиеся фрагменты по границам слов. Возвращает
/// смещения и длины в байтах.
fn chunk_text(text: &str) -> Vec<(usize, usize)> {
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < text.len() && chunks.len() < MAX_CHUNKS_PER_FILE {
        let mut end = start;
        let mut chars = 0;
        for (i, c) in text[start..].char_indices() {
            end = start + i + c.len_utf8();
            chars += 1;
            if chars >= CHUNK_CHARS {
                break;
            }
        }
        if end < text.len() {
            if let Some(space) = text[start..end].rfind(char::is_whitespace) {
                if space > 0 {
                    end = start + space;
                }
            }
        }
        if !text[start..end].trim().is_empty() {
            chunks.push((start, end - start));
        }
        if end >= text.len() {
            break;
        }
        let mut next = end.saturating_sub(OVERLAP_CHARS);
        while !text.is_char_boundary(next) {
            next -= 1;
        }
        start = next.max(start + 1);
        while start < text.len() && !text.is_char_boundary(start) {
            start += 1;
        }
    }
    chunks
}

impl SemanticIndex {
    /// Встроенное хранилище векторов в каталоге `dir`.
    pub fn open(dir: &Path) -> Result<Self, String> {
        Ok(Self::with_backend(dir, Box::new(LocalBackend::open(dir)?)))
    }

    #[cfg(feature = "qdrant")]
    /// Векторы хранятся на сервере Qdrant (`http://хост:порт`), в `dir` лежит только
    /// список учтенных файлов.
    pub fn open_qdrant(
        dir: &Path,
        url: &str,
        collection: &str,
        api_key: Option<String>,
    ) -> Result<Self, String> {
        Ok(Self::with_backend(
            dir,
            Box::new(crate::qdrant::QdrantBackend::open(
                dir, url, collection, api_key,
            )?),
        ))
    }

    #[cfg(feature = "seekstorm")]
    /// Векторы хранятся во встроенном движке SeekStorm.
    pub fn open_seekstorm(dir: &Path) -> Result<Self, String> {
        Ok(Self::with_backend(
            dir,
            Box::new(crate::seekstorm_backend::SeekStormBackend::open(dir)?),
        ))
    }

    pub fn with_backend(dir: &Path, backend: Box<dyn VectorBackend>) -> Self {
        Self {
            dir: dir.to_path_buf(),
            backend: Mutex::new(backend),
            queries: Mutex::new(HashMap::new()),
        }
    }

    pub fn chunk_count(&self) -> usize {
        self.backend.lock().unwrap().counts().1
    }

    pub fn file_count(&self) -> usize {
        self.backend.lock().unwrap().counts().0
    }

    /// Сверяет индекс с индексом имен: новые и измененные файлы режутся на фрагменты
    /// и получают векторы, исчезнувшие удаляются. Состояние сохраняется порциями.
    pub fn update(
        &self,
        names: &Index,
        opts: &ContentOptions,
        embedder: &mut dyn Embedder,
    ) -> Result<SemanticStats, String> {
        fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let own = {
            let dir = fs::canonicalize(&self.dir).map_err(|e| e.to_string())?;
            format!(
                "{}\\",
                crate::update::normalize(&dir.to_string_lossy()).to_lowercase()
            )
        };
        let mut opts = opts.clone();
        opts.ocr_dir = None;
        let candidates: Vec<_> = select_files(names, &opts, &own);

        let mut backend = self.backend.lock().unwrap();
        backend.prepare(&embedder.model_id(), embedder.dim())?;
        let current: HashMap<&str, (i64, u64)> = candidates
            .iter()
            .map(|(k, h, _)| (k.as_str(), (h.mtime, h.size)))
            .collect();
        let mut stats = SemanticStats {
            deleted: backend
                .files()
                .keys()
                .filter(|k| !current.contains_key(k.as_str()))
                .count(),
            ..SemanticStats::default()
        };
        backend.retain(&|key, meta| current.get(key) == Some(&meta))?;
        let known = backend.files();
        let changed: Vec<_> = candidates
            .into_iter()
            .filter(|(k, _, _)| !known.contains_key(k))
            .collect();
        stats.unchanged = known.len();

        for batch in changed.chunks(FILES_PER_SAVE) {
            let extracted: Vec<Option<Extracted>> = batch
                .par_iter()
                .map(|(_, hit, format)| {
                    let text = extract(Path::new(&hit.path), *format, size_limit(&opts, *format))?;
                    let chunks = chunk_text(&text);
                    (!chunks.is_empty()).then_some((text, chunks))
                })
                .collect();
            for ((key, hit, _), item) in batch.iter().zip(extracted) {
                let Some((text, chunks)) = item else {
                    stats.skipped += 1;
                    continue;
                };
                let mut vectors = Vec::with_capacity(chunks.len());
                for group in chunks.chunks(EMBED_BATCH) {
                    let texts: Vec<&str> = group.iter().map(|&(s, l)| &text[s..s + l]).collect();
                    vectors.extend(embedder.embed_passages(&texts)?);
                }
                vectors.iter_mut().for_each(|v| normalize(v));
                let spans: Vec<Span> = chunks
                    .iter()
                    .map(|&(start, len)| Span {
                        start: start as u32,
                        len: len as u32,
                    })
                    .collect();
                stats.chunks += spans.len();
                stats.indexed += 1;
                backend.add_file(
                    FileMeta {
                        path: hit.path.clone(),
                        key: key.clone(),
                        mtime: hit.mtime,
                        size: hit.size,
                    },
                    &spans,
                    &vectors,
                )?;
            }
            backend.flush()?;
        }
        backend.flush()?;
        Ok(stats)
    }

    fn query_vector(&self, embedder: &mut dyn Embedder, query: &str) -> Result<Vec<f32>, String> {
        if let Some(v) = self.queries.lock().unwrap().get(query) {
            return Ok(v.clone());
        }
        let mut v = embedder.embed_query(query)?;
        normalize(&mut v);
        let mut cache = self.queries.lock().unwrap();
        if cache.len() >= QUERY_CACHE {
            cache.clear();
        }
        cache.insert(query.to_string(), v.clone());
        Ok(v)
    }

    /// Поиск по смыслу: лучший фрагмент каждого файла, файлы по убыванию близости.
    pub fn search(
        &self,
        embedder: &mut dyn Embedder,
        query: &str,
        limit: usize,
    ) -> Result<Vec<SemanticHit>, String> {
        let opts = ContentOptions::default();
        Ok(self
            .rank(embedder, query, limit)?
            .into_iter()
            .map(|r| {
                let snippet = excerpt(&r.path, &r.span, &opts);
                SemanticHit {
                    path: r.path,
                    score: r.score,
                    snippet,
                }
            })
            .collect())
    }

    /// Ранжирование без чтения файлов: путь, близость и лучший фрагмент.
    fn rank(
        &self,
        embedder: &mut dyn Embedder,
        query: &str,
        limit: usize,
    ) -> Result<Vec<Ranked>, String> {
        let q = self.query_vector(embedder, query)?;
        self.backend
            .lock()
            .unwrap()
            .search(&embedder.model_id(), &q, limit)
    }
}

/// Фрагмент текста файла по записи чанка. Файл читается заново.
fn excerpt(path: &str, span: &Span, opts: &ContentOptions) -> String {
    let lower = path.to_lowercase();
    let ext = lower.rsplit_once('.').map_or("", |(_, e)| e);
    let format = if ext == "pdf" {
        crate::extract::Format::Pdf
    } else if opts.doc_extensions.iter().any(|e| e == ext) {
        crate::extract::Format::Office
    } else {
        crate::extract::Format::Text
    };
    let Some(text) = extract(Path::new(path), format, u64::MAX >> 1) else {
        return String::new();
    };
    let (start, end) = (span.start as usize, (span.start + span.len) as usize);
    let Some(piece) = text.get(start..end.min(text.len())) else {
        return String::new();
    };
    let flat = piece.split_whitespace().collect::<Vec<_>>().join(" ");
    flat.chars().take(240).collect()
}

/// Гибридный поиск: BM25 по содержимому и поиск по смыслу объединяются по рангам
/// (Reciprocal Rank Fusion). Фрагмент берется из текстового поиска, если файл найден им,
/// иначе из семантического.
pub fn hybrid_search(
    content: &ContentIndex,
    semantic: &SemanticIndex,
    embedder: &mut dyn Embedder,
    query: &str,
    limit: usize,
) -> Result<Vec<HybridHit>, String> {
    let pool = (limit * 4).max(50);
    let text = content
        .search_ranked(query, pool)
        .map_err(|e| e.to_string())?;
    let meaning = semantic.rank(embedder, query, pool)?;
    let mut fused: HashMap<String, (HybridHit, Option<Span>)> = HashMap::new();
    let blank = |path: &str| HybridHit {
        path: path.to_string(),
        score: 0.0,
        snippet: String::new(),
        in_text: false,
        in_semantic: false,
    };
    for (rank, (path, _)) in text.into_iter().enumerate() {
        let entry = fused
            .entry(path.to_lowercase())
            .or_insert_with(|| (blank(&path), None));
        entry.0.score += 1.0 / (RRF_K + rank as f32 + 1.0);
        entry.0.in_text = true;
    }
    for (rank, r) in meaning.into_iter().enumerate() {
        let entry = fused
            .entry(r.path.to_lowercase())
            .or_insert_with(|| (blank(&r.path), None));
        entry.0.score += 1.0 / (RRF_K + rank as f32 + 1.0);
        entry.0.in_semantic = true;
        entry.1 = Some(r.span);
    }
    let mut hits: Vec<(HybridHit, Option<Span>)> = fused.into_values().collect();
    hits.sort_by(|a, b| {
        b.0.score
            .total_cmp(&a.0.score)
            .then_with(|| a.0.path.cmp(&b.0.path))
    });
    hits.truncate(limit.max(1));
    // Файлы читаются только ради итоговых фрагментов.
    let opts = ContentOptions::default();
    Ok(hits
        .into_iter()
        .map(|(mut hit, chunk)| {
            hit.snippet = if hit.in_text {
                content
                    .snippet(query, &hit.path)
                    .ok()
                    .flatten()
                    .unwrap_or_default()
            } else {
                chunk
                    .map(|c| excerpt(&hit.path, &c, &opts))
                    .unwrap_or_default()
            };
            hit
        })
        .collect())
}
