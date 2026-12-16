#![cfg(feature = "content")]

use std::fs;
use std::path::PathBuf;

use simplesearcher::{build_index, ContentIndex, ContentOptions, Source};

fn fixture(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("ss_content_{}_{}", std::process::id(), tag));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("docs")).unwrap();
    fs::write(
        root.join("docs").join("alpha.txt"),
        "the quick brown fox jumps",
    )
    .unwrap();
    fs::write(
        root.join("docs").join("beta.md"),
        "лисица прыгает через забор",
    )
    .unwrap();
    fs::write(root.join("docs").join("blob.txt"), b"abc\0def").unwrap();
    fs::write(root.join("docs").join("image.png"), "fox").unwrap();
    root
}

fn opts() -> ContentOptions {
    ContentOptions {
        exclude: Vec::new(),
        ..ContentOptions::default()
    }
}

#[test]
fn finds_text_skips_binary_and_unlisted_extensions() {
    let root = fixture("basic");
    let (names, _) = build_index(&[&root], Source::Walk);
    let content = ContentIndex::open(&root.join("idx")).unwrap();
    content.update(&names, &opts()).unwrap();

    let hits = content.search("fox", 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert!(hits[0].path.ends_with("alpha.txt"));
    assert!(hits[0].snippet.contains("[fox]"), "{}", hits[0].snippet);

    let ru = content.search("лисица", 10).unwrap();
    assert_eq!(ru.len(), 1);
    assert!(content.search("abc", 10).unwrap().is_empty());
    // Release the memory-mapped index files before deleting the directory.
    drop(content);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn update_is_incremental() {
    let root = fixture("incr");
    let (names, _) = build_index(&[&root], Source::Walk);
    let content = ContentIndex::open(&root.join("idx")).unwrap();
    let first = content.update(&names, &opts()).unwrap();
    assert_eq!(first.added, 2);
    let again = content.update(&names, &opts()).unwrap();
    assert_eq!(again.added, 0);
    assert_eq!(again.unchanged, first.added + first.skipped);

    fs::write(
        root.join("docs").join("alpha.txt"),
        "completely different words here",
    )
    .unwrap();
    fs::remove_file(root.join("docs").join("beta.md")).unwrap();
    let (names, _) = build_index(&[&root], Source::Walk);
    let third = content.update(&names, &opts()).unwrap();
    assert_eq!(third.added, 1);
    assert_eq!(third.deleted, 1);
    assert!(content.search("fox", 10).unwrap().is_empty());
    assert_eq!(content.search("different", 10).unwrap().len(), 1);
    assert!(content.search("лисица", 10).unwrap().is_empty());
    // Release the memory-mapped index files before deleting the directory.
    drop(content);
    fs::remove_dir_all(root).unwrap();
}

fn touch(
    names: &mut simplesearcher::Index,
    content: &ContentIndex,
    paths: &[&std::path::Path],
) -> simplesearcher::ContentStats {
    let dirty: Vec<simplesearcher::Dirty> = paths
        .iter()
        .map(|p| simplesearcher::Dirty {
            path: p.to_string_lossy().into_owned(),
            dir_hint: p.extension().is_none(),
            rescan: p.is_dir(),
        })
        .collect();
    simplesearcher::reconcile(names, &dirty);
    let list: Vec<String> = dirty.into_iter().map(|d| d.path).collect();
    content.sync_paths(names, &list, &opts()).unwrap()
}

#[test]
fn sync_paths_follows_file_changes() {
    let root = fixture("sync");
    let (mut names, _) = build_index(&[&root], Source::Walk);
    let content = ContentIndex::open(&root.join("idx")).unwrap();
    content.update(&names, &opts()).unwrap();

    let fresh = root.join("docs").join("fresh.txt");
    fs::write(&fresh, "zebra crossing").unwrap();
    let s = touch(&mut names, &content, &[&fresh]);
    assert_eq!(s.added, 1);
    assert_eq!(content.search("zebra", 10).unwrap().len(), 1);

    fs::write(&fresh, "giraffe neck").unwrap();
    touch(&mut names, &content, &[&fresh]);
    assert!(content.search("zebra", 10).unwrap().is_empty());
    assert_eq!(content.search("giraffe", 10).unwrap().len(), 1);

    fs::remove_file(&fresh).unwrap();
    let s = touch(&mut names, &content, &[&fresh]);
    assert_eq!(s.deleted, 1);
    assert!(content.search("giraffe", 10).unwrap().is_empty());
    // Release the memory-mapped index files before deleting the directory.
    drop(content);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn sync_paths_handles_directory_rename_and_delete() {
    let root = fixture("syncdir");
    let (mut names, _) = build_index(&[&root], Source::Walk);
    let content = ContentIndex::open(&root.join("idx")).unwrap();
    content.update(&names, &opts()).unwrap();

    let old = root.join("docs");
    let new = root.join("moved");
    fs::rename(&old, &new).unwrap();
    touch(&mut names, &content, &[&old, &new]);
    let hits = content.search("fox", 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert!(hits[0].path.contains("moved"), "{}", hits[0].path);

    fs::remove_dir_all(&new).unwrap();
    touch(&mut names, &content, &[&new]);
    assert!(content.search("fox", 10).unwrap().is_empty());
    assert!(content.search("лисица", 10).unwrap().is_empty());
    // Release the memory-mapped index files before deleting the directory.
    drop(content);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn sync_paths_drops_file_that_no_longer_qualifies() {
    let root = fixture("syncbig");
    let (mut names, _) = build_index(&[&root], Source::Walk);
    let content = ContentIndex::open(&root.join("idx")).unwrap();
    content.update(&names, &opts()).unwrap();
    let alpha = root.join("docs").join("alpha.txt");
    fs::write(&alpha, vec![b'a'; 3 * 1024 * 1024]).unwrap();
    let s = touch(&mut names, &content, &[&alpha]);
    assert_eq!(s.deleted, 1);
    assert!(content.search("fox", 10).unwrap().is_empty());
    // Release the memory-mapped index files before deleting the directory.
    drop(content);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn size_and_date_filters_use_fast_fields() {
    let root = fixture("filters");
    fs::write(
        root.join("docs").join("big.txt"),
        format!("fox {}", "x".repeat(5000)),
    )
    .unwrap();
    let (names, _) = build_index(&[&root], Source::Walk);
    let content = ContentIndex::open(&root.join("idx")).unwrap();
    content.update(&names, &opts()).unwrap();

    let all = content.search("fox", 10).unwrap();
    assert_eq!(all.len(), 2);

    let big = simplesearcher::ContentFilter {
        min_size: Some(1000),
        ..Default::default()
    };
    let hits = content.search_filtered("fox", 10, &big).unwrap();
    assert_eq!(hits.len(), 1);
    assert!(hits[0].path.ends_with("big.txt"));

    let small = simplesearcher::ContentFilter {
        max_size: Some(1000),
        ..Default::default()
    };
    let hits = content.search_filtered("fox", 10, &small).unwrap();
    assert_eq!(hits.len(), 1);
    assert!(hits[0].path.ends_with("alpha.txt"));

    let future = simplesearcher::ContentFilter {
        modified_after: Some(i64::MAX / 2),
        ..Default::default()
    };
    assert!(content
        .search_filtered("fox", 10, &future)
        .unwrap()
        .is_empty());
    let past = simplesearcher::ContentFilter {
        modified_before: Some(1),
        ..Default::default()
    };
    assert!(content
        .search_filtered("fox", 10, &past)
        .unwrap()
        .is_empty());
    let recent = simplesearcher::ContentFilter {
        modified_after: Some(1),
        modified_before: Some(i64::MAX / 2),
        ..Default::default()
    };
    assert_eq!(
        content.search_filtered("fox", 10, &recent).unwrap().len(),
        2
    );
    // Release the memory-mapped index files before deleting the directory.
    drop(content);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn roots_limit_what_is_indexed() {
    let root = fixture("roots");
    let (names, _) = build_index(&[&root], Source::Walk);
    let content = ContentIndex::open(&root.join("idx")).unwrap();
    let mut o = opts();
    o.roots = vec![root.join("nothing").to_string_lossy().to_lowercase()];
    let stats = content.update(&names, &o).unwrap();
    assert_eq!(stats.added, 0);
    // Release the memory-mapped index files before deleting the directory.
    drop(content);
    fs::remove_dir_all(root).unwrap();
}
