use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use simplesearcher::AccessChecker;

fn current_account() -> String {
    let out = Command::new("whoami").output().unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Denies listing of a directory and lifts the denial when dropped, also on failure.
struct Denial {
    dir: PathBuf,
    account: String,
}

impl Denial {
    fn new(dir: &Path) -> Self {
        let account = current_account();
        let status = Command::new("icacls")
            .arg(dir)
            .args(["/deny", &format!("{account}:(RD)")])
            .status()
            .unwrap();
        assert!(status.success(), "icacls /deny failed for {account}");
        Self {
            dir: dir.to_path_buf(),
            account,
        }
    }
}

impl Drop for Denial {
    fn drop(&mut self) {
        let _ = Command::new("icacls")
            .arg(&self.dir)
            .args(["/remove:d", &self.account])
            .status();
    }
}

#[test]
fn denied_directory_is_hidden() {
    let root = std::env::temp_dir().join(format!("ss_access_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let open = root.join("open");
    let locked = root.join("locked");
    fs::create_dir_all(&open).unwrap();
    fs::create_dir_all(&locked).unwrap();
    fs::write(open.join("visible.txt"), "x").unwrap();
    fs::write(locked.join("hidden.txt"), "x").unwrap();

    {
        let _denial = Denial::new(&locked);
        let checker = AccessChecker::current_user().unwrap();
        let open_str = open.to_str().unwrap();
        let locked_str = locked.to_str().unwrap();

        assert!(checker.can_list(open_str));
        assert!(checker.can_see(&format!("{open_str}\\visible.txt")));
        assert!(!checker.can_list(locked_str));
        assert!(!checker.can_see(&format!("{locked_str}\\hidden.txt")));
        assert!(!checker.can_list(root.join("missing").to_str().unwrap()));
        assert!(
            !checker.can_list(locked_str),
            "cached answer stays the same"
        );
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn thread_checker_needs_impersonation() {
    assert!(
        AccessChecker::current_thread().is_err(),
        "a thread that impersonates nobody has no token"
    );
}
