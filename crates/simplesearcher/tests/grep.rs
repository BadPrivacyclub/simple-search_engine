#![cfg(feature = "content")]

use std::fs;
use std::path::PathBuf;

use simplesearcher::{build_index, grep, GrepOptions, Source};

fn fixture(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("ss_grep_{}_{}", std::process::id(), tag));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src").join("a.rs"),
        "fn main() {\n    println!(\"Hello World\");\n}\n",
    )
    .unwrap();
    fs::write(
        root.join("src").join("b.txt"),
        "first\nsecond hello again\nthird\nHELLO once more\n",
    )
    .unwrap();
    fs::write(root.join("src").join("blob.txt"), b"hello\0binary").unwrap();
    fs::write(root.join("src").join("c.png"), "hello").unwrap();
    root
}

fn opts() -> GrepOptions {
    let mut o = GrepOptions::default();
    o.content.exclude.clear();
    o
}

#[test]
fn literal_search_reports_lines_and_ignores_case() {
    let root = fixture("literal");
    let (names, _) = build_index(&[&root], Source::Walk);
    let mut hits = grep(&names, "hello", &opts()).unwrap();
    hits.sort_by(|a, b| (&a.path, a.line).cmp(&(&b.path, b.line)));
    assert_eq!(hits.len(), 3, "{hits:?}");
    assert!(hits[0].path.ends_with("a.rs") && hits[0].line == 2);
    assert!(hits[0].text.contains("Hello World"));
    assert!(hits[1].path.ends_with("b.txt") && hits[1].line == 2);
    assert!(hits[2].path.ends_with("b.txt") && hits[2].line == 4);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn case_sensitivity_regex_and_limit() {
    let root = fixture("modes");
    let (names, _) = build_index(&[&root], Source::Walk);

    let mut o = opts();
    o.ignore_case = false;
    let hits = grep(&names, "HELLO", &o).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].line, 4);

    let mut o = opts();
    o.regex = true;
    let hits = grep(&names, r"fn\s+\w+\(\)", &o).unwrap();
    assert_eq!(hits.len(), 1);
    assert!(hits[0].path.ends_with("a.rs"));
    assert!(grep(&names, "(", &o).is_err());

    let mut o = opts();
    o.limit = 1;
    assert_eq!(grep(&names, "hello", &o).unwrap().len(), 1);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn roots_restrict_files() {
    let root = fixture("roots");
    let (names, _) = build_index(&[&root], Source::Walk);
    let mut o = opts();
    o.content.roots = vec![root.join("nothing").to_string_lossy().to_lowercase()];
    assert!(grep(&names, "hello", &o).unwrap().is_empty());
    fs::remove_dir_all(root).unwrap();
}
