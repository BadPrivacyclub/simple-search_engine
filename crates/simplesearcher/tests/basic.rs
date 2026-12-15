use std::fs;

use simplesearcher::{build_index, Index, Kind, Query, Scope, Source};

fn fixture(tag: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("ss_test_{}_{}", std::process::id(), tag));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("Docs/Reports")).unwrap();
    fs::write(root.join("Docs/Reports/Annual Report.PDF"), b"x").unwrap();
    fs::write(root.join("Docs/notes.txt"), b"hello").unwrap();
    fs::write(root.join("readme.md"), b"").unwrap();
    root
}

#[test]
fn name_search_is_case_insensitive_and_and_ed() {
    let root = fixture("names");
    let (index, _) = build_index(&[&root], Source::Walk);
    let hits = index.search(&Query::new("ANNUAL pdf"));
    assert_eq!(hits.len(), 1);
    assert!(hits[0].path.ends_with("Annual Report.PDF"));
    assert!(index.search(&Query::new("annual txt")).is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn kind_scope_and_limit() {
    let root = fixture("kinds");
    let (index, _) = build_index(&[&root], Source::Walk);
    let mut q = Query::new("reports");
    q.kind = Kind::Dirs;
    assert_eq!(index.search(&q).len(), 1);
    let mut q = Query::new("reports annual");
    assert!(index.search(&q).is_empty());
    q.scope = Scope::Path;
    assert_eq!(index.search(&q).len(), 1);
    let mut q = Query::new("o");
    q.limit = 2;
    assert_eq!(index.search(&q).len(), 2);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn save_and_load_roundtrip() {
    let root = fixture("store");
    let (index, _) = build_index(&[&root], Source::Walk);
    let file = root.join("index.bin");
    index.save(&file).unwrap();
    let loaded = Index::load(&file).unwrap();
    assert_eq!(loaded.len(), index.len());
    assert_eq!(loaded.search(&Query::new("notes")).len(), 1);
    fs::remove_dir_all(root).unwrap();
}
