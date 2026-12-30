//! The buffers that a screen or a window is drawn into in turn.
//!
//! Made from Smithay's `backend/allocator/swapchain.rs`,
//! © 2017 Victor Berger and Victoria Brekenfeld, MIT (`vendor/smithay/LICENSE.txt`).

use std::io;
use std::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::SeqCst};

use crate::{Fourcc, Layouts, Modifier};

/// Makes buffers: GBM, and memory in tests.
pub trait Allocator {
    type Buffer;

    /// A buffer of `size`, in one of `modifiers`.
    ///
    /// # Errors
    ///
    /// The driver takes none of them, or has no memory left.
    fn create_buffer(
        &mut self,
        size: (u32, u32),
        fourcc: Fourcc,
        modifiers: &[Modifier],
    ) -> io::Result<Self::Buffer>;
}

/// One is shown, one waits for its refresh, one is drawn, and one is spare.
const SLOTS: usize = 4;

#[derive(Debug)]
struct Kept<B> {
    buffer: B,
    in_use: AtomicBool,
    /// How many frames ago it was submitted, or how many it has waited for its first.
    frames: AtomicU8,
    /// Whether it holds the picture of that frame.
    known: AtomicBool,
}

/// A buffer of a [`Swapchain`], which nobody else gets until this is dropped.
#[derive(Debug)]
pub struct Slot<B>(Arc<Kept<B>>);

impl<B> Deref for Slot<B> {
    type Target = B;

    fn deref(&self) -> &B {
        &self.0.buffer
    }
}

impl<B> Drop for Slot<B> {
    fn drop(&mut self) {
        self.0.in_use.store(false, SeqCst);
    }
}

/// Up to four buffers, made when they are needed and used again.
///
/// Each frame: [`acquire`](Self::acquire), [`begin`](Self::begin), draw, and
/// [`submitted`](Self::submitted) when it is on its way to the screen. Keep the [`Slot`] for as long
/// as somebody reads the buffer.
#[derive(Debug)]
pub struct Swapchain<A: Allocator> {
    allocator: A,
    size: (u32, u32),
    layouts: Layouts,
    /// Which of the layouts' steps the buffers are made with.
    step: usize,
    slots: [Option<Arc<Kept<A::Buffer>>>; SLOTS],
    /// A frame began that was not submitted.
    begun: bool,
}

impl<A: Allocator> Swapchain<A> {
    pub fn new(allocator: A, size: (u32, u32), layouts: Layouts) -> Self {
        Self {
            allocator,
            size,
            layouts,
            step: 0,
            slots: Default::default(),
            begun: false,
        }
    }

    /// The next buffer to draw into. `None` while all four are in use.
    ///
    /// # Errors
    ///
    /// A new buffer was needed and there is none. Later it may work again.
    pub fn acquire(&mut self) -> io::Result<Option<Slot<A::Buffer>>> {
        let mut empty = None;
        for slot in &mut self.slots {
            match slot {
                Some(kept) if !kept.in_use.swap(true, SeqCst) => {
                    return Ok(Some(Slot(kept.clone())));
                }
                Some(_) => {}
                None => empty = empty.or(Some(slot)),
            }
        }
        let Some(empty) = empty else {
            return Ok(None);
        };
        let modifiers = &self.layouts.steps()[self.step];
        let buffer = self
            .allocator
            .create_buffer(self.size, self.layouts.fourcc(), modifiers)?;
        let kept = empty.insert(Arc::new(Kept {
            buffer,
            in_use: AtomicBool::new(true),
            frames: AtomicU8::new(0),
            known: AtomicBool::new(false),
        }));
        Ok(Some(Slot(kept.clone())))
    }

    /// Call it before each time something is drawn into `slot`. Returns how many frames old its
    /// picture is, 0 when all of it must be drawn.
    ///
    /// Whoever draws counts this as a frame. If the one before was not submitted, the counts no longer
    /// agree, and nobody knows what is in the buffer that it went into: then all of them are 0.
    pub fn begin(&mut self, slot: &Slot<A::Buffer>) -> u8 {
        if std::mem::replace(&mut self.begun, true) {
            self.forget_contents();
        }
        let kept = &slot.0;
        if kept.known.load(SeqCst) {
            kept.frames.load(SeqCst)
        } else {
            0
        }
    }

    /// The frame in `slot` is on its way to the screen.
    pub fn submitted(&mut self, slot: &Slot<A::Buffer>) {
        self.begun = false;
        // Not one from before a change of size or format: the others are new since.
        let ours = |kept: &Arc<_>| Arc::ptr_eq(kept, &slot.0);
        if !self.slots.iter().flatten().any(ours) {
            return;
        }
        for kept in &mut self.slots {
            let Some(other) = kept.as_ref().filter(|kept| !ours(kept)) else {
                continue;
            };
            match other.frames.load(SeqCst).checked_add(1) {
                Some(frames) => other.frames.store(frames, SeqCst),
                // Long not needed: its memory is free again.
                None => *kept = None,
            }
        }
        slot.0.frames.store(1, SeqCst);
        slot.0.known.store(true, SeqCst);
    }

    /// All of the next frame in each buffer is drawn.
    pub fn forget_contents(&self) {
        for kept in self.slots.iter().flatten() {
            kept.known.store(false, SeqCst);
        }
    }

    /// Lets the buffers go. One in use stays until its [`Slot`] is dropped.
    pub fn free_buffers(&mut self) {
        self.slots = Default::default();
    }

    /// New buffers if the size is another.
    pub fn resize(&mut self, size: (u32, u32)) {
        if self.size != size {
            self.size = size;
            self.free_buffers();
        }
    }

    /// New buffers if the format or what is offered to the allocator is another. A screen that
    /// refused the best layouts of one format gets those of the other as plain.
    pub fn set_layouts(&mut self, layouts: &Layouts) {
        let step = self.step.min(layouts.steps().len() - 1);
        let now = (self.fourcc(), self.modifiers());
        if now != (layouts.fourcc(), &layouts.steps()[step]) {
            self.free_buffers();
        }
        self.step = step;
        self.layouts = layouts.clone();
    }

    /// The card refused these buffers: new ones in plainer layouts. Returns `false` when there are
    /// none plainer, and starts with the best again.
    pub fn plainer(&mut self) -> bool {
        self.free_buffers();
        let more = self.step + 1 < self.layouts.steps().len();
        self.step = if more { self.step + 1 } else { 0 };
        more
    }

    /// The best layouts again: what was refused may work now.
    pub fn start_with_the_best(&mut self) {
        if self.step != 0 {
            self.step = 0;
            self.free_buffers();
        }
    }

    /// Whether the card refused better layouts than these.
    #[must_use]
    pub const fn is_plainer(&self) -> bool {
        self.step > 0
    }

    #[must_use]
    pub const fn fourcc(&self) -> Fourcc {
        self.layouts.fourcc()
    }

    /// What the allocator is offered.
    #[must_use]
    pub fn modifiers(&self) -> &[Modifier] {
        &self.layouts.steps()[self.step]
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::{Format, FormatSet};

    const SIZE: (u32, u32) = (64, 32);
    const TILED: Modifier = Modifier::I915_x_tiled;
    const PACKED: Modifier = Modifier::I915_y_tiled_ccs;

    /// Buffers in memory, as many as `left`.
    struct Memory {
        left: usize,
        made: Vec<((u32, u32), Fourcc, Vec<Modifier>)>,
        alive: Arc<()>,
    }

    /// What the test draws into, and its share of `Memory::alive`.
    type Picture = (std::sync::Mutex<Vec<u32>>, Arc<()>);

    impl Allocator for Memory {
        type Buffer = Picture;

        fn create_buffer(
            &mut self,
            size: (u32, u32),
            fourcc: Fourcc,
            modifiers: &[Modifier],
        ) -> io::Result<Picture> {
            self.left = self.left.checked_sub(1).ok_or(io::ErrorKind::OutOfMemory)?;
            self.made.push((size, fourcc, modifiers.to_vec()));
            Ok((std::sync::Mutex::default(), self.alive.clone()))
        }
    }

    impl Swapchain<Memory> {
        fn alive(&self) -> usize {
            Arc::strong_count(&self.allocator.alive) - 1
        }

        /// Draws and submits a frame. Returns the age it was drawn with.
        fn frame(&mut self) -> u8 {
            let slot = self.acquire().expect("memory").expect("a free buffer");
            let age = self.begin(&slot);
            self.submitted(&slot);
            age
        }
    }

    fn layouts(fourcc: Fourcc, modifiers: &[Modifier]) -> Layouts {
        let formats = modifiers.iter().map(|&modifier| Format {
            code: fourcc,
            modifier,
        });
        let formats: FormatSet = formats.collect();
        Layouts::for_format(fourcc, &formats, &formats).expect("layouts")
    }

    fn swapchain(left: usize) -> Swapchain<Memory> {
        let memory = Memory {
            left,
            made: Vec::new(),
            alive: Arc::new(()),
        };
        let all = [PACKED, TILED, Modifier::Linear, Modifier::Invalid];
        Swapchain::new(memory, SIZE, layouts(Fourcc::Xrgb8888, &all))
    }

    #[test]
    fn four_buffers_and_no_more() {
        let mut chain = swapchain(9);
        let slots: Vec<_> = (0..4).map(|_| chain.acquire().unwrap().unwrap()).collect();
        assert!(chain.acquire().unwrap().is_none(), "all in use");
        drop(slots);
        assert!(chain.acquire().unwrap().is_some());
        assert_eq!((chain.alive(), chain.allocator.made.len()), (4, 4));
    }

    #[test]
    fn a_failed_allocation_takes_no_place() {
        let mut chain = swapchain(1);
        let first = chain.acquire().unwrap().unwrap();
        for _ in 0..9 {
            let err = chain.acquire().expect_err("no memory left");
            assert_eq!(err.kind(), io::ErrorKind::OutOfMemory);
        }
        chain.allocator.left = 3;
        let rest: Vec<_> = (0..3).map(|_| chain.acquire().unwrap().unwrap()).collect();
        assert!(chain.acquire().unwrap().is_none());
        drop((first, rest));
    }

    #[test]
    fn a_plainer_step_has_new_buffers_and_loses_none_in_use() {
        let mut chain = swapchain(9);
        let shown = chain.acquire().unwrap().unwrap();
        chain.submitted(&shown);
        drop(chain.acquire().unwrap());
        assert_eq!(chain.alive(), 2);
        assert!(!chain.is_plainer());

        assert!(chain.plainer() && chain.is_plainer());
        assert_eq!(chain.alive(), 1, "the one on the screen stays");
        assert_eq!(chain.frame(), 0, "nothing is in the new one");
        drop(shown);
        assert_eq!(chain.alive(), 1, "and goes when the screen has another");

        for _ in 0..2 {
            assert!(chain.plainer());
            chain.frame();
        }
        assert!(!chain.plainer(), "nothing is plainer than the driver's own");
        chain.frame();
        let offered: Vec<_> = chain.allocator.made.iter().map(|m| m.2.clone()).collect();
        let best = vec![TILED, PACKED, Modifier::Linear];
        let steps = [
            best.clone(),
            best.clone(),
            vec![TILED, Modifier::Linear],
            vec![Modifier::Linear],
            vec![Modifier::Invalid],
            best,
        ];
        assert_eq!(offered, steps);
    }

    #[test]
    fn another_format_starts_as_plain_as_this_one_is() {
        let mut chain = swapchain(9);
        let sdr = chain.layouts.clone();
        let hdr = layouts(Fourcc::Xrgb2101010, &[PACKED, TILED, Modifier::Linear]);
        assert!(chain.plainer());
        chain.set_layouts(&hdr);
        assert_eq!(chain.fourcc(), Fourcc::Xrgb2101010);
        assert_eq!(chain.modifiers(), [TILED, Modifier::Linear]);
        // The last step of one that has fewer.
        let linear = layouts(Fourcc::Xrgb8888, &[Modifier::Linear]);
        assert!(chain.plainer());
        chain.set_layouts(&linear);
        assert_eq!(chain.modifiers(), [Modifier::Linear]);

        chain.set_layouts(&sdr);
        chain.frame();
        chain.set_layouts(&sdr);
        chain.start_with_the_best();
        assert_eq!(chain.alive(), 1, "nothing changed");
        assert!(chain.plainer());
        chain.frame();
        chain.start_with_the_best();
        assert_eq!((chain.alive(), chain.is_plainer()), (0, false));
    }

    #[test]
    fn another_size_has_new_buffers() {
        let mut chain = swapchain(9);
        let old = chain.acquire().unwrap().unwrap();
        chain.resize(SIZE);
        assert_eq!(chain.alive(), 1);
        chain.resize((32, 64));
        chain.begin(&old);
        // Drawn before, submitted after: it says nothing about the new ones.
        chain.submitted(&old);
        assert_eq!(chain.frame(), 0);
        assert_eq!(chain.allocator.made[1].0, (32, 64));
    }

    #[test]
    fn a_buffer_that_is_long_not_needed_goes() {
        let mut chain = swapchain(9);
        drop((chain.acquire().unwrap(), chain.acquire().unwrap()));
        assert_eq!(chain.alive(), 2);
        for _ in 0..300 {
            chain.frame();
        }
        assert_eq!(chain.alive(), 1);
    }

    #[derive(Debug, Clone, Copy)]
    enum Step {
        /// Shown, and the one that was shown is free.
        Shown,
        /// Drawn, and the card refused it.
        Refused,
        /// The card refused its planes: drawn again, and shown.
        Twice,
        /// The renderer stopped halfway.
        Halfway,
        /// A frame that found nothing to draw.
        Dropped,
        Plainer,
    }

    fn steps() -> impl Strategy<Value = Vec<(Step, bool)>> {
        use Step::{Dropped, Halfway, Plainer, Refused, Shown, Twice};
        let step = prop_oneof![
            6 => Just(Shown),
            1 => prop::sample::select(vec![Refused, Twice, Halfway, Dropped, Plainer]),
        ];
        prop::collection::vec((step, any::<bool>()), 1..60)
    }

    proptest! {
        /// A renderer that draws only what changed, as Poise's do: what this frame changed, and what
        /// the `age - 1` frames changed that it drew before. Frame `n` changes one place, and what
        /// was not shown is changed with the next. Whatever fails between, each picture that is
        /// shown is whole.
        #[test]
        fn a_shown_picture_is_whole(steps in steps()) {
            let mut chain = swapchain(usize::MAX);
            let mut truth = Vec::new();
            let mut pending = Vec::new();
            let mut drawn: Vec<Vec<usize>> = Vec::new();
            let (mut shown, mut waits) = (None, None);
            for (n, (step, keeps)) in steps.into_iter().enumerate() {
                let place = n % 7;
                truth.resize(7, 0);
                truth[place] = n as u32 + 1;
                pending.push(place);
                let slot = chain.acquire().unwrap().expect("at most two are in use");
                let mut draw = |chain: &mut Swapchain<Memory>, halfway| {
                    let age = usize::from(chain.begin(&slot));
                    let mut picture = slot.0.buffer.0.lock().unwrap();
                    if age == 0 || age - 1 > drawn.len() {
                        picture.clone_from(&truth);
                        if halfway {
                            picture.fill(u32::MAX);
                        }
                    } else {
                        let before = drawn.iter().rev().take(age - 1).flatten();
                        for &place in pending.iter().chain(before) {
                            picture[place] = if halfway { u32::MAX } else { truth[place] };
                        }
                    }
                    if !halfway {
                        drawn.push(pending.clone());
                    }
                };
                match step {
                    Step::Dropped => continue,
                    Step::Plainer => {
                        chain.plainer();
                        continue;
                    }
                    Step::Halfway => {
                        draw(&mut chain, true);
                        continue;
                    }
                    Step::Refused => {
                        draw(&mut chain, false);
                        continue;
                    }
                    Step::Twice => {
                        draw(&mut chain, false);
                        draw(&mut chain, false);
                    }
                    Step::Shown => draw(&mut chain, false),
                }
                chain.submitted(&slot);
                prop_assert_eq!(&*slot.0.buffer.0.lock().unwrap(), &truth);
                pending.clear();
                // Two or three buffers in turn.
                shown = if keeps { waits.take() } else { None };
                waits = Some(slot);
            }
            drop((shown, waits));
        }
    }
}
