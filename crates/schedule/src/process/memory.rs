//! How much memory this process holds.

/// The memory this process holds now, in bytes: its resident set size, which is the part of its
/// memory that's in RAM. Returns `None` on a platform where the count isn't available, which is
/// every platform but Linux and Android.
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

/// The most memory this process has held at once, in bytes: its peak resident set size. Returns
/// `None` on a platform where the count isn't available, which is every platform but Unix.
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

#[cfg(not(any(target_os = "linux", target_os = "android")))]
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

#[cfg(not(unix))]
const fn peak() -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn the_process_holds_memory_and_has_held_at_least_that_much() {
        let now = memory_usage().expect("Linux counts resident memory");
        let peak = peak_memory_usage().expect("Unix counts peak resident memory");

        assert!(now > 1024 * 1024, "{now} bytes");
        // The two counts are read a moment apart, so allow the process to have grown since.
        assert!(peak + 64 * 1024 * 1024 > now, "peak {peak}, now {now}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn memory_in_use_grows_the_count() {
        let before = memory_usage().unwrap();
        let held = vec![1_u8; 256 * 1024 * 1024];
        let after = memory_usage().unwrap();

        assert!(
            after.saturating_sub(before) > 128 * 1024 * 1024,
            "before {before}, after {after}, held {}",
            held.len()
        );
    }
}
