//! The allocator of the static musl release binaries: mimalloc. musl's own
//! is slow under many threads and kept more memory at idle than the
//! engine's limit allows (DECISIONS.md, "Allocator of the musl release
//! binaries"). glibc builds keep glibc's, and no library crate sets one: an
//! App crate's binary chooses for itself.

use libmimalloc_sys as mi;

#[global_allocator]
static MIMALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// mimalloc's settings for a small idle server, as defaults: a `MIMALLOC_*`
/// environment variable still wins. The crate names no constants for these
/// options (mimalloc.h, `mi_option_e`); the assertion below stops the build
/// if an update renumbers them.
const DEFAULTS: [(mi::mi_option_t, core::ffi::c_long); 3] = [
    // allow_thp: no transparent huge pages for this process, whatever the
    // kernel's setting. With them a few KiB in use keep a whole 2 MiB
    // resident (32 MiB on 16 KiB pages): 29 MiB at idle, not 6.
    (43, 0),
    // purge_delay: give freed pages back after 10 ms (this times ten), not
    // 10 s. No slower than the default under load.
    (15, 1),
    // page_full_retain: keep no spare pages per size and thread.
    (36, 0),
];
const _: () = assert!(mi::_mi_option_last == 47, "check DEFAULTS' option numbers");

extern "C" fn set_defaults() {
    for (option, value) in DEFAULTS {
        // SAFETY: writes mimalloc's static option table, before any thread.
        unsafe { mi::mi_option_set_default(option, value) }
    }
}

/// Before mimalloc's own constructor (priority 101 or none), which reads
/// the options and reserves its first memory.
#[used]
#[unsafe(link_section = ".init_array.00090")]
static BEFORE_MAIN: extern "C" fn() = set_defaults;

/// Hand this thread's free memory and ended threads' back to the system.
fn collect() {
    // SAFETY: works on the calling thread's heap and the shared arenas,
    // which mimalloc synchronises.
    unsafe { mi::mi_collect(true) }
}

/// Tell the engine, for the idle trim and `engine doctor`.
pub fn register() {
    engine_core::memory::set_allocator(engine_core::memory::Allocator {
        name: "mimalloc",
        collect,
    });
}
