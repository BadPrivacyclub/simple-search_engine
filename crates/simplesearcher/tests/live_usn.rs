//! Проверка журнала USN на живом томе NTFS. Нужны права администратора, поэтому
//! тест помечен как игнорируемый. Запуск из консоли администратора:
//! cargo test --test live_usn -- --ignored --nocapture

use std::fs;
use std::time::{Duration, Instant};

use simplesearcher::{build_index, journal_state, Index, Query, Source, Watcher};

fn wait_for(index: &mut Index, watcher: &mut Watcher, done: impl Fn(&Index) -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        watcher.poll(index).expect("poll");
        if done(index) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    false
}

fn count(index: &Index, q: &str) -> usize {
    index.search(&Query::new(q)).len()
}

#[test]
#[ignore = "нужны права администратора и том NTFS"]
fn usn_watcher_follows_real_changes() {
    let root = std::env::temp_dir().join(format!("ss_live_usn_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("a")).unwrap();
    fs::create_dir_all(root.join("b")).unwrap();
    fs::write(root.join("a").join("seed.txt"), "x").unwrap();
    fs::write(root.join("b").join("doomed.txt"), "x").unwrap();

    let letter = root.to_string_lossy().chars().next().unwrap();
    let (mut index, _) = build_index(&[&root], Source::Walk);
    let state = journal_state(letter).expect("журнал USN недоступен: нужны права администратора");
    index.set_journal(state);
    let mut watcher = Watcher::open(&index, letter).expect("открытие журнала");

    fs::write(root.join("a").join("fresh.txt"), "hello").unwrap();
    assert!(
        wait_for(&mut index, &mut watcher, |i| count(i, "fresh") == 1),
        "создание"
    );

    fs::write(root.join("a").join("seed.txt"), vec![0u8; 5000]).unwrap();
    assert!(
        wait_for(&mut index, &mut watcher, |i| {
            i.search(&Query::new("seed"))
                .first()
                .is_some_and(|h| h.size == 5000)
        }),
        "изменение размера"
    );

    fs::rename(root.join("a"), root.join("a2")).unwrap();
    assert!(
        wait_for(&mut index, &mut watcher, |i| {
            let hits = i.search(&Query::new("fresh"));
            hits.len() == 1 && hits[0].path.contains("\\a2\\")
        }),
        "переименование каталога"
    );

    fs::remove_dir_all(root.join("b")).unwrap();
    assert!(
        wait_for(&mut index, &mut watcher, |i| count(i, "doomed") == 0),
        "удаление каталога"
    );

    fs::remove_dir_all(&root).unwrap();
    assert!(
        wait_for(&mut index, &mut watcher, |i| count(i, "fresh") == 0
            && count(i, "seed") == 0),
        "удаление корня"
    );
}
