use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use simplesearcher::{build_index, History, Index, Order, Query, Source};

fn fixture(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("ss_rank_{}_{tag}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    // The temporary directory itself lies under AppData, so node_modules marks the noisy path.
    for dir in [r"deep\a\b\c", r"node_modules\pkg"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    for file in [
        "report.txt",
        "annual_report_2024.txt",
        "my-report-final.txt",
        "reportage.md",
        r"deep\a\b\c\report.txt",
        r"node_modules\pkg\report.txt",
    ] {
        fs::write(root.join(file), "x").unwrap();
    }
    root
}

fn build(root: &Path) -> Index {
    build_index(&[root], Source::Walk).0
}

fn position(hits: &[simplesearcher::Hit], suffix: &str) -> usize {
    hits.iter()
        .position(|h| h.path.to_lowercase().ends_with(&suffix.to_lowercase()))
        .unwrap_or_else(|| panic!("{suffix} not found"))
}

#[test]
fn exact_shallow_names_come_first() {
    let root = fixture("order");
    let index = build(&root);
    let hits = index.search(&Query::new("report"));
    assert_eq!(hits.len(), 6, "{hits:?}");

    let top = position(
        &hits,
        &format!(
            "{}\\report.txt",
            root.file_name().unwrap().to_string_lossy()
        ),
    );
    let deep = position(&hits, r"deep\a\b\c\report.txt");
    let noisy = position(&hits, r"node_modules\pkg\report.txt");
    let prefix = position(&hits, "reportage.md");
    let inner = position(&hits, "my-report-final.txt");
    assert_eq!(top, 0, "{hits:?}");
    assert!(
        deep < noisy,
        "a deeper exact match ranks above one in node_modules"
    );
    assert!(noisy < prefix, "an exact name ranks above a longer name");
    assert!(
        prefix < inner,
        "a match at the start ranks above a match inside"
    );
    assert!(hits.windows(2).all(|w| w[0].score >= w[1].score));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn open_history_lifts_a_file() {
    let root = fixture("history");
    let index = build(&root);
    let favorite = index
        .search(&Query::new("annual"))
        .into_iter()
        .next()
        .unwrap()
        .path;
    let mut history = History::default();
    for _ in 0..30 {
        history.record_open(&favorite);
    }
    let hits = index.search_where(&Query::new("report"), Some(&history), |_| true);
    assert_eq!(hits[0].path, favorite, "{hits:?}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn index_order_limit_and_filter() {
    let root = fixture("modes");
    let index = build(&root);

    let mut query = Query::new("report");
    query.order = Order::Index;
    let hits = index.search(&query);
    assert_eq!(hits.len(), 6);
    assert!(hits.iter().all(|h| h.score == 0.0));

    let mut query = Query::new("report");
    query.limit = 2;
    assert_eq!(index.search(&query).len(), 2);

    let hits = index.search_where(&Query::new("report"), None, |h| !h.path.contains(r"\deep\"));
    assert_eq!(hits.len(), 5);
    assert!(hits.iter().all(|h| !h.path.contains(r"\deep\")));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn newest_order_and_empty_query() {
    let root = fixture("newest");
    fs::create_dir_all(root.join(".tool")).unwrap();
    fs::write(root.join(r".tool\state.txt"), "x").unwrap();
    fs::write(root.join(".settings"), "x").unwrap();
    let now = SystemTime::now();
    let age = |days: u64| now - std::time::Duration::from_secs(days * 86_400);
    for (file, days) in [
        ("report.txt", 3),
        ("reportage.md", 1),
        ("annual_report_2024.txt", 2),
        (r"node_modules\pkg\report.txt", 0),
    ] {
        let f = fs::File::options()
            .write(true)
            .open(root.join(file))
            .unwrap();
        f.set_modified(age(days)).unwrap();
    }
    let index = build(&root);

    let mut query = Query::new("");
    query.order = Order::Newest;
    let files = index.search_where(&query, None, |h| !h.is_dir);
    assert_eq!(
        files.len(),
        8,
        "an empty query matches everything: {files:?}"
    );
    assert!(files.iter().all(|h| h.score == 0.0));
    assert!(files.windows(2).all(|w| w[0].recency() >= w[1].recency()));
    let newest = position(&files, "reportage.md");
    let middle = position(&files, "annual_report_2024.txt");
    let noisy = position(&files, r"node_modules\pkg\report.txt");
    let hidden = position(&files, r".tool\state.txt");
    let dotfile = position(&files, r"\.settings");
    assert!(newest < middle, "{files:?}");
    assert!(
        middle < hidden && middle < dotfile,
        "tool state counts as older"
    );
    let all = index.search(&query);
    assert!(
        position(&all, "annual_report_2024.txt") < position(&all, r"node_modules\pkg"),
        "a folder directly inside node_modules is noisy too: {all:?}"
    );
    assert!(
        middle < noisy,
        "a fresh file in node_modules counts as older"
    );

    assert!(
        index.search(&Query::new("")).is_empty(),
        "relevance needs words"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn history_decays_and_persists() {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let mut history = History::default();
    history.record_open_at(r"C:\work\old.txt", now - 200 * 86_400);
    history.record_open_at(r"C:\work\new.txt", now);
    assert!(history.frecency(r"c:\WORK\new.txt") > history.frecency(r"C:\work\old.txt"));
    assert_eq!(history.most_used(10)[0].0, r"C:\work\new.txt");

    let file = std::env::temp_dir().join(format!("ss_history_{}.bin", std::process::id()));
    history.save(&file).unwrap();
    let loaded = History::load(&file);
    assert_eq!(loaded.len(), 2);
    assert_eq!(
        loaded.frecency(r"C:\work\new.txt"),
        history.frecency(r"C:\work\new.txt")
    );
    fs::remove_file(&file).unwrap();

    let mut loaded = loaded;
    loaded.forget(r"C:\WORK\OLD.TXT");
    assert_eq!(loaded.len(), 1);
    assert!(
        History::load(&file).is_empty(),
        "a missing file gives an empty history"
    );
}
