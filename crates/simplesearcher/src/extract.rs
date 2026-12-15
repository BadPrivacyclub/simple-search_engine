use std::fs::File;
use std::io::Read;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;

/// Верхняя граница извлеченного текста одного файла.
const MAX_TEXT_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Format {
    Text,
    Pdf,
    Office,
    Image,
}

/// Извлекает текст из текстового файла, PDF или документа Office. Изображения
/// обрабатываются отдельно через OCR. Разбор документов защищен от паники
/// парсера на поврежденных файлах.
pub(crate) fn extract(path: &Path, format: Format, max: u64) -> Option<String> {
    let text = match format {
        Format::Text => read_text(path, max),
        Format::Pdf => guarded(|| {
            let doc = pdf_oxide::PdfDocument::open(path).ok()?;
            if doc.is_encrypted() {
                return None;
            }
            doc.extract_all_text().ok()
        }),
        Format::Office => guarded(|| {
            let doc = office_oxide::Document::open(path).ok()?;
            Some(doc.plain_text())
        }),
        Format::Image => None,
    }?;
    let text = truncate(text);
    (!text.trim().is_empty()).then_some(text)
}

fn guarded<T>(f: impl FnOnce() -> Option<T>) -> Option<T> {
    catch_unwind(AssertUnwindSafe(f)).ok().flatten()
}

fn truncate(mut text: String) -> String {
    if text.len() > MAX_TEXT_BYTES {
        let mut end = MAX_TEXT_BYTES;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

/// Читает текстовый файл. UTF-16 определяется по BOM, остальное читается как UTF-8
/// с заменой неверных байт. Файлы с нулевыми байтами считаются бинарными.
pub(crate) fn read_text(path: &Path, max: u64) -> Option<String> {
    let mut buf = Vec::new();
    File::open(path)
        .ok()?
        .take(max.saturating_add(1))
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() as u64 > max {
        return None;
    }
    let utf16 = |bytes: &[u8], le: bool| {
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| {
                if le {
                    u16::from_le_bytes(*c)
                } else {
                    u16::from_be_bytes(*c)
                }
            })
            .collect();
        String::from_utf16_lossy(&units)
    };
    match buf.as_slice() {
        [0xFF, 0xFE, rest @ ..] => Some(utf16(rest, true)),
        [0xFE, 0xFF, rest @ ..] => Some(utf16(rest, false)),
        _ if buf[..buf.len().min(8192)].contains(&0) => None,
        _ => Some(String::from_utf8_lossy(&buf).into_owned()),
    }
}
