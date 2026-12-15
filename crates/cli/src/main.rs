use std::path::{Path, PathBuf};
use std::time::Instant;

use clap::{Parser, Subcommand, ValueEnum};
use std::sync::atomic::{AtomicBool, Ordering};

use simplesearcher::{
    build_index, grep, hybrid_search, ocr, ContentFilter, ContentIndex, ContentOptions,
    FastEmbedder, FsWatcher, GrepOptions, Index, Kind, Query, Scope, SemanticIndex, Source,
    Watcher,
};

static GPU: AtomicBool = AtomicBool::new(false);
static SEEKSTORM: AtomicBool = AtomicBool::new(false);
static QDRANT: std::sync::OnceLock<Option<(String, String)>> = std::sync::OnceLock::new();

/// Семантический индекс: встроенный или на сервере Qdrant, если задан `--qdrant`.
fn semantic_index() -> Result<SemanticIndex, String> {
    match QDRANT.get().cloned().flatten() {
        Some((url, collection)) => SemanticIndex::open_qdrant(
            &semantic_dir(),
            &url,
            &collection,
            std::env::var("QDRANT_API_KEY").ok(),
        ),
        None if SEEKSTORM.load(Ordering::Relaxed) => SemanticIndex::open_seekstorm(&semantic_dir()),
        None => SemanticIndex::open(&semantic_dir()),
    }
}

fn embedder() -> Result<FastEmbedder, String> {
    FastEmbedder::with_gpu(&models_dir(), GPU.load(Ordering::Relaxed))
}

/// Дата `ГГГГ-ММ-ДД` в секунды Unix (полночь UTC).
fn parse_date(text: &str) -> Result<i64, String> {
    let bad = || format!("неверная дата {text}, нужен формат ГГГГ-ММ-ДД");
    let mut parts = text.split('-');
    let y: i64 = parts.next().and_then(|v| v.parse().ok()).ok_or_else(bad)?;
    let m: i64 = parts.next().and_then(|v| v.parse().ok()).ok_or_else(bad)?;
    let d: i64 = parts.next().and_then(|v| v.parse().ok()).ok_or_else(bad)?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return Err(bad());
    }
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Ok((era * 146_097 + doe - 719_468) * 86_400)
}

#[derive(Parser)]
#[command(name = "ss", about = "Быстрый поиск файлов по именам")]
struct Cli {
    /// Файл индекса (по умолчанию %LOCALAPPDATA%\SimpleSearcher\index.bin)
    #[arg(long, global = true)]
    index: Option<PathBuf>,
    /// Каталог полнотекстового индекса (по умолчанию %LOCALAPPDATA%\SimpleSearcher\content)
    #[arg(long, global = true)]
    content_dir: Option<PathBuf>,
    /// Не снижать приоритет и число потоков при индексации
    #[arg(long, global = true)]
    fast: bool,
    /// Считать эмбеддинги на видеокарте (нужна сборка с --features directml)
    #[arg(long, global = true)]
    gpu: bool,
    /// Хранить векторы на сервере Qdrant, например http://127.0.0.1:6333 (ключ в QDRANT_API_KEY)
    #[arg(long, global = true)]
    qdrant: Option<String>,
    /// Хранить векторы во встроенном движке SeekStorm
    #[arg(long, global = true, conflicts_with = "qdrant")]
    seekstorm: bool,
    /// Имя коллекции Qdrant
    #[arg(long, global = true, default_value = "simplesearcher")]
    qdrant_collection: String,
    /// Читать каталоги через NtQueryDirectoryFileEx вместо std::fs (результат тот же)
    #[arg(long, global = true)]
    nt_walk: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum ContentCmd {
    /// Построить или обновить индекс содержимого по файлам из индекса имен
    Index {
        /// Ограничить каталогами, иначе индексируется все
        roots: Vec<String>,
        /// Распознавать текст на изображениях (нужен ss ocr setup)
        #[arg(long)]
        ocr: bool,
        /// Не применять исключения по умолчанию (AppData, .git, target и другие)
        #[arg(long)]
        all: bool,
    },
    /// Поиск по содержимому
    Search {
        query: String,
        #[arg(short = 'n', long, default_value_t = 20)]
        limit: usize,
        /// Минимальный размер файла, байт
        #[arg(long)]
        min_size: Option<u64>,
        /// Максимальный размер файла, байт
        #[arg(long)]
        max_size: Option<u64>,
        /// Изменен не раньше даты ГГГГ-ММ-ДД
        #[arg(long)]
        after: Option<String>,
        /// Изменен не позже даты ГГГГ-ММ-ДД (включительно)
        #[arg(long)]
        before: Option<String>,
    },
}

#[derive(Subcommand)]
enum SemanticCmd {
    /// Построить или обновить семантический индекс (модель скачивается при первом запуске)
    Index {
        /// Ограничить каталогами, иначе используется область индекса содержимого
        roots: Vec<String>,
    },
    /// Поиск по смыслу
    Search {
        query: String,
        #[arg(short = 'n', long, default_value_t = 10)]
        limit: usize,
    },
}

#[derive(Subcommand)]
enum OcrCmd {
    /// Скопировать файлы OneOCR из Snipping Tool и помощника в каталог OCR
    Setup,
    /// Распознать текст на изображении
    Test { image: PathBuf },
}

#[derive(Subcommand)]
enum Cmd {
    /// Семантический поиск (по смыслу, а не по словам)
    Semantic {
        #[command(subcommand)]
        cmd: SemanticCmd,
    },
    /// Гибридный поиск: слова (BM25) и смысл вместе
    Find {
        query: String,
        #[arg(short = 'n', long, default_value_t = 10)]
        limit: usize,
    },
    /// Поиск по содержимому без индекса (memmap и SIMD), по файлам из индекса имен
    Grep {
        pattern: String,
        /// Ограничить каталогами, можно повторять
        #[arg(long = "root")]
        roots: Vec<String>,
        /// Шаблон является регулярным выражением
        #[arg(short = 'e', long)]
        regex: bool,
        /// Учитывать регистр
        #[arg(short = 's', long)]
        case_sensitive: bool,
        /// Не применять исключения по умолчанию (AppData, .git, target и другие)
        #[arg(long)]
        all: bool,
        #[arg(short = 'n', long, default_value_t = 100)]
        limit: usize,
    },
    /// Замер задержки поиска по именам на сохраненном индексе
    /// Запрос к запущенному Everything через его SDK (нужна Everything64.dll)
    Everything {
        /// Запрос на языке Everything
        query: String,
        #[arg(short = 'n', long, default_value_t = 50)]
        limit: usize,
    },
    Bench {
        /// Число прогонов каждого запроса
        #[arg(long, default_value_t = 50)]
        runs: usize,
        /// Запросы, по умолчанию набор типовых
        queries: Vec<String>,
    },
    /// Настройка и проверка OCR
    Ocr {
        #[command(subcommand)]
        cmd: OcrCmd,
    },
    /// Построить индекс по корням (диск целиком или каталоги)
    Index {
        #[arg(required = true)]
        roots: Vec<PathBuf>,
        #[arg(long, value_enum, default_value = "auto")]
        source: SourceArg,
    },
    /// Полнотекстовый поиск по содержимому файлов
    Content {
        #[command(subcommand)]
        cmd: ContentCmd,
    },
    /// Применить к индексу изменения журнала USN с момента последнего сохранения
    Update {
        /// Обновить также индекс содержимого
        #[arg(long)]
        content: bool,
    },
    /// Следить за журналом USN и держать сохраненный индекс актуальным
    Watch {
        /// Пауза между опросами журнала, мс
        #[arg(long, default_value_t = 500)]
        interval_ms: u64,
        /// Обновлять также индекс содержимого
        #[arg(long)]
        content: bool,
        /// Обновлять также семантический индекс (раз в минуту при изменениях)
        #[arg(long)]
        semantic: bool,
        /// Дополнительно следить за каталогом через уведомления файловой системы
        /// (для томов без NTFS и сетевых путей), можно повторять
        #[arg(long = "dir")]
        dirs: Vec<PathBuf>,
    },
    /// Найти файлы: все слова запроса должны входить в имя
    Search {
        query: String,
        #[arg(short = 'n', long, default_value_t = 50)]
        limit: usize,
        /// Искать также по пути каталога
        #[arg(short, long)]
        path: bool,
        /// Только файлы
        #[arg(short, long, conflicts_with = "dirs")]
        files: bool,
        /// Только каталоги
        #[arg(short, long)]
        dirs: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum SourceArg {
    Auto,
    Walk,
    Mft,
}

fn data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("SimpleSearcher")
}

fn semantic_dir() -> PathBuf {
    data_dir().join("semantic")
}

fn models_dir() -> PathBuf {
    data_dir().join("models")
}

fn ocr_dir() -> PathBuf {
    data_dir().join("ocr")
}

fn index_path(arg: Option<PathBuf>) -> PathBuf {
    arg.unwrap_or_else(|| data_dir().join("index.bin"))
}

fn run_content(
    cmd: ContentCmd,
    index_file: &Path,
    dir: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let content = ContentIndex::open(dir)?;
    match cmd {
        ContentCmd::Index { roots, ocr, all } => {
            let names = Index::load(index_file)?;
            let opts = ContentOptions {
                ocr_dir: ocr.then(ocr_dir),
                exclude: if all {
                    Vec::new()
                } else {
                    ContentOptions::default().exclude
                },
                roots: roots
                    .iter()
                    .map(|r| {
                        r.trim_end_matches(['\\', '/'])
                            .replace('/', "\\")
                            .to_lowercase()
                    })
                    .collect(),
                ..ContentOptions::default()
            };
            let t = Instant::now();
            let s = content.update(&names, &opts)?;
            println!(
                "добавлено {}, пропущено {}, удалено {}, без изменений {}, документов {}, за {:.2?}",
                s.added,
                s.skipped,
                s.deleted,
                s.unchanged,
                content.doc_count(),
                t.elapsed()
            );
        }
        ContentCmd::Search {
            query,
            limit,
            min_size,
            max_size,
            after,
            before,
        } => {
            let filter = ContentFilter {
                min_size,
                max_size,
                modified_after: after.as_deref().map(parse_date).transpose()?,
                modified_before: before
                    .as_deref()
                    .map(parse_date)
                    .transpose()?
                    .map(|t| t + 86_399),
            };
            let t = Instant::now();
            let hits = content.search_filtered(&query, limit, &filter)?;
            let elapsed = t.elapsed();
            for h in &hits {
                println!("{}\n    {}", h.path, h.snippet);
            }
            eprintln!("{} результатов, {elapsed:.2?}", hits.len());
        }
    }
    Ok(())
}

fn run_semantic(
    cmd: Cmd,
    index_file: &Path,
    content_dir: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let sem = semantic_index()?;
    match cmd {
        Cmd::Semantic {
            cmd: SemanticCmd::Index { roots },
        } => {
            let names = Index::load(index_file)?;
            let saved = saved_options(&ContentIndex::open(content_dir)?);
            let opts = if roots.is_empty() {
                saved
            } else {
                ContentOptions {
                    roots: roots
                        .iter()
                        .map(|r| {
                            r.trim_end_matches(['\\', '/'])
                                .replace('/', "\\")
                                .to_lowercase()
                        })
                        .collect(),
                    ..saved
                }
            };
            let t = Instant::now();
            let mut embedder = embedder()?;
            println!("модель загружена за {:.2?}", t.elapsed());
            let t = Instant::now();
            let s = sem.update(&names, &opts, &mut embedder)?;
            println!(
                "файлов {}, фрагментов {}, пропущено {}, удалено {}, без изменений {}, за {:.2?}",
                s.indexed,
                s.chunks,
                s.skipped,
                s.deleted,
                s.unchanged,
                t.elapsed()
            );
        }
        Cmd::Semantic {
            cmd: SemanticCmd::Search { query, limit },
        } => {
            let mut embedder = embedder()?;
            let t = Instant::now();
            let hits = sem.search(&mut embedder, &query, limit)?;
            let elapsed = t.elapsed();
            for h in &hits {
                println!(
                    "{:.3}  {}
    {}",
                    h.score, h.path, h.snippet
                );
            }
            eprintln!("{} результатов, {elapsed:.2?}", hits.len());
        }
        Cmd::Find { query, limit } => {
            let content = ContentIndex::open(content_dir)?;
            let mut embedder = embedder()?;
            let t = Instant::now();
            let hits = hybrid_search(&content, &sem, &mut embedder, &query, limit)?;
            let elapsed = t.elapsed();
            for h in &hits {
                let src = match (h.in_text, h.in_semantic) {
                    (true, true) => "слова+смысл",
                    (true, false) => "слова",
                    _ => "смысл",
                };
                println!(
                    "{:.4}  [{src}]  {}
    {}",
                    h.score, h.path, h.snippet
                );
            }
            eprintln!("{} результатов, {elapsed:.2?}", hits.len());
        }
        _ => unreachable!(),
    }
    Ok(())
}

fn open_watchers(index: &Index) -> Vec<(char, Watcher)> {
    index
        .journals()
        .iter()
        .filter_map(|j| match Watcher::open(index, j.letter) {
            Ok(w) => Some((j.letter, w)),
            Err(e) => {
                eprintln!("{}: {e}, нужна полная индексация", j.letter);
                None
            }
        })
        .collect()
}

fn save(index: &mut Index, path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    if index.is_sparse() {
        index.compact();
    }
    index.save(path)?;
    Ok(())
}

fn main() {
    let cli = Cli::parse();
    GPU.store(cli.gpu, Ordering::Relaxed);
    SEEKSTORM.store(cli.seekstorm, Ordering::Relaxed);
    let _ = QDRANT.set(
        cli.qdrant
            .clone()
            .map(|u| (u, cli.qdrant_collection.clone())),
    );
    if cli.nt_walk {
        simplesearcher::set_native_walk(true);
    }
    let path = index_path(cli.index);
    let content_dir = cli
        .content_dir
        .unwrap_or_else(|| data_dir().join("content"));
    let heavy = matches!(
        cli.cmd,
        Cmd::Index { .. }
            | Cmd::Content {
                cmd: ContentCmd::Index { .. }
            }
    );
    if heavy && !cli.fast {
        let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
        simplesearcher::background((cores / 2).max(1));
    }
    let result = match cli.cmd {
        Cmd::Content { cmd } => run_content(cmd, &path, &content_dir),
        cmd @ (Cmd::Semantic { .. } | Cmd::Find { .. }) => run_semantic(cmd, &path, &content_dir),
        other => run(other, &path, &content_dir),
    };
    if let Err(e) = result {
        eprintln!("ошибка: {e}");
        std::process::exit(1);
    }
}

/// Параметры индексации содержимого, сохраненные последним `content index`:
/// корни, исключения и признак OCR.
fn saved_options(ci: &ContentIndex) -> ContentOptions {
    let defaults = ContentOptions::default();
    ContentOptions {
        roots: ci.roots(),
        ocr_dir: ci.ocr_enabled().then(ocr_dir),
        exclude: ci.exclude().unwrap_or_else(|| defaults.exclude.clone()),
        ..defaults
    }
}

fn sync_content(
    ci: &ContentIndex,
    names: &Index,
    paths: &[String],
) -> Result<(), Box<dyn std::error::Error>> {
    let s = ci.sync_paths(names, paths, &saved_options(ci))?;
    if s.added + s.skipped + s.deleted > 0 {
        println!(
            "содержимое: добавлено {}, пропущено {}, удалено {}",
            s.added, s.skipped, s.deleted
        );
    }
    Ok(())
}

fn run(cmd: Cmd, path: &Path, content_dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    match cmd {
        Cmd::Index { roots, source } => {
            let source = match source {
                SourceArg::Auto => Source::Auto,
                SourceArg::Walk => Source::Walk,
                SourceArg::Mft => Source::Mft,
            };
            let t = Instant::now();
            let (index, reports) = build_index(&roots, source);
            for r in &reports {
                let how = if r.used_mft { "MFT" } else { "обход" };
                println!("{}: {} записей ({how})", r.root, r.entries);
                if let Some(note) = &r.note {
                    eprintln!("  {note}");
                }
            }
            println!("построено за {:.2?}", t.elapsed());
            index.save(path)?;
            println!("сохранено: {}", path.display());
        }
        Cmd::Grep {
            pattern,
            roots,
            regex,
            case_sensitive,
            all,
            limit,
        } => {
            let index = Index::load(path)?;
            let mut opts = GrepOptions {
                regex,
                ignore_case: !case_sensitive,
                limit,
                ..GrepOptions::default()
            };
            opts.content.roots = roots
                .iter()
                .map(|r| {
                    r.trim_end_matches(['\\', '/'])
                        .replace('/', "\\")
                        .to_lowercase()
                })
                .collect();
            if all {
                opts.content.exclude.clear();
            }
            let t = Instant::now();
            let hits = grep(&index, &pattern, &opts)?;
            let elapsed = t.elapsed();
            for h in &hits {
                println!("{}:{}: {}", h.path, h.line, h.text);
            }
            eprintln!("{} совпадений, {elapsed:.2?}", hits.len());
        }
        Cmd::Everything { query, limit } => {
            let everything = simplesearcher::Everything::connect()?;
            let t = Instant::now();
            let hits = everything.search(&query, limit)?;
            let elapsed = t.elapsed();
            for h in &hits {
                println!("{}{}", h.path, if h.is_dir { "\\" } else { "" });
            }
            eprintln!("{} результатов, {elapsed:.2?}", hits.len());
        }
        Cmd::Bench { runs, queries } => {
            let index = Index::load(path)?;
            let queries = if queries.is_empty() {
                ["a", "readme", "cargo toml", "config json", ".rs"]
                    .map(String::from)
                    .to_vec()
            } else {
                queries
            };
            println!("записей: {}", index.len());
            for text in &queries {
                let q = Query::new(text);
                let mut times: Vec<std::time::Duration> = (0..runs.max(1))
                    .map(|_| {
                        let t = Instant::now();
                        let hits = index.search(&q);
                        std::hint::black_box(hits);
                        t.elapsed()
                    })
                    .collect();
                times.sort();
                let hits = index.search(&q).len();
                println!(
                    "{text:<14} результатов {hits:<6} мин {:.2?}  медиана {:.2?}  p95 {:.2?}",
                    times[0],
                    times[times.len() / 2],
                    times[(times.len() * 95 / 100).min(times.len() - 1)]
                );
            }
        }
        Cmd::Content { .. } | Cmd::Semantic { .. } | Cmd::Find { .. } => {
            unreachable!("обрабатывается отдельно")
        }
        Cmd::Ocr { cmd } => match cmd {
            OcrCmd::Setup => {
                let helper = std::env::current_exe()?.with_file_name("ss-ocr.exe");
                let dir = ocr_dir();
                ocr::setup(&dir, &helper)?;
                println!("OCR готов: {}", dir.display());
            }
            OcrCmd::Test { image } => {
                let mut service = ocr::OcrService::start(&ocr_dir())?;
                match service.recognize(&image) {
                    Some(text) => println!("{text}"),
                    None => eprintln!("текст не найден"),
                }
            }
        },
        Cmd::Update { content } => {
            let mut index = Index::load(path)?;
            let mut watchers = open_watchers(&index);
            if watchers.is_empty() {
                return Err(
                    "нет томов с позицией журнала, выполните ss index <диск>:\\ от администратора"
                        .into(),
                );
            }
            let t = Instant::now();
            let mut changed = Vec::new();
            for (letter, w) in &mut watchers {
                match w.poll(&mut index) {
                    Ok(s) => {
                        println!("{letter}: записей журнала {}, путей {}", s.records, s.paths);
                        changed.extend(s.changed);
                    }
                    Err(e) => eprintln!("{letter}: {e}, нужна полная индексация"),
                }
            }
            save(&mut index, path)?;
            if content {
                let ci = ContentIndex::open(content_dir)?;
                sync_content(&ci, &index, &changed)?;
                ci.flush_state()?;
            }
            println!(
                "готово за {:.2?}, записей в индексе {}",
                t.elapsed(),
                index.len()
            );
        }
        Cmd::Watch {
            interval_ms,
            content,
            semantic,
            dirs,
        } => {
            let mut index = Index::load(path)?;
            let mut watchers = open_watchers(&index);
            let mut fs_watcher = if dirs.is_empty() {
                None
            } else {
                Some(FsWatcher::new(&dirs)?)
            };
            if watchers.is_empty() && fs_watcher.is_none() {
                return Err("нет томов с позицией журнала, выполните ss index <диск>:\\ от администратора, или укажите --dir".into());
            }
            let content = if content {
                Some(ContentIndex::open(content_dir)?)
            } else {
                None
            };
            println!(
                "слежение: томов USN {}, каталогов {}, Ctrl+C для выхода",
                watchers.len(),
                dirs.len()
            );
            let mut semantic = if semantic {
                let opts = saved_options(&ContentIndex::open(content_dir)?);
                Some((semantic_index()?, embedder()?, opts))
            } else {
                None
            };
            let mut unsaved = false;
            let mut sem_dirty = false;
            let mut last_save = Instant::now();
            let mut last_sem = Instant::now();
            let mut pending: Vec<String> = Vec::new();
            let mut last_sync = Instant::now();
            loop {
                let mut failed = Vec::new();
                for (letter, w) in &mut watchers {
                    match w.poll(&mut index) {
                        Ok(s) if s.paths > 0 => {
                            unsaved = true;
                            println!(
                                "{letter}: путей {}, записей в индексе {}",
                                s.paths,
                                index.len()
                            );
                            pending.extend(s.changed);
                        }
                        Ok(_) => {}
                        Err(e) => {
                            eprintln!("{letter}: {e}, нужна полная индексация");
                            failed.push(*letter);
                        }
                    }
                }
                watchers.retain(|(l, _)| !failed.contains(l));
                if let Some(fw) = &mut fs_watcher {
                    let s = fw.poll(&mut index);
                    if s.paths > 0 {
                        unsaved = true;
                        println!(
                            "каталоги: путей {}, записей в индексе {}",
                            s.paths,
                            index.len()
                        );
                        pending.extend(s.changed);
                    }
                }
                if watchers.is_empty() && fs_watcher.is_none() {
                    return Err("не осталось томов для слежения".into());
                }
                sem_dirty |= !pending.is_empty();
                match &content {
                    Some(ci) if !pending.is_empty() && last_sync.elapsed().as_secs() >= 5 => {
                        pending.sort_unstable();
                        pending.dedup();
                        sync_content(ci, &index, &pending)?;
                        pending.clear();
                        last_sync = Instant::now();
                    }
                    None => pending.clear(),
                    _ => {}
                }
                if let Some((si, embedder, opts)) = &mut semantic {
                    if sem_dirty && last_sem.elapsed().as_secs() >= 60 {
                        let s = si.update(&index, opts, embedder)?;
                        if s.indexed + s.deleted > 0 {
                            println!("смысл: файлов {}, удалено {}", s.indexed, s.deleted);
                        }
                        sem_dirty = false;
                        last_sem = Instant::now();
                    }
                }
                if unsaved && last_save.elapsed().as_secs() >= 10 {
                    save(&mut index, path)?;
                    if let Some(ci) = &content {
                        ci.flush_state()?;
                    }
                    unsaved = false;
                    last_save = Instant::now();
                }
                std::thread::sleep(std::time::Duration::from_millis(interval_ms));
            }
        }
        Cmd::Search {
            query,
            limit,
            path: in_path,
            files,
            dirs,
        } => {
            let t = Instant::now();
            let index = Index::load(path)?;
            let loaded = t.elapsed();
            let mut q = Query::new(&query);
            q.limit = limit;
            if in_path {
                q.scope = Scope::Path;
            }
            q.kind = match (files, dirs) {
                (true, _) => Kind::Files,
                (_, true) => Kind::Dirs,
                _ => Kind::Any,
            };
            let t = Instant::now();
            let hits = index.search(&q);
            let searched = t.elapsed();
            for h in &hits {
                println!("{}{}", h.path, if h.is_dir { "\\" } else { "" });
            }
            eprintln!(
                "{} результатов из {} записей, поиск {searched:.2?}, загрузка {loaded:.2?}",
                hits.len(),
                index.len()
            );
        }
    }
    Ok(())
}
