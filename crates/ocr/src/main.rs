//! Процесс-помощник OCR. Читает из stdin пути к изображениям (по одному в строке),
//! на каждый путь пишет в stdout одну строку JSON: {"ok":bool,"text":string}.
//! Первая строка вывода "ready" означает, что движок инициализирован.
//! Рядом с exe должны лежать oneocr.dll, oneocr.onemodel и onnxruntime.dll.

use std::io::{self, BufRead, Write};
use std::path::PathBuf;

use oneocr_rs::OcrEngine;

fn main() {
    let engine = match OcrEngine::new() {
        Ok(engine) => engine,
        Err(e) => {
            eprintln!("не удалось запустить OCR: {e}");
            std::process::exit(2);
        }
    };
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let _ = writeln!(out, "ready");
    let _ = out.flush();
    for line in io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let path = line.trim();
        if path.is_empty() {
            continue;
        }
        let reply = match engine.run(PathBuf::from(path).into()) {
            Ok(result) => {
                let text: Vec<&str> = result.lines.iter().map(|l| l.text.as_str()).collect();
                serde_json::json!({ "ok": true, "text": text.join("\n") })
            }
            Err(e) => serde_json::json!({ "ok": false, "text": e.to_string() }),
        };
        let _ = writeln!(out, "{reply}");
        let _ = out.flush();
    }
}
