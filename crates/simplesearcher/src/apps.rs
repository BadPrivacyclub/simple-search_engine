//! Installed applications: Start menu shortcuts with their folders and packaged
//! (Microsoft Store) apps.

use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;

use windows::Win32::System::Com::{CoTaskMemFree, IBindCtx};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, SHGetKnownFolderItem,
    KF_FLAG_DEFAULT, SIGDN, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
};

use crate::com::with_com;
use crate::history::History;
use crate::query::{name_score, Query};

const SHORTCUT_EXTENSIONS: [&str; 3] = ["lnk", "url", "appref-ms"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppKind {
    /// A shortcut file in a Start menu folder.
    Shortcut,
    /// A packaged app, launched through the AppsFolder shell namespace.
    Packaged,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    pub name: String,
    /// Start menu folder relative to `Programs`, parts joined by `\`, empty at the top level.
    pub folder: String,
    /// What to open: the shortcut path, or `shell:AppsFolder\<app id>` for a packaged app.
    pub target: String,
    pub kind: AppKind,
}

/// Start menu `Programs` folders: the one for all users and the current user's.
pub fn start_menu_roots() -> Vec<PathBuf> {
    ["ProgramData", "APPDATA"]
        .iter()
        .filter_map(std::env::var_os)
        .map(|base| PathBuf::from(base).join(r"Microsoft\Windows\Start Menu\Programs"))
        .filter(|p| p.is_dir())
        .collect()
}

/// Shortcuts under the given roots. The same name in the same folder of several roots
/// is listed once, the first root wins.
pub fn scan_shortcuts(roots: &[PathBuf]) -> Vec<App> {
    let mut apps = Vec::new();
    let mut seen = HashSet::new();
    for root in roots {
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            let Ok(read) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in read.flatten() {
                let path = entry.path();
                if entry.file_type().is_ok_and(|t| t.is_dir()) {
                    stack.push(path);
                    continue;
                }
                let is_shortcut = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| SHORTCUT_EXTENSIONS.contains(&e.to_lowercase().as_str()));
                let Some(name) = path.file_stem().map(|s| s.to_string_lossy().into_owned()) else {
                    continue;
                };
                if !is_shortcut {
                    continue;
                }
                let folder = dir
                    .strip_prefix(root)
                    .map(|rel| rel.to_string_lossy().replace('/', "\\"))
                    .unwrap_or_default();
                if seen.insert((folder.to_lowercase(), name.to_lowercase())) {
                    apps.push(App {
                        name,
                        folder,
                        target: path.to_string_lossy().into_owned(),
                        kind: AppKind::Shortcut,
                    });
                }
            }
        }
    }
    apps
}

fn display_name(item: &IShellItem, kind: SIGDN) -> Option<String> {
    unsafe {
        let raw = item.GetDisplayName(kind).ok()?;
        let text = raw.to_string().ok();
        CoTaskMemFree(Some(raw.0 as *const _));
        text
    }
}

fn enumerate_apps_folder() -> Result<Vec<App>, String> {
    let mut apps = Vec::new();
    unsafe {
        let folder: IShellItem = SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)
            .map_err(|e| e.to_string())?;
        let items: IEnumShellItems = folder
            .BindToHandler(None::<&IBindCtx>, &BHID_EnumItems)
            .map_err(|e| e.to_string())?;
        loop {
            let mut slot: [Option<IShellItem>; 1] = [None];
            let mut fetched = 0u32;
            items
                .Next(&mut slot, Some(&mut fetched as *mut u32))
                .map_err(|e| e.to_string())?;
            let Some(item) = slot[0].take().filter(|_| fetched == 1) else {
                break;
            };
            let name = display_name(&item, SIGDN_NORMALDISPLAY);
            let id = display_name(&item, SIGDN_PARENTRELATIVEPARSING);
            // Packaged apps have an application user model ID with a `!` separator,
            // other entries of this folder repeat the Start menu shortcuts.
            if let (Some(name), Some(id)) = (name, id) {
                if id.contains('!') {
                    apps.push(App {
                        name,
                        folder: String::new(),
                        target: format!("shell:AppsFolder\\{id}"),
                        kind: AppKind::Packaged,
                    });
                }
            }
        }
    }
    Ok(apps)
}

/// Packaged (Microsoft Store) apps of the current user.
pub fn packaged_apps() -> Result<Vec<App>, String> {
    with_com(enumerate_apps_folder)
}

/// Start menu shortcuts and packaged apps, sorted by folder and name. A packaged app
/// with the same name as a shortcut is left out.
pub fn installed_apps() -> Vec<App> {
    let mut apps = scan_shortcuts(&start_menu_roots());
    let names: HashSet<String> = apps.iter().map(|a| a.name.to_lowercase()).collect();
    apps.extend(
        packaged_apps()
            .unwrap_or_default()
            .into_iter()
            .filter(|a| !names.contains(&a.name.to_lowercase())),
    );
    apps.sort_by(|a, b| {
        (a.folder.to_lowercase(), a.name.to_lowercase())
            .cmp(&(b.folder.to_lowercase(), b.name.to_lowercase()))
    });
    apps
}

/// Apps whose name or folder contains every word of `text`, the most relevant first.
pub fn search_apps<'a>(
    apps: &'a [App],
    text: &str,
    history: Option<&History>,
    limit: usize,
) -> Vec<(&'a App, f32)> {
    let query = Query::new(text);
    if query.tokens().is_empty() {
        return Vec::new();
    }
    let mut found: Vec<(&App, f32)> = apps
        .iter()
        .filter_map(|app| {
            let name = app.name.to_lowercase();
            let folder = app.folder.to_lowercase();
            let all = query
                .tokens()
                .iter()
                .all(|t| name.contains(t.as_str()) || folder.contains(t.as_str()));
            all.then(|| {
                let bonus = history.map_or(0.0, |h| h.bonus_for_path(&app.target));
                (
                    app,
                    name_score(query.tokens(), query.phrase(), &name) + bonus,
                )
            })
        })
        .collect();
    found.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.name.cmp(&b.0.name)));
    found.truncate(limit);
    found
}
