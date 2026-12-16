//! Recently opened files from the Windows Recent folder, the list Explorer shows in
//! Quick access. Each entry there is a shortcut to the opened file.

use std::collections::HashSet;
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use windows::core::{IUnknown, Interface, PCWSTR};
use windows::Win32::System::Com::{
    CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ,
};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

use crate::com::with_com;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecentItem {
    pub path: String,
    /// When the item was opened, Unix seconds (time of the shortcut in Recent).
    pub opened: i64,
    pub exists: bool,
    pub is_dir: bool,
}

/// `%APPDATA%\Microsoft\Windows\Recent`.
pub fn recent_folder() -> Option<PathBuf> {
    std::env::var_os("APPDATA")
        .map(|base| PathBuf::from(base).join(r"Microsoft\Windows\Recent"))
        .filter(|p| p.is_dir())
}

/// Recently opened files and folders of the current user, the latest first.
pub fn recent_files(limit: usize) -> Vec<RecentItem> {
    recent_folder()
        .map(|dir| recent_in(&dir, limit))
        .unwrap_or_default()
}

/// Targets of the shortcuts in `dir`, the latest shortcut first. Shortcuts that do
/// not point to a file system path are skipped, repeated targets are listed once.
pub fn recent_in(dir: &Path, limit: usize) -> Vec<RecentItem> {
    let mut links: Vec<(i64, PathBuf)> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            e.path()
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("lnk"))
        })
        .filter_map(|e| {
            let modified = e.metadata().ok()?.modified().ok()?;
            let secs = modified.duration_since(UNIX_EPOCH).ok()?.as_secs() as i64;
            Some((secs, e.path()))
        })
        .collect();
    links.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    with_com(move || resolve_all(links, limit))
}

fn resolve_all(links: Vec<(i64, PathBuf)>, limit: usize) -> Vec<RecentItem> {
    let mut items = Vec::new();
    let Ok(link) = (unsafe {
        CoCreateInstance::<_, IShellLinkW>(&ShellLink, None::<&IUnknown>, CLSCTX_INPROC_SERVER)
    }) else {
        return items;
    };
    let Ok(file) = link.cast::<IPersistFile>() else {
        return items;
    };
    let mut seen = HashSet::new();
    for (opened, shortcut) in links {
        if items.len() >= limit {
            break;
        }
        let Some(target) = resolve(&link, &file, &shortcut) else {
            continue;
        };
        if !seen.insert(target.to_lowercase()) {
            continue;
        }
        let meta = fs::metadata(&target);
        items.push(RecentItem {
            exists: meta.is_ok(),
            is_dir: meta.is_ok_and(|m| m.is_dir()),
            path: target,
            opened,
        });
    }
    items
}

fn resolve(link: &IShellLinkW, file: &IPersistFile, shortcut: &Path) -> Option<String> {
    let wide: Vec<u16> = shortcut.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut buffer = vec![0u16; 32_768];
    unsafe {
        file.Load(PCWSTR(wide.as_ptr()), STGM_READ).ok()?;
        link.GetPath(&mut buffer, std::ptr::null_mut(), 0).ok()?;
    }
    let len = buffer.iter().position(|&c| c == 0)?;
    (len > 0).then(|| String::from_utf16_lossy(&buffer[..len]))
}
