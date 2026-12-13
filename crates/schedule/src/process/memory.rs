//! How much memory this process holds.

/// The memory this process holds now, in bytes: the part of its memory that's in RAM, which Unix
/// calls the resident set size and Windows the working set. Returns `None` on a platform where
/// the count isn't available, which is every platform but Linux, Android, macOS, and Windows.
///
/// Use it to record how much a long task grew the process, as PHP's `memory_get_usage()`
/// measures a script. The count comes from the operating system, so it includes memory that the
/// allocator holds for reuse, and it may not shrink when values are dropped.
///
/// ```
/// use laravel::process;
///
/// let before = process::memory_usage();
/// let report = vec![0_u8; 1024];
/// let grown = process::memory_usage()
///     .zip(before)
///     .map(|(after, before)| after.saturating_sub(before));
/// # drop(report);
/// # let _ = grown;
/// ```
#[must_use]
pub fn memory_usage() -> Option<u64> {
    resident()
}

/// The most memory this process has held at once, in bytes: its peak resident set size, or on
/// Windows its peak working set. Returns `None` on a platform where the count isn't available,
/// which is every platform but Unix and Windows.
#[must_use]
pub fn peak_memory_usage() -> Option<u64> {
    peak()
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn resident() -> Option<u64> {
    // The second field of `statm` is the resident set size in pages.
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: u64 = statm.split_ascii_whitespace().nth(1)?.parse().ok()?;
    // SAFETY: `sysconf` reads a constant of the system and has no preconditions.
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };

    pages.checked_mul(u64::try_from(page_size).ok()?)
}

#[cfg(target_os = "macos")]
fn resident() -> Option<u64> {
    let size = libc::c_int::try_from(size_of::<libc::proc_taskinfo>()).ok()?;
    // SAFETY: `proc_taskinfo` is plain data that zeroed bytes are a value of, and `proc_pidinfo` writes at most
    // `size` bytes of it, for this process.
    let (info, written) = unsafe {
        let mut info: libc::proc_taskinfo = std::mem::zeroed();
        let written = libc::proc_pidinfo(libc::getpid(), libc::PROC_PIDTASKINFO, 0, (&raw mut info).cast(), size);
        (info, written)
    };

    (written == size).then_some(info.pti_resident_size)
}

#[cfg(windows)]
fn resident() -> Option<u64> {
    windows::counters().and_then(|counters| u64::try_from(counters.working_set_size).ok())
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos", windows)))]
const fn resident() -> Option<u64> {
    None
}

#[cfg(unix)]
fn peak() -> Option<u64> {
    // SAFETY: `rusage` is plain data that zeroed bytes are a value of, and `getrusage` only writes to it.
    let usage = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        if libc::getrusage(libc::RUSAGE_SELF, &mut usage) != 0 {
            return None;
        }
        usage
    };
    let peak = u64::try_from(usage.ru_maxrss).ok()?;

    // macOS and iOS report bytes, and the other Unix systems kilobytes.
    if cfg!(any(target_os = "macos", target_os = "ios")) {
        Some(peak)
    } else {
        peak.checked_mul(1024)
    }
}

#[cfg(windows)]
fn peak() -> Option<u64> {
    windows::counters().and_then(|counters| u64::try_from(counters.peak_working_set_size).ok())
}

#[cfg(not(any(unix, windows)))]
const fn peak() -> Option<u64> {
    None
}

/// The process's memory counters, read with the Windows API.
#[cfg(windows)]
mod windows {
    use std::ffi::c_void;

    /// `PROCESS_MEMORY_COUNTERS`, as `psapi.h` declares it.
    #[repr(C)]
    pub(super) struct Counters {
        size: u32,
        page_fault_count: u32,
        pub(super) peak_working_set_size: usize,
        pub(super) working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn K32GetProcessMemoryInfo(process: *mut c_void, counters: *mut Counters, size: u32) -> i32;
    }

    pub(super) fn counters() -> Option<Counters> {
        let size = u32::try_from(size_of::<Counters>()).ok()?;
        // SAFETY: `Counters` is plain data that zeroed bytes are a value of. `GetCurrentProcess` returns a handle
        // that needs no closing, and `K32GetProcessMemoryInfo` writes at most `size` bytes of the counters.
        unsafe {
            let mut counters: Counters = std::mem::zeroed();
            counters.size = size;
            (K32GetProcessMemoryInfo(GetCurrentProcess(), &raw mut counters, size) != 0).then_some(counters)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", windows))]
    fn the_process_holds_memory_and_has_held_at_least_as_much() {
        let held = vec![1_u8; 8 * 1024 * 1024];
        let now = memory_usage().expect("this platform counts the process's memory");
        let peak = peak_memory_usage().expect("this platform counts the process's peak memory");

        assert!(now > 1024 * 1024, "{now}");
        assert!(peak >= held.len() as u64, "{peak}");
        // The two counts are read one after the other, so allow the process to have grown between them.
        assert!(peak + 16 * 1024 * 1024 >= now, "{peak} {now}");
    }

    #[test]
    fn the_counts_are_stable_enough_to_compare() {
        let before = memory_usage();
        let grown = vec![7_u8; 32 * 1024 * 1024];
        let after = memory_usage();

        assert_eq!(before.is_some(), after.is_some());
        if let (Some(before), Some(after)) = (before, after) {
            assert!(after + 4 * 1024 * 1024 >= before, "{before} {after}");
            assert!(after >= grown.len() as u64 / 2, "{after}");
        }
    }
}
