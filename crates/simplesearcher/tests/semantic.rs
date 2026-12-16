#![cfg(feature = "semantic")]

use std::fs;
use std::path::PathBuf;

use simplesearcher::{
    build_index, hybrid_search, ContentIndex, ContentOptions, Embedder, SemanticIndex, Source,
};

/// Детерминированный эмбеддер для тестов: слова хешируются в корзины, синонимы
/// отображаются в общие понятия, поэтому "автомобиль" и "машина" близки.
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

fn fixture(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("ss_sem_{}_{}", std::process::id(), tag));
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
fn finds_by_meaning_not_by_words() {
    let root = fixture("meaning");
    let (names, _) = build_index(&[&root], Source::Walk);
    let sem = SemanticIndex::open(&root.join("sem")).unwrap();
    let mut emb = BagEmbedder;
    let stats = sem.update(&names, &opts(), &mut emb).unwrap();
    assert_eq!(stats.indexed, 3);

    let hits = sem.search(&mut emb, "машина", 3).unwrap();
    assert!(hits[0].path.ends_with("cars.txt"), "{:?}", hits);
    assert!(hits[0].snippet.contains("гараже"));
    let hits = sem.search(&mut emb, "cat", 3).unwrap();
    assert!(hits[0].path.ends_with("pets.txt"), "{:?}", hits);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn update_is_incremental_and_persistent() {
    let root = fixture("incr");
    let (names, _) = build_index(&[&root], Source::Walk);
    let dir = root.join("sem");
    let mut emb = BagEmbedder;
    {
        let sem = SemanticIndex::open(&dir).unwrap();
        sem.update(&names, &opts(), &mut emb).unwrap();
    }
    let sem = SemanticIndex::open(&dir).unwrap();
    assert_eq!(sem.file_count(), 3);
    let again = sem.update(&names, &opts(), &mut emb).unwrap();
    assert_eq!((again.indexed, again.unchanged), (0, 3));

    fs::write(root.join("docs").join("cars.txt"), "теперь здесь про кота").unwrap();
    fs::remove_file(root.join("docs").join("tax.txt")).unwrap();
    let (names, _) = build_index(&[&root], Source::Walk);
    let s = sem.update(&names, &opts(), &mut emb).unwrap();
    assert_eq!((s.indexed, s.deleted, s.unchanged), (1, 1, 1));
    assert_eq!(sem.file_count(), 2);
    let hits = sem.search(&mut emb, "cat", 3).unwrap();
    assert_eq!(hits.len(), 2);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn hybrid_combines_text_and_meaning() {
    let root = fixture("hybrid");
    let (names, _) = build_index(&[&root], Source::Walk);
    let content = ContentIndex::open(&root.join("idx")).unwrap();
    content.update(&names, &opts()).unwrap();
    let sem = SemanticIndex::open(&root.join("sem")).unwrap();
    let mut emb = BagEmbedder;
    sem.update(&names, &opts(), &mut emb).unwrap();

    let hits = hybrid_search(&content, &sem, &mut emb, "kitten", 5).unwrap();
    assert!(hits[0].path.ends_with("pets.txt"));
    assert!(hits[0].in_text && hits[0].in_semantic);
    let hits = hybrid_search(&content, &sem, &mut emb, "машина", 5).unwrap();
    assert!(hits[0].path.ends_with("cars.txt"));
    assert!(!hits[0].in_text && hits[0].in_semantic);
    // Release the memory-mapped index files before deleting the directory.
    drop(content);
    fs::remove_dir_all(root).unwrap();
}
