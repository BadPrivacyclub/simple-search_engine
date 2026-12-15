//! Сквозные проверки командной строки: запускается собранный ss.exe.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Env {
    root: PathBuf,
    data: PathBuf,
    index: PathBuf,
    content: PathBuf,
}

impl Env {
    /// Каталог внутри target/tmp, вне AppData. Он попадает под исключение `\target\`,
    /// поэтому команды поиска по содержимому вызываются с --all.
    fn new(tag: &str) -> Self {
        let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("cli_{tag}"));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("files");
        fs::create_dir_all(root.join("notes")).unwrap();
        fs::write(
            root.join("notes").join("needle.txt"),
            "first line\nthe hidden needle is here\n",
        )
        .unwrap();
        fs::write(root.join("notes").join("other.md"), "nothing to see").unwrap();
        Self {
            data: base.clone(),
            index: base.join("index.bin"),
            content: base.join("content"),
            root,
        }
    }

    fn ss(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_ss"))
            .arg("--index")
            .arg(&self.index)
            .arg("--content-dir")
            .arg(&self.content)
            .arg("--fast")
            .args(args)
            .output()
            .unwrap()
    }

    fn root(&self) -> &str {
        self.root.to_str().unwrap()
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.data);
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn index_search_and_bench() {
    let env = Env::new("names");
    let out = env.ss(&["index", env.root(), "--source", "walk"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("записей"));

    let out = env.ss(&["search", "needle"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("needle.txt"), "{}", stdout(&out));

    let out = env.ss(&["search", "notes", "--dirs"]);
    assert!(
        stdout(&out).trim_end().ends_with("notes\\"),
        "{}",
        stdout(&out)
    );

    let out = env.ss(&["bench", "--runs", "3", "needle"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("медиана"));
}

#[test]
fn grep_and_content_search() {
    let env = Env::new("content");
    assert!(env.ss(&["index", env.root()]).status.success());

    let out = env.ss(&["grep", "hidden needle", "--all", "--root", env.root()]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("needle.txt:2:"), "{}", stdout(&out));

    let out = env.ss(&["grep", "-e", "(", "--all", "--root", env.root()]);
    assert!(
        !out.status.success(),
        "неверное регулярное выражение должно давать ошибку"
    );

    // Каталог target\tmp попадает под исключение \target\, поэтому исключения отключены.
    let out = env.ss(&["content", "index", "--all", env.root()]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("добавлено 2"), "{}", stdout(&out));

    let out = env.ss(&["content", "search", "needle"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("[needle]"), "{}", stdout(&out));

    let out = env.ss(&["content", "search", "needle", "--min-size", "100000"]);
    assert!(!stdout(&out).contains("needle.txt"), "{}", stdout(&out));

    let out = env.ss(&["content", "search", "needle", "--after", "not-a-date"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("неверная дата"), "{}", stderr(&out));
}

#[test]
fn update_without_journal_reports_clear_error() {
    let env = Env::new("update");
    assert!(env.ss(&["index", env.root()]).status.success());
    let out = env.ss(&["update"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("нет томов"), "{}", stderr(&out));
}

#[test]
fn missing_index_is_an_error_not_a_panic() {
    let env = Env::new("missing");
    let out = env.ss(&["search", "anything"]);
    assert!(!out.status.success());
    assert!(stderr(&out).starts_with("ошибка:"), "{}", stderr(&out));
}
