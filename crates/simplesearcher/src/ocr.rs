use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

const HELPER: &str = "ss-ocr.exe";
const FILES: [&str; 3] = ["oneocr.dll", "oneocr.onemodel", "onnxruntime.dll"];

/// Каталог установленного Snipping Tool с файлами OneOCR. Корень `WindowsApps`
/// нельзя перечислить без прав, поэтому путь пакета берется у системы.
pub fn find_snipping_tool() -> Option<PathBuf> {
    let output = Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Get-AppxPackage Microsoft.ScreenSketch | Select-Object -ExpandProperty InstallLocation",
        ])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let mut found: Vec<PathBuf> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|l| PathBuf::from(l.trim()).join("SnippingTool"))
        .filter(|p| FILES.iter().all(|f| p.join(f).is_file()))
        .collect();
    found.sort();
    found.pop()
}

/// Готовит каталог OCR: копирует файлы OneOCR из Snipping Tool и помощника `ss-ocr.exe`.
/// Файлы Microsoft копируются на этот же компьютер для локального использования.
pub fn setup(dir: &Path, helper: &Path) -> Result<(), String> {
    let source =
        find_snipping_tool().ok_or("Snipping Tool с OneOCR не найден (нужен Windows 11)")?;
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    for name in FILES {
        fs::copy(source.join(name), dir.join(name)).map_err(|e| format!("{name}: {e}"))?;
    }
    fs::copy(helper, dir.join(HELPER)).map_err(|e| format!("{HELPER}: {e}"))?;
    Ok(())
}

/// Готов ли каталог к запуску OCR.
pub fn is_ready(dir: &Path) -> bool {
    dir.join(HELPER).is_file() && FILES.iter().all(|f| dir.join(f).is_file())
}

/// Долгоживущий процесс-помощник OCR. Движок OneOCR загружается один раз,
/// изображения передаются по одному пути на строку.
pub struct OcrService {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl OcrService {
    pub fn start(dir: &Path) -> Result<Self, String> {
        if !is_ready(dir) {
            return Err(format!(
                "OCR не настроен в {}, выполните ss ocr setup",
                dir.display()
            ));
        }
        let mut child = Command::new(dir.join(HELPER))
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        let stdin = child.stdin.take().ok_or("нет stdin помощника")?;
        let mut stdout = BufReader::new(child.stdout.take().ok_or("нет stdout помощника")?);
        let mut line = String::new();
        stdout.read_line(&mut line).map_err(|e| e.to_string())?;
        if line.trim() != "ready" {
            let _ = child.kill();
            return Err("помощник OCR не запустился".into());
        }
        Ok(Self {
            child,
            stdin,
            stdout,
        })
    }

    /// Распознает текст на изображении. `None`, если файл не удалось прочитать
    /// или текста нет.
    pub fn recognize(&mut self, path: &Path) -> Option<String> {
        writeln!(self.stdin, "{}", path.display()).ok()?;
        self.stdin.flush().ok()?;
        let mut line = String::new();
        self.stdout.read_line(&mut line).ok()?;
        let reply: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
        if !reply.get("ok")?.as_bool()? {
            return None;
        }
        let text = reply.get("text")?.as_str()?.trim().to_string();
        (!text.is_empty()).then_some(text)
    }
}

impl Drop for OcrService {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
