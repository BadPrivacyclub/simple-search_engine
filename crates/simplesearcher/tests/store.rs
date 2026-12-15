use std::fs;

use simplesearcher::{Index, StoreError};

fn temp(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("ss_store_{}_{name}", std::process::id()))
}

#[test]
fn rejects_foreign_and_outdated_files() {
    let foreign = temp("foreign.bin");
    fs::write(&foreign, b"not an index at all").unwrap();
    assert!(matches!(Index::load(&foreign), Err(StoreError::Format(_))));

    let old = temp("old.bin");
    let mut bytes = b"SSIX".to_vec();
    bytes.extend_from_slice(&2u32.to_le_bytes());
    bytes.extend_from_slice(&[0; 16]);
    fs::write(&old, bytes).unwrap();
    match Index::load(&old) {
        Err(StoreError::Format(msg)) => assert!(msg.contains("версия 2"), "{msg}"),
        other => panic!("ожидалась ошибка версии, получено {:?}", other.is_ok()),
    }

    let missing = temp("missing.bin");
    assert!(matches!(Index::load(&missing), Err(StoreError::Io(_))));

    let truncated = temp("truncated.bin");
    fs::write(&truncated, b"SS").unwrap();
    assert!(Index::load(&truncated).is_err());

    for f in [foreign, old, truncated] {
        fs::remove_file(f).unwrap();
    }
}
