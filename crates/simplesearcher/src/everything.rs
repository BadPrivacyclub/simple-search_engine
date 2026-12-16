//! Запросы к установленному Everything через его SDK (`Everything64.dll`). Библиотека
//! загружается во время работы, поэтому сборка не требует ни SDK, ни `clang`, а при
//! отсутствии Everything возвращается понятная ошибка. Everything должен быть запущен.

use std::path::PathBuf;
use std::sync::Mutex;

use windows::core::{s, PCSTR, PCWSTR};
use windows::Win32::Foundation::{FARPROC, FILETIME, HMODULE};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

use crate::Hit;

const REQUEST_FULL_PATH: u32 = 0x4;
const REQUEST_SIZE: u32 = 0x10;
const REQUEST_DATE_MODIFIED: u32 = 0x40;
const FILETIME_TO_UNIX_SECS: i64 = 11_644_473_600;

type SetSearch = unsafe extern "system" fn(*const u16);
type SetU32 = unsafe extern "system" fn(u32);
type Query = unsafe extern "system" fn(i32) -> i32;
type GetU32 = unsafe extern "system" fn() -> u32;
type FullPath = unsafe extern "system" fn(u32, *mut u16, u32) -> u32;
type ResultSize = unsafe extern "system" fn(u32, *mut i64) -> i32;
type ResultDate = unsafe extern "system" fn(u32, *mut FILETIME) -> i32;
type IsFolder = unsafe extern "system" fn(u32) -> i32;

struct Api {
    set_search: SetSearch,
    set_max: SetU32,
    set_request_flags: SetU32,
    query: Query,
    num_results: GetU32,
    last_error: GetU32,
    full_path: FullPath,
    size: ResultSize,
    date: ResultDate,
    is_folder: IsFolder,
}

/// Подключение к Everything. SDK хранит состояние запроса глобально, поэтому
/// обращения сериализуются.
pub struct Everything {
    api: Mutex<Api>,
    _module: HMODULE,
}

// Указатели на функции библиотеки не привязаны к потоку, доступ закрыт мьютексом.
unsafe impl Send for Everything {}
unsafe impl Sync for Everything {}

fn candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(p) = std::env::var_os("EVERYTHING_DLL") {
        out.push(PathBuf::from(p));
    }
    if let Ok(exe) = std::env::current_exe() {
        out.push(exe.with_file_name("Everything64.dll"));
    }
    for base in [
        "C:\\Program Files\\Everything",
        "C:\\Program Files (x86)\\Everything",
    ] {
        out.push(PathBuf::from(base).join("Everything64.dll"));
    }
    out
}

fn symbol<T: Copy>(module: HMODULE, name: PCSTR) -> Result<T, String> {
    let proc: FARPROC = unsafe { GetProcAddress(module, name) };
    let proc = proc.ok_or_else(|| {
        format!("в Everything64.dll нет функции {}", unsafe {
            name.display()
        })
    })?;
    // Тип функции задается вызывающим кодом по документации SDK.
    Ok(unsafe { std::mem::transmute_copy::<_, T>(&proc) })
}

impl Everything {
    /// Загружает `Everything64.dll` (путь из `EVERYTHING_DLL`, каталог программы или
    /// каталог установки Everything).
    pub fn connect() -> Result<Self, String> {
        let path = candidates().into_iter().find(|p| p.is_file()).ok_or(
            "Everything64.dll не найдена: установите Everything или задайте EVERYTHING_DLL",
        )?;
        let wide: Vec<u16> = path
            .to_string_lossy()
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let module = unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) }
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let api = Api {
            set_search: symbol(module, s!("Everything_SetSearchW"))?,
            set_max: symbol(module, s!("Everything_SetMax"))?,
            set_request_flags: symbol(module, s!("Everything_SetRequestFlags"))?,
            query: symbol(module, s!("Everything_QueryW"))?,
            num_results: symbol(module, s!("Everything_GetNumResults"))?,
            last_error: symbol(module, s!("Everything_GetLastError"))?,
            full_path: symbol(module, s!("Everything_GetResultFullPathNameW"))?,
            size: symbol(module, s!("Everything_GetResultSize"))?,
            date: symbol(module, s!("Everything_GetResultDateModified"))?,
            is_folder: symbol(module, s!("Everything_IsFolderResult"))?,
        };
        Ok(Self {
            api: Mutex::new(api),
            _module: module,
        })
    }

    /// Выполняет запрос на языке Everything и возвращает до `limit` результатов.
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<Hit>, String> {
        let api = self.api.lock().unwrap();
        let wide: Vec<u16> = query.encode_utf16().chain(Some(0)).collect();
        unsafe {
            (api.set_search)(wide.as_ptr());
            (api.set_max)(limit.min(u32::MAX as usize) as u32);
            (api.set_request_flags)(REQUEST_FULL_PATH | REQUEST_SIZE | REQUEST_DATE_MODIFIED);
            if (api.query)(1) == 0 {
                return Err(match (api.last_error)() {
                    2 => "Everything не запущен (ошибка IPC)".to_string(),
                    code => format!("запрос к Everything не выполнен, код {code}"),
                });
            }
            let count = (api.num_results)();
            let mut hits = Vec::with_capacity(count as usize);
            let mut buf = vec![0u16; 32_768];
            for i in 0..count {
                let n = (api.full_path)(i, buf.as_mut_ptr(), buf.len() as u32) as usize;
                let path = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
                let mut size = 0i64;
                let mut date = FILETIME::default();
                (api.size)(i, &mut size);
                (api.date)(i, &mut date);
                let ticks = ((date.dwHighDateTime as i64) << 32) | date.dwLowDateTime as i64;
                hits.push(Hit {
                    path,
                    is_dir: (api.is_folder)(i) != 0,
                    size: size.max(0) as u64,
                    mtime: ticks / 10_000_000 - FILETIME_TO_UNIX_SECS,
                    score: 0.0,
                });
            }
            Ok(hits)
        }
    }
}
