use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime};

use simplesearcher::recent_in;

fn make_shortcut(link: &Path, target: &Path) {
    let script = format!(
        "$s = (New-Object -ComObject WScript.Shell).CreateShortcut('{}'); $s.TargetPath = '{}'; $s.Save()",
        link.display(),
        target.display()
    );
    let status = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .status()
        .unwrap();
    assert!(
        status.success(),
        "shortcut {} was not created",
        link.display()
    );
}

fn set_age(link: &Path, seconds_ago: u64) {
    let file = fs::File::options().write(true).open(link).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(seconds_ago))
        .unwrap();
}

fn file_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_lowercase()
}

#[test]
fn shortcuts_resolve_latest_first_without_repeats() {
    let base = std::env::temp_dir().join(format!("ss_recent_{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let targets = base.join("targets");
    let links = base.join("links");
    fs::create_dir_all(targets.join("folder_c")).unwrap();
    fs::create_dir_all(&links).unwrap();
    for name in ["a.txt", "b.txt", "gone.txt"] {
        fs::write(targets.join(name), "x").unwrap();
    }

    let plan = [
        ("a.lnk", "a.txt", 300),
        ("b.lnk", "b.txt", 100),
        ("c.lnk", "folder_c", 200),
        ("again.lnk", "a.txt", 50),
        ("gone.lnk", "gone.txt", 10),
    ];
    for (link, target, _) in plan {
        make_shortcut(&links.join(link), &targets.join(target));
    }
    for (link, _, age) in plan {
        set_age(&links.join(link), age);
    }
    fs::remove_file(targets.join("gone.txt")).unwrap();

    let items = recent_in(&links, 10);
    let names: Vec<String> = items.iter().map(|i| file_name(&i.path)).collect();
    assert_eq!(
        names,
        ["gone.txt", "a.txt", "b.txt", "folder_c"],
        "{items:?}"
    );
    assert!(!items[0].exists);
    assert!(items[1].exists && !items[1].is_dir);
    assert!(items[3].is_dir);
    assert!(items.windows(2).all(|w| w[0].opened >= w[1].opened));

    assert_eq!(recent_in(&links, 2).len(), 2);
    assert!(recent_in(&base.join("missing"), 10).is_empty());
    fs::remove_dir_all(base).unwrap();
}
