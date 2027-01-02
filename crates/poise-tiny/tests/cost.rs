//! What a commit and a motion of the pointer ask of memory, with nothing else around them. Each is a limit.
//! `just baseline` counts the instructions.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use crate::rounds::Rounds;

struct Counting;

#[global_allocator]
static COUNTING: Counting = Counting;

thread_local! {
    static COUNT: Cell<u64> = const { Cell::new(0) };
}

// SAFETY: forwards everything to `System`; counting does not allocate.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, memory: Layout) -> *mut u8 {
        let _ = COUNT.try_with(|count| count.set(count.get() + 1));
        // SAFETY: same contract as the caller's.
        unsafe { System.alloc(memory) }
    }

    unsafe fn dealloc(&self, at: *mut u8, memory: Layout) {
        // SAFETY: same contract as the caller's.
        unsafe { System.dealloc(at, memory) }
    }
}

/// How often the compositor asks for memory in a round, once it has run a few times.
fn count(mut round: impl FnMut(&mut dyn FnMut(bool))) -> u64 {
    let (mut total, mut before) = (0, 0);
    for n in 0..108 {
        round(&mut |starts| {
            if starts {
                before = COUNT.get();
            } else if n >= 8 {
                total += COUNT.get() - before;
            }
        });
    }
    total / 100
}

#[test]
fn a_commit_and_a_motion() {
    let mut rounds = Rounds::new();
    let commit = count(|watch| rounds.commit(watch));
    let motion = count(|watch| rounds.motion(watch));
    assert!(commit <= 10, "a commit: {commit}");
    assert!(motion <= 4, "a motion: {motion}");
}
