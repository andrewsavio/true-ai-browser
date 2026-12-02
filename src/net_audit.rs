//! Process memory measurements for transport load tests.

/// Working-set measurements in bytes for the current Windows process.
#[cfg(windows)]
#[derive(Debug, Clone, Copy)]
pub struct WorkingSet {
    pub current_bytes: usize,
    pub peak_bytes: usize,
}

#[cfg(windows)]
pub fn process_working_set() -> std::io::Result<WorkingSet> {
    use std::ffi::c_void;
    use std::mem::{MaybeUninit, size_of};

    #[repr(C)]
    struct Counters {
        size: u32,
        page_fault_count: u32,
        peak_working_set: usize,
        working_set: usize,
        quota_peak_paged_pool: usize,
        quota_paged_pool: usize,
        quota_peak_non_paged_pool: usize,
        quota_non_paged_pool: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn K32GetProcessMemoryInfo(process: *mut c_void, counters: *mut Counters, size: u32)
        -> i32;
    }

    let mut counters = MaybeUninit::<Counters>::uninit();
    // Windows supplies the entire PROCESS_MEMORY_COUNTERS structure on success.
    let counters = unsafe {
        if K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            counters.as_mut_ptr(),
            size_of::<Counters>() as u32,
        ) == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        counters.assume_init()
    };
    Ok(WorkingSet {
        current_bytes: counters.working_set,
        peak_bytes: counters.peak_working_set,
    })
}
