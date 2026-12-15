use std::fs;
use std::time::{Duration, Instant};

use simplesearcher::{build_index, FsWatcher, Index, Query, Source};

fn wait_until(index: &mut Index, watcher: &mut FsWatcher, done: impl Fn(&Index) -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        watcher.poll(index);
        if done(index) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

fn count(index: &Index, q: &str) -> usize {
    index.search(&Query::new(q)).len()
}

#[test]
fn directory_watcher_follows_create_modify_rename_delete() {
    let root = std::env::temp_dir().join(format!("ss_fsw_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("a")).unwrap();
    fs::write(root.join("a").join("seed.txt"), "x").unwrap();

    let (mut index, _) = build_index(&[&root], Source::Walk);
    let mut watcher = FsWatcher::new(std::slice::from_ref(&root)).unwrap();

    fs::write(root.join("a").join("fresh.txt"), "hello").unwrap();
    assert!(
        wait_until(&mut index, &mut watcher, |i| count(i, "fresh") == 1),
        "создание"
    );

    fs::write(root.join("a").join("fresh.txt"), vec![0u8; 4000]).unwrap();
    assert!(
        wait_until(&mut index, &mut watcher, |i| {
            i.search(&Query::new("fresh"))
                .first()
                .is_some_and(|h| h.size == 4000)
        }),
        "изменение размера"
    );

    fs::rename(root.join("a"), root.join("b")).unwrap();
    assert!(
        wait_until(&mut index, &mut watcher, |i| {
            let hits = i.search(&Query::new("fresh"));
            hits.len() == 1 && hits[0].path.contains("\\b\\")
        }),
        "переименование каталога"
    );

    fs::remove_dir_all(root.join("b")).unwrap();
    assert!(
        wait_until(&mut index, &mut watcher, |i| count(i, "fresh") == 0
            && count(i, "seed") == 0),
        "удаление"
    );
    fs::remove_dir_all(root).unwrap();
}
