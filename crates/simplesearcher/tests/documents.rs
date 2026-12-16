//! Извлечение текста из PDF и DOCX. Документы собираются прямо в тесте, чтобы не
//! хранить бинарные файлы в репозитории.

#![cfg(feature = "content")]

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use simplesearcher::{build_index, ContentIndex, ContentOptions, Source};

/// Минимальный PDF с одной страницей и строкой текста. Таблица xref строится по
/// фактическим смещениям объектов.
fn write_pdf(path: &Path, text: &str) {
    let stream = format!("BT /F1 18 Tf 20 100 Td ({text}) Tj ET");
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 144] /Contents 4 0 R \
         /Resources << /Font << /F1 5 0 R >> >> >>"
            .to_string(),
        format!(
            "<< /Length {} >>\nstream\n{stream}\nendstream",
            stream.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for off in offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    fs::write(path, out).unwrap();
}

/// Минимальный DOCX: типы содержимого, связи пакета и документ с одним абзацем.
fn write_docx(path: &Path, text: &str) {
    let parts = [
        (
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#.to_string(),
        ),
        (
            "_rels/.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#.to_string(),
        ),
        (
            "word/document.xml",
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>{text}</w:t></w:r></w:p></w:body></w:document>"#
            ),
        ),
    ];
    let file = fs::File::create(path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, body) in parts {
        zip.start_file(name, options).unwrap();
        zip.write_all(body.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
}

fn fixture() -> PathBuf {
    let root = std::env::temp_dir().join(format!("ss_docs_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    write_pdf(&root.join("report.pdf"), "Quarterly zebra migration report");
    write_docx(&root.join("letter.docx"), "Договор поставки жирафов");
    fs::write(root.join("broken.pdf"), b"%PDF-1.4 not really a pdf").unwrap();
    root
}

#[test]
fn pdf_and_docx_text_is_searchable() {
    let root = fixture();
    let (names, _) = build_index(&[&root], Source::Walk);
    let content = ContentIndex::open(&root.join("idx")).unwrap();
    let opts = ContentOptions {
        exclude: Vec::new(),
        ..ContentOptions::default()
    };
    let stats = content.update(&names, &opts).unwrap();
    assert_eq!(stats.added, 2, "{stats:?}");
    assert_eq!(stats.skipped, 1, "битый PDF пропускается без паники");

    let hits = content.search("zebra", 5).unwrap();
    assert_eq!(hits.len(), 1);
    assert!(hits[0].path.ends_with("report.pdf"));
    assert!(hits[0].snippet.contains("[zebra]"), "{}", hits[0].snippet);

    let hits = content.search("жирафов", 5).unwrap();
    assert_eq!(hits.len(), 1);
    assert!(hits[0].path.ends_with("letter.docx"));
    // Release the memory-mapped index files before deleting the directory.
    drop(content);
    fs::remove_dir_all(root).unwrap();
}
