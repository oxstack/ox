//! The activity sprite ticks eight times a second for as long as an agent works, so a tick
//! must not touch the heap. This binary counts every allocation of the process, which is why
//! it lives in its own test file.
//!
//! Only the measuring thread counts. The test harness's own threads allocate while a test
//! runs (#592: 4 allocations by other threads in 38 of 1000 local runs, none by this one).

use ox_desk_core::activity::{Ink, Scene, Stage};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Counting;

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    // A const initializer with no destructor: reading it never allocates.
    static MEASURING: Cell<bool> = const { Cell::new(false) };
}

fn count() {
    if MEASURING.try_with(Cell::get).unwrap_or(false) {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
    }
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count();
        unsafe { System.realloc(ptr, layout, size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

#[test]
fn stepping_and_drawing_a_stage_never_allocates() {
    let mut stages: [Stage; 18] = Scene::ALL.map(|scene| Stage::new(scene, 0x5eed));
    let mut quads = 0usize;
    let mut cells = 0i64;
    MEASURING.with(|measuring| measuring.set(true));
    let before = ALLOCATIONS.load(Ordering::Relaxed);
    for tick in 0..20_000u32 {
        for stage in &mut stages {
            stage.step();
            stage.draw(&mut |_, _, w, h, ink: Ink| {
                quads += 1;
                cells += i64::from(w * h) * i64::from(ink != Ink::Panel);
            });
        }
        // Scene changes park and resume acts and start sweeps; they must not allocate either.
        if tick % 97 == 0 {
            let next = Scene::ALL[(tick as usize / 97) % Scene::ALL.len()];
            stages[1].set_scene(next, u64::from(tick));
        }
        let _ = Stage::still(Scene::Thinking, u64::from(tick));
    }
    let after = ALLOCATIONS.load(Ordering::Relaxed);
    MEASURING.with(|measuring| measuring.set(false));
    assert!(quads > 0 && cells > 0);
    assert_eq!(after - before, 0, "{} allocations", after - before);
}
