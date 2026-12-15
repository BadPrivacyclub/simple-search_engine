//! Проверка хранилища на сервере Qdrant (или совместимом, например DistX). Тест помечен
//! как игнорируемый. Запуск при работающем сервере:
//! SS_QDRANT_URL=http://127.0.0.1:6333 cargo test --test qdrant -- --ignored

#![cfg(feature = "qdrant")]

use std::fs;
use std::path::PathBuf;

use simplesearcher::{build_index, ContentOptions, Embedder, SemanticIndex, Source};

struct BagEmbedder;

const DIM: usize = 64;

fn concept(word: &str) -> String {
    match word {
        "автомобиль" | "машина" | "car" | "vehicle" => "concept_car".into(),
        "кошка" | "кот" | "cat" | "kitten" => "concept_cat".into(),
        other => other.to_string(),
    }
}

fn embed(text: &str) -> Vec<f32> {
    let mut v = vec![0f32; DIM];
    for word in text
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        let w = concept(word);
        let h = w
            .bytes()
            .fold(5381u64, |h, b| h.wrapping_mul(33) ^ b as u64);
        v[(h % DIM as u64) as usize] += 1.0;
    }
    v
}

impl Embedder for BagEmbedder {
    fn model_id(&self) -> String {
        "bag-test".into()
    }
    fn dim(&self) -> usize {
        DIM
    }
    fn embed_passages(&mut self, texts: &[&str]) -> Result<Vec<Vec<f32>>, String> {
        Ok(texts.iter().map(|t| embed(t)).collect())
    }
    fn embed_query(&mut self, text: &str) -> Result<Vec<f32>, String> {
        Ok(embed(text))
    }
}

fn opts() -> ContentOptions {
    ContentOptions {
        exclude: Vec::new(),
        ..ContentOptions::default()
    }
}

fn fixture() -> PathBuf {
    let root = std::env::temp_dir().join(format!("ss_qdr_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("docs")).unwrap();
    fs::write(
        root.join("docs").join("cars.txt"),
        "Мой автомобиль стоит в гараже и ждет ремонта",
    )
    .unwrap();
    fs::write(
        root.join("docs").join("pets.txt"),
        "The kitten sleeps on the sofa all day",
    )
    .unwrap();
    fs::write(
        root.join("docs").join("tax.txt"),
        "annual tax declaration deadline reminder",
    )
    .unwrap();
    root
}

#[test]
#[ignore = "нужен сервер Qdrant, адрес в SS_QDRANT_URL"]
fn qdrant_backend_follows_files_and_searches_by_meaning() {
    let url = std::env::var("SS_QDRANT_URL").expect("SS_QDRANT_URL не задан");
    let collection = format!("ss_test_{}", std::process::id());
    let root = fixture();
    let dir = root.join("sem");
    let mut emb = BagEmbedder;
    let sem = SemanticIndex::open_qdrant(&dir, &url, &collection, None).unwrap();

    let (names, _) = build_index(&[&root], Source::Walk);
    let first = sem.update(&names, &opts(), &mut emb).unwrap();
    assert_eq!(first.indexed, 3);
    assert_eq!(sem.file_count(), 3);

    let hits = sem.search(&mut emb, "машина", 3).unwrap();
    assert!(hits[0].path.ends_with("cars.txt"), "{hits:?}");
    assert!(hits[0].snippet.contains("гараже"));

    // Повторный запуск из нового объекта: состояние берется с диска, файлы не переиндексируются.
    let sem = SemanticIndex::open_qdrant(&dir, &url, &collection, None).unwrap();
    let again = sem.update(&names, &opts(), &mut emb).unwrap();
    assert_eq!((again.indexed, again.unchanged), (0, 3));

    fs::write(root.join("docs").join("cars.txt"), "теперь здесь про кота").unwrap();
    fs::remove_file(root.join("docs").join("tax.txt")).unwrap();
    let (names, _) = build_index(&[&root], Source::Walk);
    let s = sem.update(&names, &opts(), &mut emb).unwrap();
    assert_eq!((s.indexed, s.deleted, s.unchanged), (1, 1, 1));
    let hits = sem.search(&mut emb, "cat", 5).unwrap();
    assert_eq!(hits.len(), 2, "{hits:?}");
    assert!(hits.iter().all(|h| !h.path.ends_with("tax.txt")));

    let _ = ureq::delete(&format!("{url}/collections/{collection}")).call();
    fs::remove_dir_all(root).unwrap();
}
