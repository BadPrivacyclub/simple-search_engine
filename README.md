# simplesearcher

Fast file search engine for Windows, written in Rust.

- **Name search** over millions of files in milliseconds. The index is built from the NTFS
  Master File Table (about 4 million entries in 45 seconds on a typical system drive) or by
  walking directories, and is kept current from the NTFS USN change journal.
- **Full-text search** (Tantivy, BM25) over plain text, PDF, DOCX/XLSX/PPTX and, optionally,
  text recognized in images.
- **Semantic and hybrid search** with local multilingual embeddings (multilingual-e5-small).
- **Ad hoc content search** without an index (`grep`), memory-mapped and parallel.

The crate targets **Windows only**. Building it for another OS fails with a clear error.

## Features

| Feature     | Default | What it adds |
|-------------|---------|--------------|
| *(core)*    | always  | Name index, MFT scan, directory walk, USN journal and file system watchers, persistence, queries to a running Everything instance |
| `content`   | yes     | Full-text index, PDF and Office text extraction, OCR of images, `grep` |
| `semantic`  | no      | Embeddings (fastembed, ONNX Runtime), built-in vector store, hybrid search |
| `qdrant`    | no      | Vector store on a Qdrant server (also works with Qdrant-compatible servers such as DistX) |
| `seekstorm` | no      | Vector store on the embedded SeekStorm engine (see the linking note below) |
| `directml`  | no      | Run embeddings on the GPU through DirectML |

```toml
[dependencies]
simplesearcher = "0.2"
# or, with semantic search:
simplesearcher = { version = "0.2", features = ["semantic"] }
```

Minimum supported Rust version: 1.91.

## Usage

### Name index

```rust,no_run
use std::path::Path;
use simplesearcher::{build_index, Query, Source};

// Source::Auto reads the MFT of a volume root when running as administrator
// and falls back to a parallel directory walk otherwise.
let (index, reports) = build_index(&["C:\\"], Source::Auto);
for r in &reports {
    println!("{}: {} entries, MFT: {}", r.root, r.entries, r.used_mft);
}

let mut query = Query::new("cargo toml"); // every word must occur in the name
query.limit = 20;
for hit in index.search(&query) {
    println!("{} ({} bytes)", hit.path, hit.size);
}

index.save(Path::new("index.bin")).unwrap();
```

### Keeping the index current

An index built from the MFT stores the USN journal position. `Watcher` applies every change
recorded after that position and checks each affected path against the disk, so the result
does not depend on event order or repetition.

```rust,no_run
use std::path::Path;
use simplesearcher::{Index, Watcher};

let mut index = Index::load(Path::new("index.bin")).unwrap();
let mut watcher = Watcher::open(&index, 'C').unwrap();
loop {
    let stats = watcher.poll(&mut index).unwrap();
    if stats.paths > 0 {
        index.save(Path::new("index.bin")).unwrap();
    }
    std::thread::sleep(std::time::Duration::from_millis(500));
}
```

For volumes without a USN journal (network shares, non-NTFS drives) use `FsWatcher`, which is
built on `ReadDirectoryChangesW`.

### Ranking, history and visibility

Results are ordered by relevance: whole-name and word-start matches first, then shorter
names and shallower paths. An open history raises what a person opens often, and a filter
keeps only what the asking user may see.

```rust,no_run
use std::path::Path;
use simplesearcher::{AccessChecker, History, Index, Query};

let index = Index::load(Path::new("index.bin")).unwrap();
let mut history = History::load(Path::new("history.bin"));
let checker = AccessChecker::current_user().unwrap();

let hits = index.search_where(&Query::new("report"), Some(&history), |hit| {
    checker.can_see(&hit.path)
});
if let Some(first) = hits.first() {
    history.record_open(&first.path);
    history.save(Path::new("history.bin")).unwrap();
}
```

A service that serves several users builds the checker with `AccessChecker::current_thread()`
while impersonating the client of its named pipe.

### Applications and recent files

```rust,no_run
use simplesearcher::{installed_apps, recent_files, search_apps};

let apps = installed_apps(); // Start menu shortcuts with folders and Store apps
for (app, _score) in search_apps(&apps, "paint", None, 5) {
    println!("{} [{}] -> {}", app.name, app.folder, app.target);
}
for item in recent_files(20) {
    println!("{} (exists: {})", item.path, item.exists);
}
```

### Full-text search (`content`)

```rust,no_run
use std::path::Path;
use simplesearcher::{ContentIndex, ContentOptions, Index};

let names = Index::load(Path::new("index.bin")).unwrap();
let content = ContentIndex::open(Path::new("content")).unwrap();
let options = ContentOptions {
    roots: vec!["c:\\users\\me\\documents".into()], // lowercase directory prefixes
    ..ContentOptions::default()
};
content.update(&names, &options).unwrap(); // incremental by size and modification time

for hit in content.search("invoice AND 2026", 10).unwrap() {
    println!("{}\n    {}", hit.path, hit.snippet);
}
```

Updates are incremental: only new and changed files are read. `ContentIndex::sync_paths`
applies the paths reported by `Watcher` or `FsWatcher` without a full pass.

### Semantic and hybrid search (`semantic`)

```rust,no_run
use std::path::Path;
use simplesearcher::{hybrid_search, ContentIndex, ContentOptions, FastEmbedder, Index, SemanticIndex};

let names = Index::load(Path::new("index.bin")).unwrap();
let mut embedder = FastEmbedder::new(Path::new("models")).unwrap();
let semantic = SemanticIndex::open(Path::new("semantic")).unwrap();
semantic.update(&names, &ContentOptions::default(), &mut embedder).unwrap();

for hit in semantic.search(&mut embedder, "how to rotate encryption keys", 5).unwrap() {
    println!("{:.3} {}", hit.score, hit.path);
}

let content = ContentIndex::open(Path::new("content")).unwrap();
let hits = hybrid_search(&content, &semantic, &mut embedder, "quarterly report", 10).unwrap();
```

The model (about 470 MB) is downloaded on first use with the system `curl.exe`, which uses the
Windows certificate store.

## Requirements and notes

- **Administrator rights** are needed to read the MFT and the USN journal. Without them the
  crate falls back to a directory walk, and journal-based updates are unavailable.
- **OCR** uses the engine bundled with the Windows 11 Snipping Tool. `ocr::setup` copies its
  files from the installed Snipping Tool to a local directory together with a small helper
  process (`ss-ocr`, built from this repository). No Microsoft files are distributed with
  the crate.
- **The `seekstorm` feature and linking.** SeekStorm depends on `esaxx-rs`, whose C++ part is
  built with the static C runtime, while ONNX Runtime (used by `semantic`) uses the dynamic
  one. Linking both fails with `LNK2038`. This repository fixes it with a patched copy in
  `vendor/esaxx-rs`; a downstream project that enables `seekstorm` needs the same
  `[patch.crates-io]` entry.
- **Index files** carry a format version. A file written by an older version is rejected with
  a clear error, and the index has to be rebuilt.

## Command-line tool

The repository also contains `ss`, a command-line front end (not published on crates.io):

```text
ss index C:\ --source mft          build the name index (administrator)
ss search cargo toml               search by name
ss watch --content --semantic      keep all indexes current
ss content index D:\docs           build the full-text index
ss content search "invoice"        full-text search
ss grep "TODO" --root D:\src       search contents without an index
ss semantic search "..."           search by meaning
ss find "..."                      hybrid search
```

Build it with `cargo build --release -p ss`.

## License

MIT
