use std::fs::File;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use memmap2::Mmap;
use rayon::prelude::*;
use regex::bytes::RegexBuilder;

use crate::content::{select_files, size_limit};
use crate::extract::{extract, Format};
use crate::{ContentOptions, Index};

/// Параметры поиска по содержимому без индекса.
#[derive(Clone, Debug)]
pub struct GrepOptions {
    /// Шаблон является регулярным выражением, иначе это буквальная подстрока.
    pub regex: bool,
    pub ignore_case: bool,
    /// Максимум совпадений в ответе.
    pub limit: usize,
    /// Максимум совпадающих строк из одного файла.
    pub per_file: usize,
    /// Какие файлы просматривать: корни, исключения, расширения, пределы размера.
    pub content: ContentOptions,
}

impl Default for GrepOptions {
    fn default() -> Self {
        Self {
            regex: false,
            ignore_case: true,
            limit: 200,
            per_file: 20,
            content: ContentOptions {
                // Текстовые файлы читаются через memmap, поэтому предел размера высокий.
                max_size: 256 * 1024 * 1024,
                ocr_dir: None,
                ..ContentOptions::default()
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrepHit {
    pub path: String,
    /// Номер строки с единицы.
    pub line: usize,
    pub text: String,
}

/// Поиск по содержимому файлов из индекса имен без индекса содержимого. Текстовые
/// файлы отображаются в память и просматриваются без копирования, документы
/// (PDF, Office) предварительно переводятся в текст. Файлы обрабатываются параллельно,
/// поиск прекращается по достижении лимита.
pub fn grep(names: &Index, pattern: &str, opts: &GrepOptions) -> Result<Vec<GrepHit>, String> {
    if pattern.is_empty() {
        return Ok(Vec::new());
    }
    let source = if opts.regex {
        pattern.to_string()
    } else {
        regex::escape(pattern)
    };
    let re = RegexBuilder::new(&source)
        .case_insensitive(opts.ignore_case)
        .build()
        .map_err(|e| e.to_string())?;
    let files = select_files(names, &opts.content, &[]);
    let found = AtomicUsize::new(0);
    let limit = opts.limit.max(1);

    let per_file: Vec<Vec<GrepHit>> = files
        .par_iter()
        .map(|(_, hit, format)| {
            if found.load(Ordering::Relaxed) >= limit {
                return Vec::new();
            }
            let path = Path::new(&hit.path);
            let hits = match format {
                Format::Text => scan_mapped(path, &re, &hit.path, opts.per_file),
                _ => extract(path, *format, size_limit(&opts.content, *format))
                    .map(|text| scan(text.as_bytes(), &re, &hit.path, opts.per_file, false))
                    .unwrap_or_default(),
            };
            found.fetch_add(hits.len(), Ordering::Relaxed);
            hits
        })
        .collect();
    let mut all: Vec<GrepHit> = per_file.into_iter().flatten().collect();
    all.truncate(limit);
    Ok(all)
}

fn scan_mapped(
    path: &Path,
    re: &regex::bytes::Regex,
    shown: &str,
    per_file: usize,
) -> Vec<GrepHit> {
    let Ok(file) = File::open(path) else {
        return Vec::new();
    };
    // Файл отображается только на чтение. Windows не позволяет усечь отображенный файл,
    // поэтому изменение размера во время поиска не приводит к доступу за границу.
    let Ok(map) = (unsafe { Mmap::map(&file) }) else {
        return Vec::new();
    };
    scan(&map, re, shown, per_file, true)
}

fn scan(
    bytes: &[u8],
    re: &regex::bytes::Regex,
    path: &str,
    per_file: usize,
    check_binary: bool,
) -> Vec<GrepHit> {
    if check_binary && bytes[..bytes.len().min(8192)].contains(&0) {
        return Vec::new();
    }
    let mut hits = Vec::new();
    let mut counted_to = 0usize;
    let mut line_no = 1usize;
    let mut last_line_end = 0usize;
    for m in re.find_iter(bytes) {
        if m.start() < last_line_end {
            continue;
        }
        line_no += memchr::memchr_iter(b'\n', &bytes[counted_to..m.start()]).count();
        counted_to = m.start();
        let start = memchr::memrchr(b'\n', &bytes[..m.start()]).map_or(0, |i| i + 1);
        let end = memchr::memchr(b'\n', &bytes[m.start()..]).map_or(bytes.len(), |i| m.start() + i);
        last_line_end = end;
        let line = String::from_utf8_lossy(&bytes[start..end]);
        let text: String = line.trim().chars().take(240).collect();
        hits.push(GrepHit {
            path: path.to_string(),
            line: line_no,
            text,
        });
        if hits.len() >= per_file {
            break;
        }
    }
    hits
}
