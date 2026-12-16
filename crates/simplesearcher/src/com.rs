//! COM work runs on a dedicated thread with its own single-threaded apartment, so the
//! caller's thread keeps whatever COM state it already has.

use windows::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, COINIT, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};

pub(crate) fn with_com<T, F>(work: F) -> T
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let worker = std::thread::spawn(move || {
        let mode = COINIT(COINIT_APARTMENTTHREADED.0 | COINIT_DISABLE_OLE1DDE.0);
        let initialized = unsafe { CoInitializeEx(None, mode) }.is_ok();
        let result = work();
        if initialized {
            unsafe { CoUninitialize() };
        }
        result
    });
    worker
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}
