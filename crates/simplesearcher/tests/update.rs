use std::fs;
use std::path::{Path, PathBuf};

use simplesearcher::{build_index, reconcile, Dirty, Index, Query, Source};

fn fixture(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("ss_upd_{}_{}", std::process::id(), tag));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("a/b")).unwrap();
    fs::write(root.join("a").join("one.txt"), b"1").unwrap();
    fs::write(root.join("a/b/two.txt"), b"22").unwrap();
    root
}

fn dirty(path: &Path, dir_hint: bool, rescan: bool) -> Dirty {
    Dirty {
        path: path.to_string_lossy().into_owned(),
        dir_hint,
        rescan,
    }
}

fn count(index: &Index, q: &str) -> usize {
    index.search(&Query::new(q)).len()
}

fn build(root: &Path) -> Index {
    build_index(&[root], Source::Walk).0
}

#[test]
fn created_file_appears_and_deleted_file_disappears() {
    let root = fixture("file");
    let mut index = build(&root);
    let new = root.join("a").join("fresh.txt");
    fs::write(&new, b"x").unwrap();
    reconcile(&mut index, &[dirty(&new, false, false)]);
    assert_eq!(count(&index, "fresh"), 1);

    fs::remove_file(&new).unwrap();
    reconcile(&mut index, &[dirty(&new, false, false)]);
    assert_eq!(count(&index, "fresh"), 0);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn repeated_and_reordered_events_are_idempotent() {
    let root = fixture("idem");
    let mut index = build(&root);
    let before = index.len();
    let one = root.join("a").join("one.txt");
    let items = [dirty(&one, false, false), dirty(&one, false, false)];
    reconcile(&mut index, &items);
    reconcile(&mut index, &items);
    assert_eq!(index.len(), before);
    assert_eq!(count(&index, "one.txt"), 1);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn modified_file_updates_size() {
    let root = fixture("size");
    let mut index = build(&root);
    let one = root.join("a").join("one.txt");
    fs::write(&one, vec![0u8; 5000]).unwrap();
    reconcile(&mut index, &[dirty(&one, false, false)]);
    let hits = index.search(&Query::new("one.txt"));
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].size, 5000);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn deleted_directory_removes_subtree() {
    let root = fixture("deldir");
    let mut index = build(&root);
    let dir = root.join("a");
    fs::remove_dir_all(&dir).unwrap();
    reconcile(&mut index, &[dirty(&dir, true, false)]);
    assert_eq!(count(&index, "one.txt"), 0);
    assert_eq!(count(&index, "two.txt"), 0);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn renamed_directory_moves_subtree() {
    let root = fixture("rename");
    let mut index = build(&root);
    let old = root.join("a");
    let new = root.join("renamed");
    fs::rename(&old, &new).unwrap();
    reconcile(
        &mut index,
        &[dirty(&old, true, false), dirty(&new, true, true)],
    );
    let hits = index.search(&Query::new("two.txt"));
    assert_eq!(hits.len(), 1);
    assert!(hits[0].path.contains("renamed"), "{}", hits[0].path);
    assert_eq!(count(&index, "one.txt"), 1);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn compact_drops_dead_entries_and_keeps_results() {
    let root = fixture("compact");
    let mut index = build(&root);
    let dir = root.join("a");
    fs::remove_dir_all(&dir).unwrap();
    reconcile(&mut index, &[dirty(&dir, true, false)]);
    let live = index.len();
    assert!(index.is_sparse());
    index.compact();
    assert_eq!(index.len(), live);
    assert!(!index.is_sparse());
    assert_eq!(count(&index, "a"), 0);
    fs::remove_dir_all(root).unwrap();
}
