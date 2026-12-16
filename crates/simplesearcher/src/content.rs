use std::collections::{HashMap, HashSet};
use std::fs;
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use tantivy::collector::TopDocs;
use tantivy::query::QueryParser;
use tantivy::query::{BooleanQuery, Occur, Query, RangeQuery};
use tantivy::schema::{Field, Schema, Value, FAST, STORED, STRING, TEXT};
use tantivy::snippet::SnippetGenerator;
use tantivy::{Index as TantivyIndex, IndexReader, IndexWriter, TantivyDocument, Term};

use crate::extract::{extract, Format};
use crate::ocr::OcrService;
use crate::walk::meta_fields;
use crate::{Hit, Index};

const STATE_FILE: &str = "state.bin";
const STATE_MAGIC: &[u8; 4] = b"SSCS";
/// Версия 2: в состоянии сохраняются исключения.
const STATE_VERSION: u32 = 2;
const BATCH: usize = 20_000;
const IMAGE_BATCH: usize = 200;
const FULL_HEAP: usize = 128 * 1024 * 1024;
const SYNC_HEAP: usize = 32 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum ContentError {
    #[error("ошибка ввода-вывода: {0}")]
    Io(#[from] std::io::Error),
    #[error("ошибка индекса: {0}")]
    Tantivy(String),
    #[error("неверный запрос: {0}")]
    Query(String),
}

fn tv(e: impl std::fmt::Display) -> ContentError {
    ContentError::Tantivy(e.to_string())
}

/// Что и как попадает в полнотекстовый индекс.
#[derive(Clone, Debug)]
pub struct ContentOptions {
    /// Каталоги-корни в нижнем регистре, пустой список означает весь индекс имен.
    pub roots: Vec<String>,
    /// Подстроки пути в нижнем регистре, при совпадении файл пропускается.
    pub exclude: Vec<String>,
    /// Текстовые расширения без точки в нижнем регистре.
    pub extensions: Vec<String>,
    /// Расширения документов (PDF, Office).
    pub doc_extensions: Vec<String>,
    /// Расширения изображений, обрабатываются только при заданном `ocr_dir`.
    pub image_extensions: Vec<String>,
    pub max_size: u64,
    pub max_doc_size: u64,
    /// Изображения меньше этого размера считаются значками и пропускаются.
    pub min_image_size: u64,
    /// Каталог OCR (см. `ocr::setup`). `None` отключает распознавание изображений.
    pub ocr_dir: Option<PathBuf>,
    /// Число потоков записи tantivy при полной индексации.
    pub writer_threads: usize,
}

impl Default for ContentOptions {
    fn default() -> Self {
        let words = |s: &str| s.split_whitespace().map(str::to_string).collect();
        Self {
            roots: Vec::new(),
            exclude: words(
                "\\node_modules\\ \\.git\\ \\target\\ \\appdata\\ \\windows\\ \\$recycle.bin\\ \\.cache\\ \\.cargo\\ \\.rustup\\",
            ),
            extensions: words(
                "txt md markdown rst log csv tsv json yaml yml toml ini cfg conf xml html htm css \
                 js mjs ts tsx jsx py rs c h cpp hpp cc cs java kt go rb php swift sql sh bat cmd ps1 tex",
            ),
            doc_extensions: words("pdf docx xlsx pptx doc xls ppt"),
            image_extensions: words("png jpg jpeg bmp tif tiff"),
            max_size: 2 * 1024 * 1024,
            max_doc_size: 64 * 1024 * 1024,
            min_image_size: 20 * 1024,
            ocr_dir: None,
            writer_threads: 2,
        }
    }
}

/// Ограничения поиска по размеру и времени изменения. Проверяются по быстрым полям
/// индекса без чтения файлов.
#[derive(Clone, Copy, Debug, Default)]
pub struct ContentFilter {
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
    /// Время изменения не раньше (секунды Unix).
    pub modified_after: Option<i64>,
    /// Время изменения не позже (секунды Unix).
    pub modified_before: Option<i64>,
}

impl ContentFilter {
    pub fn is_empty(&self) -> bool {
        self.min_size.is_none()
            && self.max_size.is_none()
            && self.modified_after.is_none()
            && self.modified_before.is_none()
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct ContentStats {
    pub added: usize,
    pub skipped: usize,
    pub deleted: usize,
    pub unchanged: usize,
}

#[derive(Debug, Clone)]
pub struct ContentHit {
    pub path: String,
    pub score: f32,
    /// Фрагмент текста, найденные слова выделены квадратными скобками.
    pub snippet: String,
}

/// Состояние на диске: область индексации и (время, размер) каждого учтенного файла.
#[derive(Serialize, Deserialize, Default)]
struct Saved {
    roots: Vec<String>,
    ocr: bool,
    /// Исключения последней полной индексации. `None` означает исключения по умолчанию.
    exclude: Option<Vec<String>>,
    files: HashMap<String, (i64, u64)>,
}

/// Правила отбора файлов, общие для полной индексации и точечного обновления.
struct Filter<'a> {
    opts: &'a ContentOptions,
    text: HashSet<&'a str>,
    docs: HashSet<&'a str>,
    images: HashSet<&'a str>,
    roots: Vec<String>,
    own_dirs: Vec<String>,
}

impl<'a> Filter<'a> {
    fn new(opts: &'a ContentOptions, own_dirs: Vec<String>) -> Self {
        let set = |v: &'a [String]| v.iter().map(String::as_str).collect();
        Self {
            opts,
            text: set(&opts.extensions),
            docs: set(&opts.doc_extensions),
            images: set(&opts.image_extensions),
            roots: opts
                .roots
                .iter()
                .map(|r| format!("{}\\", r.trim_end_matches('\\')))
                .collect(),
            own_dirs,
        }
    }

    /// Формат по расширению пути в нижнем регистре.
    fn format_of(&self, key: &str) -> Option<Format> {
        let name = key.rsplit('\\').next().unwrap_or("");
        let (_, ext) = name.rsplit_once('.')?;
        if self.text.contains(ext) {
            Some(Format::Text)
        } else if self.docs.contains(ext) {
            Some(if ext == "pdf" {
                Format::Pdf
            } else {
                Format::Office
            })
        } else if self.opts.ocr_dir.is_some() && self.images.contains(ext) {
            Some(Format::Image)
        } else {
            None
        }
    }

    /// `key` это путь файла в нижнем регистре.
    fn accepts(&self, key: &str, size: u64) -> bool {
        if size == 0 || self.own_dirs.iter().any(|d| key.starts_with(d.as_str())) {
            return false;
        }
        let size_ok = match self.format_of(key) {
            Some(Format::Text) => size <= self.opts.max_size,
            Some(Format::Image) => {
                size >= self.opts.min_image_size && size <= self.opts.max_doc_size
            }
            Some(_) => size <= self.opts.max_doc_size,
            None => false,
        };
        size_ok
            && (self.roots.is_empty() || self.roots.iter().any(|r| key.starts_with(r)))
            && !self.opts.exclude.iter().any(|x| key.contains(x.as_str()))
    }

    fn limit(&self, format: Format) -> u64 {
        if format == Format::Text {
            self.opts.max_size
        } else {
            self.opts.max_doc_size
        }
    }
}

/// Префиксы пути каталога индекса в нижнем регистре: абсолютный путь как задан и
/// канонический. Нужны обе формы: путь может быть записан короткими именами 8.3
/// (`C:\Users\RUNNER~1\...`), а канонический путь всегда длинный.
pub(crate) fn own_dirs(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for path in [std::path::absolute(dir).ok(), fs::canonicalize(dir).ok()]
        .into_iter()
        .flatten()
    {
        let lower = crate::update::normalize(&path.to_string_lossy()).to_lowercase();
        let prefix = format!("{}\\", lower.trim_end_matches('\\'));
        if !out.contains(&prefix) {
            out.push(prefix);
        }
    }
    out
}

/// Файлы индекса имен, подходящие под правила `opts`, с их форматом. Изображения
/// не возвращаются, если у `opts` не задан `ocr_dir`.
pub(crate) fn select_files(
    names: &Index,
    opts: &ContentOptions,
    own_dirs: &[String],
) -> Vec<(String, Hit, Format)> {
    let filter = Filter::new(opts, own_dirs.to_vec());
    names
        .files_under(&opts.roots)
        .into_iter()
        .map(|h| (h.path.to_lowercase(), h))
        .filter(|(key, h)| filter.accepts(key, h.size))
        .filter_map(|(key, h)| filter.format_of(&key).map(|f| (key, h, f)))
        .collect()
}

/// Предел размера файла в байтах для извлечения текста данного формата.
pub(crate) fn size_limit(opts: &ContentOptions, format: Format) -> u64 {
    if format == Format::Text {
        opts.max_size
    } else {
        opts.max_doc_size
    }
}

/// Полнотекстовый индекс содержимого файлов. Тело файла в индексе не хранится:
/// фрагменты строятся повторным чтением файла только для найденных документов.
/// Исключение составляют изображения, их распознанный текст хранится в индексе.
pub struct ContentIndex {
    dir: PathBuf,
    index: TantivyIndex,
    reader: IndexReader,
    key: Field,
    path: Field,
    body: Field,
    ocr_text: Field,
    size: Field,
    mtime: Field,
    saved: Mutex<Saved>,
    ocr: Mutex<Option<OcrService>>,
}

impl ContentIndex {
    pub fn open(dir: &Path) -> Result<Self, ContentError> {
        fs::create_dir_all(dir)?;
        let mut schema = Schema::builder();
        let key = schema.add_text_field("key", STRING);
        let path = schema.add_text_field("path", STORED);
        let body = schema.add_text_field("body", TEXT);
        let ocr_text = schema.add_text_field("ocr_text", STORED);
        let size = schema.add_u64_field("size", FAST);
        let mtime = schema.add_i64_field("mtime", FAST);
        let directory = tantivy::directory::MmapDirectory::open(dir).map_err(tv)?;
        let index = TantivyIndex::open_or_create(directory, schema.build()).map_err(|e| {
            if e.to_string().to_lowercase().contains("schema") {
                ContentError::Tantivy(format!(
                    "схема индекса устарела, удалите каталог {} и постройте индекс заново",
                    dir.display()
                ))
            } else {
                tv(e)
            }
        })?;
        let reader = index.reader().map_err(tv)?;
        let saved = fs::read(dir.join(STATE_FILE))
            .ok()
            .filter(|b| {
                b.len() > 8 && &b[..4] == STATE_MAGIC && b[4..8] == STATE_VERSION.to_le_bytes()
            })
            .and_then(|b| postcard::from_bytes(&b[8..]).ok())
            .unwrap_or_default();
        Ok(Self {
            dir: dir.to_path_buf(),
            index,
            reader,
            key,
            path,
            body,
            ocr_text,
            size,
            mtime,
            saved: Mutex::new(saved),
            ocr: Mutex::new(None),
        })
    }

    /// Область индексации, использованная при последней полной индексации.
    pub fn roots(&self) -> Vec<String> {
        self.saved.lock().unwrap().roots.clone()
    }

    /// Включалось ли распознавание изображений при последней полной индексации.
    pub fn ocr_enabled(&self) -> bool {
        self.saved.lock().unwrap().ocr
    }

    /// Исключения, использованные при последней полной индексации.
    pub fn exclude(&self) -> Option<Vec<String>> {
        self.saved.lock().unwrap().exclude.clone()
    }

    /// Записывает состояние на диск через временный файл.
    pub fn flush_state(&self) -> Result<(), ContentError> {
        let mut bytes = STATE_MAGIC.to_vec();
        bytes.extend_from_slice(&STATE_VERSION.to_le_bytes());
        let bytes = postcard::to_extend(&*self.saved.lock().unwrap(), bytes).map_err(tv)?;
        let tmp = self.dir.join("state.tmp");
        fs::write(&tmp, bytes)?;
        fs::rename(tmp, self.dir.join(STATE_FILE))?;
        Ok(())
    }

    pub fn doc_count(&self) -> u64 {
        self.reader.searcher().num_docs()
    }

    /// Полная сверка с индексом имен: добавляет новые и измененные файлы (по размеру
    /// и времени), удаляет исчезнувшие. Работает порциями, после каждой порции состояние
    /// сохраняется, прерванный запуск можно продолжить.
    pub fn update(
        &self,
        names: &Index,
        opts: &ContentOptions,
    ) -> Result<ContentStats, ContentError> {
        let filter = Filter::new(opts, own_dirs(&self.dir));
        let candidates: Vec<(String, Hit)> = names
            .files_under(&opts.roots)
            .into_iter()
            .map(|h| (h.path.to_lowercase(), h))
            .filter(|(key, h)| filter.accepts(key, h.size))
            .collect();

        let (gone, changed) = {
            let mut saved = self.saved.lock().unwrap();
            saved.roots = opts.roots.clone();
            saved.ocr = opts.ocr_dir.is_some();
            saved.exclude = Some(opts.exclude.clone());
            let current: HashSet<&str> = candidates.iter().map(|(k, _)| k.as_str()).collect();
            let gone: Vec<String> = saved
                .files
                .keys()
                .filter(|k| !current.contains::<str>(k))
                .cloned()
                .collect();
            let changed: Vec<(String, Hit)> = candidates
                .iter()
                .filter(|(k, h)| saved.files.get(k) != Some(&(h.mtime, h.size)))
                .cloned()
                .collect();
            (gone, changed)
        };
        let unchanged = candidates.len() - changed.len();
        let mut stats = self.apply(
            changed,
            gone,
            opts,
            opts.writer_threads.max(1),
            FULL_HEAP,
            true,
        )?;
        stats.unchanged = unchanged;
        self.flush_state()?;
        Ok(stats)
    }

    /// Точечное обновление по списку путей, измененных после последней сверки. Для файла
    /// проверяется, нужно ли его индексировать, для каталога просматривается содержимое по
    /// индексу имен, для исчезнувшего пути удаляется он сам и все, что под ним. Состояние
    /// на диск не пишется, это делает `flush_state`.
    pub fn sync_paths(
        &self,
        names: &Index,
        paths: &[String],
        opts: &ContentOptions,
    ) -> Result<ContentStats, ContentError> {
        let filter = Filter::new(opts, own_dirs(&self.dir));
        let mut changed: HashMap<String, Hit> = HashMap::new();
        let mut dirs = Vec::new();
        let mut missing = Vec::new();
        let mut stale = Vec::new();
        let known = |key: &str| self.saved.lock().unwrap().files.contains_key(key);
        for path in paths {
            let key = path.to_lowercase();
            match fs::symlink_metadata(path) {
                Ok(meta) => {
                    let (is_dir, size, mtime) = meta_fields(&meta);
                    if is_dir {
                        dirs.push(key);
                    } else if filter.accepts(&key, size) {
                        let hit = Hit {
                            path: path.clone(),
                            is_dir: false,
                            size,
                            mtime,
                            score: 0.0,
                        };
                        changed.insert(key, hit);
                    } else if known(&key) {
                        stale.push(key);
                    }
                }
                Err(_) => missing.push(key),
            }
        }
        if !dirs.is_empty() {
            for hit in names.files_under(&dirs) {
                let key = hit.path.to_lowercase();
                if filter.accepts(&key, hit.size) {
                    changed.insert(key, hit);
                }
            }
        }

        let mut gone = stale;
        {
            let saved = self.saved.lock().unwrap();
            gone.extend(
                saved
                    .files
                    .keys()
                    .filter(|k| {
                        missing.iter().any(|m| {
                            *k == m || (k.starts_with(m.as_str()) && k[m.len()..].starts_with('\\'))
                        })
                    })
                    .cloned(),
            );
            changed.retain(|k, h| saved.files.get(k) != Some(&(h.mtime, h.size)));
        }
        if changed.is_empty() && gone.is_empty() {
            return Ok(ContentStats::default());
        }
        self.apply(
            changed.into_iter().collect(),
            gone,
            opts,
            1,
            SYNC_HEAP,
            false,
        )
    }

    fn apply(
        &self,
        changed: Vec<(String, Hit)>,
        gone: Vec<String>,
        opts: &ContentOptions,
        threads: usize,
        heap: usize,
        persist: bool,
    ) -> Result<ContentStats, ContentError> {
        let filter = Filter::new(opts, Vec::new());
        let mut stats = ContentStats {
            deleted: gone.len(),
            ..Default::default()
        };
        let mut writer: IndexWriter<TantivyDocument> = self
            .index
            .writer_with_num_threads(threads, heap)
            .map_err(tv)?;
        {
            let mut saved = self.saved.lock().unwrap();
            for key in &gone {
                writer.delete_term(Term::from_field_text(self.key, key));
                saved.files.remove(key);
            }
        }
        let (images, docs): (Vec<_>, Vec<_>) = changed
            .into_iter()
            .partition(|(k, _)| filter.format_of(k) == Some(Format::Image));

        // Тексты и документы обрабатываются раньше изображений: OCR медленный.
        for chunk in docs.chunks(BATCH) {
            for (key, _) in chunk {
                writer.delete_term(Term::from_field_text(self.key, key));
            }
            let added: Vec<bool> = chunk
                .par_iter()
                .map(|(key, hit)| {
                    let Some(format) = filter.format_of(key) else {
                        return false;
                    };
                    let Some(text) = extract(Path::new(&hit.path), format, filter.limit(format))
                    else {
                        return false;
                    };
                    writer
                        .add_document(self.document(key, hit, &text, false))
                        .is_ok()
                })
                .collect();
            writer.commit().map_err(tv)?;
            self.record(chunk, &added, &mut stats);
            if persist {
                self.flush_state()?;
            }
        }

        if !images.is_empty() {
            let mut ocr = self.ocr.lock().unwrap();
            if ocr.is_none() {
                *ocr = opts
                    .ocr_dir
                    .as_deref()
                    .and_then(|d| OcrService::start(d).ok());
            }
            match ocr.as_mut() {
                Some(service) => {
                    for chunk in images.chunks(IMAGE_BATCH) {
                        for (key, _) in chunk {
                            writer.delete_term(Term::from_field_text(self.key, key));
                        }
                        let added: Vec<bool> = chunk
                            .iter()
                            .map(|(key, hit)| {
                                service.recognize(Path::new(&hit.path)).is_some_and(|text| {
                                    writer
                                        .add_document(self.document(key, hit, &text, true))
                                        .is_ok()
                                })
                            })
                            .collect();
                        writer.commit().map_err(tv)?;
                        self.record(chunk, &added, &mut stats);
                        if persist {
                            self.flush_state()?;
                        }
                    }
                }
                None => stats.skipped += images.len(),
            }
        }
        writer.commit().map_err(tv)?;
        // Слияние сегментов идет в фоне. Ожидание гарантирует, что после возврата
        // индекс больше не пишет на диск и каталог можно копировать или удалять.
        writer.wait_merging_threads().map_err(tv)?;
        self.reader.reload().map_err(tv)?;
        Ok(stats)
    }

    fn document(&self, key: &str, hit: &Hit, text: &str, keep_text: bool) -> TantivyDocument {
        let mut doc = TantivyDocument::default();
        doc.add_text(self.key, key);
        doc.add_text(self.path, &hit.path);
        doc.add_text(self.body, text);
        doc.add_u64(self.size, hit.size);
        doc.add_i64(self.mtime, hit.mtime);
        if keep_text {
            doc.add_text(self.ocr_text, text);
        }
        doc
    }

    fn record(&self, chunk: &[(String, Hit)], added: &[bool], stats: &mut ContentStats) {
        let mut saved = self.saved.lock().unwrap();
        for ((key, hit), ok) in chunk.iter().zip(added) {
            saved.files.insert(key.clone(), (hit.mtime, hit.size));
            if *ok {
                stats.added += 1;
            } else {
                stats.skipped += 1;
            }
        }
    }

    /// Поиск по телу документов (BM25) без построения фрагментов: путь и оценка.
    #[cfg(feature = "semantic")]
    pub(crate) fn search_ranked(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<(String, f32)>, ContentError> {
        let searcher = self.reader.searcher();
        let parser = QueryParser::for_index(&self.index, vec![self.body]);
        let (parsed, _) = parser.parse_query_lenient(query);
        let top = searcher
            .search(&parsed, &TopDocs::with_limit(limit.max(1)).order_by_score())
            .map_err(tv)?;
        let mut out = Vec::with_capacity(top.len());
        for (score, addr) in top {
            let doc: TantivyDocument = searcher.doc(addr).map_err(tv)?;
            if let Some(path) = doc.get_first(self.path).and_then(|v| v.as_str()) {
                out.push((path.to_string(), score));
            }
        }
        Ok(out)
    }

    /// Фрагмент найденного файла для запроса, найденные слова выделены скобками.
    pub fn snippet(&self, query: &str, path: &str) -> Result<Option<String>, ContentError> {
        use tantivy::query::TermQuery;
        use tantivy::schema::IndexRecordOption;
        let searcher = self.reader.searcher();
        let term = Term::from_field_text(self.key, &path.to_lowercase());
        let by_key = TermQuery::new(term, IndexRecordOption::Basic);
        let found = searcher
            .search(&by_key, &TopDocs::with_limit(1).order_by_score())
            .map_err(tv)?;
        let Some((_, addr)) = found.first() else {
            return Ok(None);
        };
        let doc: TantivyDocument = searcher.doc(*addr).map_err(tv)?;
        let parser = QueryParser::for_index(&self.index, vec![self.body]);
        let (parsed, _) = parser.parse_query_lenient(query);
        let mut generator = SnippetGenerator::create(&searcher, &*parsed, self.body).map_err(tv)?;
        generator.set_max_num_chars(200);
        let text = match doc.get_first(self.ocr_text).and_then(|v| v.as_str()) {
            Some(stored) => Some(stored.to_string()),
            None => {
                let defaults = ContentOptions {
                    ocr_dir: Some(PathBuf::new()),
                    ..ContentOptions::default()
                };
                Filter::new(&defaults, Vec::new())
                    .format_of(&path.to_lowercase())
                    .and_then(|f| extract(Path::new(path), f, u64::MAX >> 1))
            }
        };
        Ok(text.map(|t| render(&generator.snippet(&t))))
    }

    /// Запрос с ограничениями по быстрым полям размера и времени.
    fn with_filter(&self, text: Box<dyn Query>, filter: &ContentFilter) -> Box<dyn Query> {
        if filter.is_empty() {
            return text;
        }
        let bound = |v: Option<u64>, inclusive: bool| match v {
            Some(v) if inclusive => Bound::Included(Term::from_field_u64(self.size, v)),
            Some(v) => Bound::Excluded(Term::from_field_u64(self.size, v)),
            None => Bound::Unbounded,
        };
        let time = |v: Option<i64>| match v {
            Some(v) => Bound::Included(Term::from_field_i64(self.mtime, v)),
            None => Bound::Unbounded,
        };
        let mut parts: Vec<(Occur, Box<dyn Query>)> = vec![(Occur::Must, text)];
        if filter.min_size.is_some() || filter.max_size.is_some() {
            let range = RangeQuery::new(bound(filter.min_size, true), bound(filter.max_size, true));
            parts.push((Occur::Must, Box::new(range)));
        }
        if filter.modified_after.is_some() || filter.modified_before.is_some() {
            let range = RangeQuery::new(time(filter.modified_after), time(filter.modified_before));
            parts.push((Occur::Must, Box::new(range)));
        }
        Box::new(BooleanQuery::new(parts))
    }

    /// Поиск по телу документов (BM25). Возвращает путь, оценку и фрагмент.
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<ContentHit>, ContentError> {
        self.search_filtered(query, limit, &ContentFilter::default())
    }

    /// Поиск по телу документов (BM25) с ограничениями по размеру и времени изменения.
    pub fn search_filtered(
        &self,
        query: &str,
        limit: usize,
        filter: &ContentFilter,
    ) -> Result<Vec<ContentHit>, ContentError> {
        let searcher = self.reader.searcher();
        let parser = QueryParser::for_index(&self.index, vec![self.body]);
        // Мягкий разбор: запрос на естественном языке не должен падать из-за знаков препинания.
        let (parsed, _) = parser.parse_query_lenient(query);
        let full = self.with_filter(parsed.box_clone(), filter);
        let top = searcher
            .search(&full, &TopDocs::with_limit(limit.max(1)).order_by_score())
            .map_err(tv)?;
        let mut generator = SnippetGenerator::create(&searcher, &*parsed, self.body).map_err(tv)?;
        generator.set_max_num_chars(200);
        let defaults = ContentOptions {
            ocr_dir: Some(PathBuf::new()),
            ..ContentOptions::default()
        };
        let filter = Filter::new(&defaults, Vec::new());
        let mut hits = Vec::with_capacity(top.len());
        for (score, addr) in top {
            let doc: TantivyDocument = searcher.doc(addr).map_err(tv)?;
            let Some(path) = doc.get_first(self.path).and_then(|v| v.as_str()) else {
                continue;
            };
            let text = match doc.get_first(self.ocr_text).and_then(|v| v.as_str()) {
                Some(stored) => Some(stored.to_string()),
                None => filter
                    .format_of(&path.to_lowercase())
                    .and_then(|f| extract(Path::new(path), f, u64::MAX >> 1)),
            };
            let snippet = text
                .map(|t| render(&generator.snippet(&t)))
                .unwrap_or_default();
            hits.push(ContentHit {
                path: path.to_string(),
                score,
                snippet,
            });
        }
        Ok(hits)
    }
}

fn render(snippet: &tantivy::snippet::Snippet) -> String {
    let text = snippet.fragment();
    let mut out = String::with_capacity(text.len() + 8);
    let mut pos = 0;
    for r in snippet.highlighted() {
        out.push_str(&text[pos..r.start]);
        out.push('[');
        out.push_str(&text[r.clone()]);
        out.push(']');
        pos = r.end;
    }
    out.push_str(&text[pos..]);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}
