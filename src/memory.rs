/// Release free heap pages back to the OS allocator when idle or minimized to tray.
pub fn release_memory_pressure() {
    #[cfg(target_os = "macos")]
    unsafe {
        extern "C" {
            fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
        }
        let _ = malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
    }

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        extern "C" {
            fn malloc_trim(pad: usize) -> i32;
        }
        let _ = malloc_trim(0);
    }
}

/// Evict idle auxiliary JSON caches that have already been flushed to disk,
/// then trigger allocator zone pressure relief.
pub fn trim_idle_memory() {
    crate::accounts::usage_history::evict_cache_if_clean();
    crate::accounts::refresh_log::evict_cache_if_clean();
    crate::accounts::refresh_log::trim_completed_details();
    release_memory_pressure();
}
