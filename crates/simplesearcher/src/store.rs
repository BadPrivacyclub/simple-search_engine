use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;

use memmap2::Mmap;

use crate::Index;

const MAGIC: &[u8; 4] = b"SSIX";
/// Версия 3: формат postcard вместо bincode.
const VERSION: u32 = 3;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("ошибка ввода-вывода: {0}")]
    Io(#[from] std::io::Error),
    #[error("ошибка формата: {0}")]
    Format(String),
}

impl Index {
    /// Сохраняет индекс через временный файл с последующим переименованием.
    pub fn save(&self, path: &Path) -> Result<(), StoreError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("tmp");
        {
            let mut w = BufWriter::new(File::create(&tmp)?);
            w.write_all(MAGIC)?;
            w.write_all(&VERSION.to_le_bytes())?;
            let mut w = postcard::to_io(self, w).map_err(|e| StoreError::Format(e.to_string()))?;
            w.flush()?;
        }
        fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Index, StoreError> {
        let file = File::open(path)?;
        // Файл отображается только на чтение и только на время разбора.
        let map = unsafe { Mmap::map(&file)? };
        if map.len() < 8 || &map[..4] != MAGIC {
            return Err(StoreError::Format("неверная сигнатура".into()));
        }
        let version = u32::from_le_bytes(map[4..8].try_into().unwrap());
        if version != VERSION {
            return Err(StoreError::Format(format!(
                "версия {version} не поддерживается, постройте индекс заново"
            )));
        }
        postcard::from_bytes(&map[8..]).map_err(|e| StoreError::Format(e.to_string()))
    }
}
