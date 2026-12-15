use std::collections::BTreeSet;
use std::fs;

use simplesearcher::{build_index, set_native_walk, Query, Source};

#[test]
fn native_and_std_walkers_produce_the_same_index() {
    let root = std::env::temp_dir().join(format!("ss_ntw_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let deep = root.join("a").join("b").join("c");
    fs::create_dir_all(&deep).unwrap();
    fs::create_dir_all(root.join("empty")).unwrap();
    fs::write(deep.join("глубокий файл.txt"), vec![7u8; 1234]).unwrap();
    fs::write(root.join("a").join("one.rs"), "x").unwrap();
    fs::write(root.join("top.md"), "").unwrap();

    let collect = |native: bool| {
        set_native_walk(native);
        let (index, _) = build_index(&[&root], Source::Walk);
        let all: BTreeSet<(String, bool, u64)> = ["e", "o", "a", "t", "г"]
            .iter()
            .flat_map(|t| {
                let mut q = Query::new(t);
                q.limit = 1000;
                index.search(&q)
            })
            .map(|h| (h.path.to_lowercase(), h.is_dir, h.size))
            .collect();
        (index.len(), all)
    };
    let (std_len, std_set) = collect(false);
    let (nt_len, nt_set) = collect(true);
    set_native_walk(false);
    assert_eq!(std_len, nt_len);
    assert_eq!(std_set, nt_set);
    assert!(std_set
        .iter()
        .any(|(p, _, size)| p.ends_with("глубокий файл.txt") && *size == 1234));
    fs::remove_dir_all(root).unwrap();
}
