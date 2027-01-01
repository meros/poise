//! What a commit asks of memory. Each is a limit: a commit at each refresh must cost nothing here.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use super::*;

struct Counting;

#[global_allocator]
static COUNTING: Counting = Counting;

thread_local! {
    static COUNT: Cell<u64> = const { Cell::new(0) };
}

// SAFETY: forwards everything to `System`; counting does not allocate.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = COUNT.try_with(|count| count.set(count.get() + 1));
        // SAFETY: same contract as the caller's.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        // SAFETY: same contract as the caller's.
        unsafe { System.dealloc(at, layout) }
    }
}

/// How often `frame` asks for memory once it has run a few times. The default `realloc` asks through
/// `alloc`.
fn allocations(mut frame: impl FnMut()) -> u64 {
    for _ in 0..8 {
        frame();
    }
    let before = COUNT.get();
    for _ in 0..100 {
        frame();
    }
    COUNT.get() - before
}

/// A window of `count` surfaces.
fn window(count: u64) -> App {
    let mut app = App::default();
    app.tree.add(WINDOW);
    for part in 2..=count {
        app.tree.add(SurfaceId(part));
        app.tree.attach(SurfaceId(part), WINDOW).unwrap();
    }
    app
}

fn draw(app: &mut App, surface: SurfaceId, waits: &[Wait]) {
    let pending = app.tree.pending(surface).unwrap();
    pending.stays = Some(1);
    pending.once.extend([1, 2]);
    app.tree.commit(surface, waits, &mut app.applied);
}

fn read(app: &mut App) -> usize {
    let mut count = 0;
    app.applied.take(|_, _, _| count += 1);
    count
}

#[test]
fn the_count_sees_memory() {
    assert_eq!(allocations(|| drop(Box::new(1))), 100);
}

#[test]
fn a_commit_that_waits_for_nothing_takes_no_memory() {
    for count in [1, 10, 40] {
        let mut app = window(count);
        let alone = allocations(|| {
            draw(&mut app, WINDOW, &[]);
            assert_eq!(read(&mut app), 1);
        });
        assert_eq!(alone, 0, "{count} surfaces, the window alone");
        let all = allocations(|| {
            for surface in (1..=count).rev() {
                draw(&mut app, SurfaceId(surface), &[]);
            }
            assert_eq!(read(&mut app) as u64, count);
        });
        assert_eq!(all, 0, "{count} surfaces, all of them");
    }
}

/// An app that draws with the GPU waits with each commit.
#[test]
fn nor_does_one_that_waits_once_others_did() {
    for count in [1, 10, 40] {
        let mut app = window(count);
        let all = allocations(|| {
            for surface in (1..=count).rev() {
                draw(&mut app, SurfaceId(surface), &[Wait::Fence(surface)]);
            }
            draw(&mut app, WINDOW, &[Wait::Until(5)]);
            assert_eq!(read(&mut app), 0);
            app.tree.met(|_| true, &mut app.applied);
            assert_eq!(read(&mut app) as u64, count + 1);
        });
        assert_eq!(all, 0, "{count} surfaces");
    }
}

/// A browser moves the picture of a video with each step of scrolling.
#[test]
fn nor_does_a_part_that_moves() {
    let mut app = window(10);
    let mut x = 0;
    let moves = allocations(|| {
        x += 1;
        app.tree.move_to(PART, (x, 0));
        draw(&mut app, WINDOW, &[]);
        assert_eq!(read(&mut app), 1);
    });
    assert_eq!(moves, 0);
    assert_eq!(app.tree.order(WINDOW)[1].at, (x, 0));
}
