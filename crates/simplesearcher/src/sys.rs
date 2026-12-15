/// Снижает приоритет процесса до BELOW_NORMAL и ограничивает пул `rayon` до `threads`
/// потоков. Вызывать до первого параллельного вычисления. Режим PROCESS_MODE_BACKGROUND_BEGIN
/// не используется: он занижает приоритет диска и замедляет обход примерно в 20 раз.
pub fn background(threads: usize) {
    let _ = rayon::ThreadPoolBuilder::new()
        .num_threads(threads.max(1))
        .build_global();
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::{
            GetCurrentProcess, SetPriorityClass, BELOW_NORMAL_PRIORITY_CLASS,
        };
        #[allow(unused_unsafe)]
        unsafe {
            let _ = SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS);
        }
    }
}
