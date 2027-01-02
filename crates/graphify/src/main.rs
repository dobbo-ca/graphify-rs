fn main() -> std::process::ExitCode {
    fix_mmap_threshold();
    graphify::cli::main()
}

/// Keeps every large allocation in its own mapping. By default glibc raises the threshold each
/// time such a block is freed, so later large blocks (the inflated grammar tables among them) go
/// into the worker arenas and the holes they leave stay resident (#1066).
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[allow(unsafe_code)]
fn fix_mmap_threshold() {
    const M_MMAP_THRESHOLD: std::ffi::c_int = -3;
    unsafe extern "C" {
        fn mallopt(param: std::ffi::c_int, value: std::ffi::c_int) -> std::ffi::c_int;
    }
    // SAFETY: the declaration is that of glibc's `int mallopt(int, int)`, and this cfg is glibc
    // only. It takes no pointer, and it runs before any other thread starts.
    unsafe { mallopt(M_MMAP_THRESHOLD, 128 * 1024) };
}

/// Only glibc has `mallopt`.
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn fix_mmap_threshold() {}
