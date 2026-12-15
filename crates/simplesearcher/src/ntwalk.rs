//! Чтение каталога через `NtQueryDirectoryFileEx`: большие порции записей с размером,
//! атрибутами и временем изменения без отдельного запроса метаданных на каждый файл.

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use windows::core::PCWSTR;
use windows::Wdk::Storage::FileSystem::{NtQueryDirectoryFileEx, FILE_INFORMATION_CLASS};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::IO_STATUS_BLOCK;

use crate::walk::Batch;

/// FileFullDirectoryInformation: имя, атрибуты, размер, времена.
const FULL_DIR_INFORMATION: FILE_INFORMATION_CLASS = FILE_INFORMATION_CLASS(2);
const SL_RESTART_SCAN: u32 = 0x1;
const ATTR_DIRECTORY: u32 = 0x10;
const ATTR_REPARSE_POINT: u32 = 0x400;
const BUFFER_SIZE: usize = 64 * 1024;

thread_local! {
    /// Буфер ответа ядра, один на поток: выделение и обнуление на каждый каталог дороже самого чтения.
    static BUFFER: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}
const FILETIME_TO_UNIX_SECS: i64 = 11_644_473_600;

fn wide(path: &Path) -> Vec<u16> {
    let s = path.as_os_str();
    let text = s.to_string_lossy();
    let mut out: Vec<u16> = if text.starts_with(r"\\") || !text.contains(':') {
        s.encode_wide().collect()
    } else {
        r"\\?\".encode_utf16().chain(s.encode_wide()).collect()
    };
    out.push(0);
    out
}

fn u32_at(buf: &[u8], pos: usize) -> u32 {
    u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap())
}

fn i64_at(buf: &[u8], pos: usize) -> i64 {
    i64::from_le_bytes(buf[pos..pos + 8].try_into().unwrap())
}

/// Читает один каталог. `None`, если его нельзя открыть для перечисления.
pub(crate) fn read_level(path: &Path) -> Option<(Batch, Vec<PathBuf>)> {
    let name = wide(path);
    // Дескриптор нужен только для перечисления, поэтому разрешено любое совместное использование.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(name.as_ptr()),
            FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    }
    .ok()?;

    let mut batch = Batch::new(path);
    let mut subdirs = Vec::new();
    let mut buf = BUFFER.with(|b| std::mem::take(&mut *b.borrow_mut()));
    if buf.len() != BUFFER_SIZE {
        buf = vec![0u8; BUFFER_SIZE];
    }
    let mut flags = SL_RESTART_SCAN;
    loop {
        let mut status_block = IO_STATUS_BLOCK::default();
        let status = unsafe {
            NtQueryDirectoryFileEx(
                handle,
                None,
                None,
                None,
                &mut status_block,
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
                FULL_DIR_INFORMATION,
                flags,
                None,
            )
        };
        if status.0 != 0 {
            break;
        }
        flags = 0;
        let mut pos = 0usize;
        loop {
            let next = u32_at(&buf, pos) as usize;
            let mtime = i64_at(&buf, pos + 24) / 10_000_000 - FILETIME_TO_UNIX_SECS;
            let end_of_file = i64_at(&buf, pos + 40);
            let attributes = u32_at(&buf, pos + 56);
            let name_len = u32_at(&buf, pos + 60) as usize;
            let units = buf[pos + 68..pos + 68 + name_len]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c));
            let is_dir = attributes & ATTR_DIRECTORY != 0;
            let size = if is_dir { 0 } else { end_of_file.max(0) as u64 };
            if let Some(entry) = batch.push_utf16(units, is_dir, size, mtime) {
                if is_dir && attributes & ATTR_REPARSE_POINT == 0 {
                    subdirs.push(path.join(entry));
                }
            }
            if next == 0 {
                break;
            }
            pos += next;
        }
    }
    unsafe {
        let _ = CloseHandle(handle);
    }
    BUFFER.with(|b| *b.borrow_mut() = buf);
    Some((batch, subdirs))
}
