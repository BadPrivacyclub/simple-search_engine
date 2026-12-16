use std::fs;

use simplesearcher::{installed_apps, packaged_apps, scan_shortcuts, search_apps, AppKind};

#[test]
fn shortcuts_keep_their_folders() {
    let base = std::env::temp_dir().join(format!("ss_apps_{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let common = base.join("common");
    let user = base.join("user");
    for dir in [
        common.join("Accessories"),
        common.join(r"System Tools\Deep"),
        user.join("Accessories"),
    ] {
        fs::create_dir_all(dir).unwrap();
    }
    for file in [
        common.join(r"Accessories\Paint.lnk"),
        common.join("Tool.url"),
        common.join("readme.txt"),
        common.join(r"System Tools\Deep\Thing.lnk"),
        user.join(r"Accessories\Paint.lnk"),
        user.join("Mine.appref-ms"),
    ] {
        fs::write(file, "x").unwrap();
    }

    let mut apps = scan_shortcuts(&[common.clone(), user]);
    apps.sort_by(|a, b| a.name.cmp(&b.name));
    let names: Vec<&str> = apps.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, ["Mine", "Paint", "Thing", "Tool"]);
    let paint = apps.iter().find(|a| a.name == "Paint").unwrap();
    assert_eq!(paint.folder, "Accessories");
    assert!(
        paint.target.starts_with(common.to_str().unwrap()),
        "the first root wins"
    );
    let thing = apps.iter().find(|a| a.name == "Thing").unwrap();
    assert_eq!(thing.folder, r"System Tools\Deep");
    assert_eq!(apps.iter().find(|a| a.name == "Tool").unwrap().folder, "");
    assert!(apps.iter().all(|a| a.kind == AppKind::Shortcut));

    let found = search_apps(&apps, "pai", None, 10);
    assert_eq!(found[0].0.name, "Paint");
    let found = search_apps(&apps, "accessories", None, 10);
    assert_eq!(found.len(), 1, "a folder name matches its apps");
    assert!(search_apps(&apps, "zzz", None, 10).is_empty());
    assert!(search_apps(&apps, "   ", None, 10).is_empty());
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn system_catalog_is_listed() {
    let apps = installed_apps();
    assert!(!apps.is_empty(), "the Start menu has shortcuts");
    assert!(apps.windows(2).all(|w| {
        (w[0].folder.to_lowercase(), w[0].name.to_lowercase())
            <= (w[1].folder.to_lowercase(), w[1].name.to_lowercase())
    }));
    // The AppsFolder may be unavailable in a service session, only a clean result is required.
    match packaged_apps() {
        Ok(list) => assert!(list
            .iter()
            .all(|a| a.kind == AppKind::Packaged && a.target.starts_with("shell:AppsFolder\\"))),
        Err(e) => eprintln!("AppsFolder unavailable: {e}"),
    }
}
