//! What drawing a social card may allocate. A test binary of its own, with
//! one test, because it counts every allocation of the process.
#![cfg(feature = "cards")]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use engine_core::cards::{Request, Rgb, Spec, Text, draw};

struct Counting;
static NOW: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call goes to `System` unchanged; only sizes are counted.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        PEAK.fetch_max(NOW.fetch_add(l.size(), Relaxed) + l.size(), Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        NOW.fetch_sub(l.size(), Relaxed);
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

/// Draw one text at size 400 on a 1200 x 630 card: the most bytes held at
/// once beyond those held before, and the time.
fn cost(text: String, y: u32) -> (usize, Duration) {
    let spec = Spec {
        width: 1200,
        height: 630,
        background: Rgb(0, 0, 0),
        rects: vec![],
        texts: vec![Text {
            text,
            x: 20,
            y,
            width: 1100,
            size: 400.0,
            min_size: 400.0,
            max_lines: 1,
            color: Rgb(255, 255, 255),
        }],
    };
    let req = Request {
        rel: "a.png".into(),
        hash: spec.hash(),
        spec,
    };
    let before = NOW.load(Relaxed);
    PEAK.store(before, Relaxed);
    let start = Instant::now();
    draw(&req).unwrap();
    (PEAK.load(Relaxed) - before, start.elapsed())
}

#[test]
fn no_text_makes_a_card_expensive() {
    const MIB: usize = 1024 * 1024;
    // Inflate the font first: it is kept, and not part of a card's cost.
    cost("a".into(), 10);
    let (plain, _) = cost("a".into(), 10);
    // Pixels (2.2 MiB), the raster area (at most 2.9) and the PNG.
    for mark in ['\u{0301}', '\u{0323}', '\u{064E}', '\u{20DD}'] {
        let (peak, took) = cost(format!("a{}", mark.to_string().repeat(1999)), 10);
        assert!(peak < 10 * MIB, "{mark:?}: {peak} bytes");
        assert!(took < Duration::from_secs(10), "{mark:?}: {took:?}");
    }
    // Text below the card: no raster area at all.
    let (below, _) = cost("a".into(), 100_000);
    assert!(below < plain, "{below} bytes, {plain} on the card");
}
