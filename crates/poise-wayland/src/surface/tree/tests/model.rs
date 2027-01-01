//! Any steps of an app and of the host, in the tree and in a model of it.
//!
//! The model keeps each commit as it came and merges none before it counts. After each step it looks
//! through all of them for what counts by now. It asks of each commit which parent it waits for, where
//! the tree asks of a parent what it takes along.

use std::collections::{BTreeMap, BTreeSet};

use proptest::collection::SizeRange;
use proptest::prelude::*;
use proptest::strategy::ValueTree;

use super::*;

/// To sort them.
fn number(wait: &Wait) -> (bool, u64) {
    match wait {
        Wait::Fence(fence) => (false, *fence),
        Wait::Until(time) => (true, *time),
    }
}

/// How many surfaces live at a time.
const SURFACES: usize = 8;

/// The numbers choose among what there is.
#[derive(Debug, Clone)]
enum Step {
    Add,
    Remove(usize),
    Attach(usize, usize),
    Detach(usize),
    Sync(usize, bool),
    Move(usize, i32),
    Place(usize, bool, usize),
    Stay(usize),
    Once(usize),
    Commit(usize, Vec<Reason>),
    /// A fence that somebody waits for is done.
    Fence(usize),
    /// The clock goes to the next time that somebody waits for.
    Clock,
}

#[derive(Debug, Clone)]
enum Reason {
    Fence,
    Until(u64),
}

fn steps(count: impl Into<SizeRange>) -> impl Strategy<Value = Vec<Step>> {
    let surface = || 0..SURFACES;
    let reason = prop_oneof![
        3 => Just(Reason::Fence),
        1 => (1..20u64).prop_map(Reason::Until),
    ];
    let reasons = prop_oneof![
        6 => Just(Vec::new()),
        1 => prop::collection::vec(reason, 1..3),
    ];
    let step = prop_oneof![
        3 => Just(Step::Add),
        2 => surface().prop_map(Step::Remove),
        6 => (surface(), surface()).prop_map(|(a, b)| Step::Attach(a, b)),
        2 => surface().prop_map(Step::Detach),
        4 => (surface(), any::<bool>()).prop_map(|(a, sync)| Step::Sync(a, sync)),
        3 => (surface(), 0..100).prop_map(|(a, x)| Step::Move(a, x)),
        3 => (surface(), any::<bool>(), surface()).prop_map(|(a, up, b)| Step::Place(a, up, b)),
        6 => surface().prop_map(Step::Stay),
        6 => surface().prop_map(Step::Once),
        20 => (surface(), reasons).prop_map(|(a, reasons)| Step::Commit(a, reasons)),
        6 => (0..8usize).prop_map(Step::Fence),
        3 => Just(Step::Clock),
    ];
    prop::collection::vec(step, count)
}

#[derive(Debug, Clone, Default)]
struct Surface {
    parent: Option<SurfaceId>,
    sync: bool,
    stays: Option<u32>,
    once: Vec<u32>,
    next: Vec<Place>,
    restacked: bool,
    now: Option<u32>,
    order: Vec<Place>,
}

#[derive(Debug, Clone)]
struct Record {
    surface: SurfaceId,
    stays: Option<u32>,
    once: Vec<u32>,
    order: Option<Vec<Place>>,
    waits: Vec<Wait>,
}

/// A surface, what stays, what counts once, and whether its children changed.
type Told = (SurfaceId, Option<u32>, Vec<u32>, bool);

#[derive(Debug, Default)]
struct Model {
    all: BTreeMap<SurfaceId, Surface>,
    /// In no batch yet.
    loose: Vec<Record>,
    /// Each batch with its reasons, in the order in which they were sent.
    sent: Vec<(Vec<Record>, Vec<Wait>)>,
    done: BTreeSet<u64>,
    now: u64,
    told: Vec<Told>,
}

impl Model {
    fn is_over(&self, wait: Wait) -> bool {
        match wait {
            Wait::Fence(fence) => self.done.contains(&fence),
            Wait::Until(time) => time <= self.now,
        }
    }

    fn goes_with_parent(&self, surface: SurfaceId) -> bool {
        let surface = &self.all[&surface];
        surface
            .parent
            .is_some_and(|p| surface.sync || self.goes_with_parent(p))
    }

    /// Whether what `surface` committed counts with a commit of `top`.
    fn counts_with(&self, surface: SurfaceId, top: SurfaceId) -> bool {
        surface == top
            || self.all[&surface].parent.is_some_and(|parent| {
                if parent == top {
                    self.all[&surface].sync
                } else {
                    self.counts_with(parent, top)
                }
            })
    }

    /// `top` and all below it, a parent first.
    fn family(&self, top: SurfaceId) -> Vec<SurfaceId> {
        let children = self.all[&top]
            .next
            .iter()
            .map(|p| p.surface)
            .filter(|s| *s != top);
        let below = children.flat_map(|child| self.family(child));
        std::iter::once(top).chain(below).collect()
    }

    fn send(&mut self, top: SurfaceId) {
        let mut batch = Vec::new();
        for surface in self.family(top) {
            if self.counts_with(surface, top) {
                batch.extend(self.loose.extract_if(.., |r| r.surface == surface));
            }
        }
        let waits = batch.iter().flat_map(|r| r.waits.clone()).collect();
        self.sent.push((batch, waits));
    }

    /// Send what is loose for no parent any more.
    fn release(&mut self, top: SurfaceId) {
        for surface in self.family(top) {
            let holds = self.loose.iter().any(|r| r.surface == surface);
            if holds && !self.goes_with_parent(surface) {
                self.send(surface);
            }
        }
    }

    fn leave_parent(&mut self, child: SurfaceId) {
        let Some(parent) = self.all.get_mut(&child).unwrap().parent.take() else {
            return;
        };
        let surface = self.all.get_mut(&parent).unwrap();
        surface.next.retain(|p| p.surface != child);
        surface.order.retain(|p| p.surface != child);
        let sent = self.sent.iter_mut().flat_map(|(batch, _)| batch);
        for record in self
            .loose
            .iter_mut()
            .chain(sent)
            .filter(|r| r.surface == parent)
        {
            if let Some(order) = &mut record.order {
                order.retain(|p| p.surface != child);
            }
        }
    }

    fn remove(&mut self, surface: SurfaceId) {
        self.leave_parent(surface);
        let children = self.all.remove(&surface).unwrap().next;
        self.loose.retain(|r| r.surface != surface);
        for (batch, _) in &mut self.sent {
            batch.retain(|r| r.surface != surface);
        }
        let children = || children.iter().map(|p| p.surface).filter(|s| *s != surface);
        for child in children() {
            self.all.get_mut(&child).unwrap().parent = None;
        }
        for child in children() {
            self.release(child);
        }
    }

    /// Apply the first batch that can go, until none can.
    fn apply(&mut self) {
        self.sent.retain(|(batch, _)| !batch.is_empty());
        let can_go = |at: usize| {
            let (batch, waits) = &self.sent[at];
            let mut before = self.sent[..at].iter().flat_map(|(batch, _)| batch);
            waits.iter().all(|w| self.is_over(*w))
                && before.all(|b| batch.iter().all(|r| r.surface != b.surface))
        };
        let Some(at) = (0..self.sent.len()).find(|at| can_go(*at)) else {
            return;
        };
        for record in self.sent.remove(at).0 {
            let surface = self.all.get_mut(&record.surface).unwrap();
            surface.now = record.stays.or(surface.now);
            let restacked = record.order.is_some();
            surface.order = record.order.unwrap_or(std::mem::take(&mut surface.order));
            match self.told.last_mut() {
                // Commits of one batch come as one. Two batches never are beside each other with the
                // same surface here: see `told`.
                Some((last, stays, once, changed)) if *last == record.surface => {
                    *stays = record.stays.or(*stays);
                    once.extend(record.once);
                    *changed |= restacked;
                }
                _ => self
                    .told
                    .push((record.surface, record.stays, record.once, restacked)),
            }
        }
        // Keeps the batches apart.
        self.told.push((SurfaceId(0), None, Vec::new(), false));
        self.apply();
    }

    fn told(&mut self) -> Vec<Told> {
        self.apply();
        self.told.retain(|(surface, ..)| *surface != SurfaceId(0));
        std::mem::take(&mut self.told)
    }

    /// The reasons that are not over, of commits that are still there.
    fn waits(&self) -> Vec<Wait> {
        let loose = self.loose.iter().flat_map(|r| &r.waits);
        let sent = self.sent.iter().flat_map(|(_, waits)| waits);
        let mut waits: Vec<Wait> = loose.chain(sent).copied().collect();
        waits.retain(|w| !self.is_over(*w));
        waits.sort_by_key(number);
        waits
    }

    fn newest(&self, surface: SurfaceId) -> Option<u32> {
        let sent = self.sent.iter().flat_map(|(batch, _)| batch);
        let committed = sent.chain(&self.loose).filter(|r| r.surface == surface);
        let committed = committed.filter_map(|r| r.stays).next_back();
        self.all[&surface].stays.or(committed)
    }
}

#[derive(Default)]
struct Both {
    tree: Tree<Said>,
    applied: Applied<Said>,
    model: Model,
    /// Surfaces, fences, and what apps say are numbers that never come twice.
    last: u32,
    counted: Counted,
}

/// That the steps reach what is hard.
#[derive(Debug, Default)]
struct Counted {
    applied: usize,
    /// At one step, for a fence or a time.
    later: usize,
    with_a_part: usize,
    for_no_parent: usize,
}

impl Both {
    fn number(&mut self) -> u32 {
        self.last += 1;
        self.last
    }

    fn step(&mut self, step: &Step) {
        let there: Vec<SurfaceId> = self.model.all.keys().copied().collect();
        let count = there.len();
        let one = |n: &usize| there.get(n % count.max(1)).copied();
        match step {
            Step::Add if count < SURFACES => {
                let surface = SurfaceId(u64::from(self.number()));
                self.tree.add(surface);
                self.model.all.insert(surface, Surface::default());
            }
            Step::Add => {}
            Step::Fence(n) => {
                let fences = self.model.waits().into_iter();
                let fences: Vec<u64> = fences
                    .filter_map(|w| match w {
                        Wait::Fence(fence) => Some(fence),
                        Wait::Until(_) => None,
                    })
                    .collect();
                if let Some(fence) = fences.get(n % fences.len().max(1)) {
                    self.model.done.insert(*fence);
                    self.tree
                        .met(|w| w == Wait::Fence(*fence), &mut self.applied);
                }
            }
            Step::Clock => {
                let times = self.tree.waits().filter_map(|w| match w {
                    Wait::Until(time) => Some(time),
                    Wait::Fence(_) => None,
                });
                if let Some(next) = times.min() {
                    self.model.now = next;
                    let over = |w| matches!(w, Wait::Until(time) if time <= next);
                    self.tree.met(over, &mut self.applied);
                }
            }
            Step::Attach(a, b) => {
                let (Some(child), Some(parent)) = (one(a), one(b)) else {
                    return;
                };
                let fits = self.model.all[&child].parent.is_none()
                    && !self.model.family(child).contains(&parent);
                assert_eq!(self.tree.attach(child, parent).is_ok(), fits);
                if fits {
                    let surface = self.model.all.get_mut(&child).unwrap();
                    (surface.parent, surface.sync) = (Some(parent), true);
                    let surface = self.model.all.get_mut(&parent).unwrap();
                    let at = (0, 0);
                    if surface.next.is_empty() {
                        surface.next.push(Place {
                            surface: parent,
                            at,
                        });
                    }
                    surface.next.push(Place { surface: child, at });
                    surface.restacked = true;
                }
            }
            Step::Place(a, above, b) => {
                let (Some(surface), Some(other)) = (one(a), one(b)) else {
                    return;
                };
                let side = if *above { Side::Above } else { Side::Below };
                let placed = self.tree.place(surface, side, other).is_ok();
                let parent = self.model.all[&surface].parent;
                let fits = surface != other
                    && parent.is_some()
                    && (parent == Some(other) || parent == self.model.all[&other].parent);
                assert_eq!(placed, fits);
                if fits {
                    let parent = self.model.all.get_mut(&parent.unwrap()).unwrap();
                    let place = *parent.next.iter().find(|p| p.surface == surface).unwrap();
                    let others = parent.next.iter().filter(|p| p.surface != surface);
                    let next = others.flat_map(|p| match (p.surface == other, above) {
                        (true, true) => vec![*p, place],
                        (true, false) => vec![place, *p],
                        _ => vec![*p],
                    });
                    parent.next = next.collect();
                    parent.restacked = true;
                }
            }
            Step::Remove(a)
            | Step::Detach(a)
            | Step::Sync(a, _)
            | Step::Move(a, _)
            | Step::Stay(a)
            | Step::Once(a)
            | Step::Commit(a, _) => {
                if let Some(surface) = one(a) {
                    self.step_of(surface, step);
                }
            }
        }
    }

    fn step_of(&mut self, surface: SurfaceId, step: &Step) {
        let number = self.number();
        let model = self.model.all.get_mut(&surface).unwrap();
        match step {
            Step::Remove(_) => {
                self.tree.remove(surface, &mut self.applied);
                self.model.remove(surface);
            }
            Step::Detach(_) => {
                let parent = model.parent;
                assert_eq!(self.tree.detach(surface, &mut self.applied), parent);
                self.model.leave_parent(surface);
                self.model.release(surface);
            }
            Step::Sync(_, sync) => {
                self.tree.set_sync(surface, *sync, &mut self.applied);
                model.sync = *sync;
                self.model.release(surface);
            }
            Step::Move(_, x) => {
                self.tree.move_to(surface, (*x, 0));
                if let Some(parent) = model.parent {
                    let parent = self.model.all.get_mut(&parent).unwrap();
                    let mut places = parent.next.iter_mut();
                    places.find(|p| p.surface == surface).unwrap().at = (*x, 0);
                    parent.restacked = true;
                }
            }
            Step::Stay(_) => {
                self.tree.pending(surface).unwrap().stays = Some(number);
                model.stays = Some(number);
            }
            Step::Once(_) => {
                self.tree.pending(surface).unwrap().once.push(number);
                model.once.push(number);
            }
            Step::Commit(_, reasons) => {
                let now = self.model.now;
                let waits = reasons.iter().map(|reason| match reason {
                    Reason::Fence => {
                        self.last += 1;
                        Wait::Fence(u64::from(self.last))
                    }
                    Reason::Until(time) => Wait::Until(now + time),
                });
                let waits: Vec<Wait> = waits.collect();
                self.tree.commit(surface, &waits, &mut self.applied);
                let restacked = std::mem::take(&mut model.restacked);
                let record = Record {
                    surface,
                    stays: model.stays.take(),
                    once: std::mem::take(&mut model.once),
                    order: restacked.then(|| model.next.clone()),
                    waits,
                };
                self.model.loose.push(record);
                if !self.model.goes_with_parent(surface) {
                    self.model.send(surface);
                }
            }
            _ => unreachable!("not of one surface"),
        }
    }

    fn compare(&mut self, step: &Step) {
        let mut told: Vec<Told> = Vec::new();
        self.applied.take(|surface, said, restacked| {
            told.push((surface, said.stays, said.once.clone(), restacked));
        });
        assert_eq!(told, self.model.told(), "told");
        self.count(step, &told);

        for (surface, model) in &self.model.all {
            assert_eq!(self.tree.parent(*surface), model.parent, "parent");
            assert_eq!(self.tree.stays(*surface), Some(&model.now), "stays");
            assert_eq!(self.tree.order(*surface), model.order, "order");
            let newest = self.tree.newest(*surface, |said| said.stays);
            assert_eq!(newest, self.model.newest(*surface), "newest");
        }
        let mut waits: Vec<Wait> = self.tree.waits().collect();
        waits.sort_by_key(number);
        assert_eq!(waits, self.model.waits(), "waits");
    }

    fn count(&mut self, step: &Step, told: &[Told]) {
        let some = usize::from(!told.is_empty());
        self.counted.applied += told.len();
        self.counted.with_a_part += usize::from(told.len() > 1);
        match step {
            Step::Fence(_) | Step::Clock => self.counted.later += some,
            Step::Commit(..) => {}
            _ => self.counted.for_no_parent += some,
        }
    }

    /// Everything is over, and each parent commits. Then nothing may be left.
    fn finish(&mut self) {
        self.model.now = u64::MAX;
        for wait in self.model.waits() {
            if let Wait::Fence(fence) = wait {
                self.model.done.insert(fence);
            }
        }
        self.tree.met(|_| true, &mut self.applied);
        self.compare(&Step::Clock);
        let all: Vec<SurfaceId> = self.model.all.keys().copied().collect();
        for surface in all {
            if !self.model.goes_with_parent(surface) {
                self.step_of(surface, &Step::Commit(0, Vec::new()));
                self.compare(&Step::Clock);
            }
        }
        assert!(self.model.loose.is_empty() && self.model.sent.is_empty());
        assert!(self.tree.waiting.is_empty() && self.tree.held.is_empty());
        assert_eq!(self.tree.holding, 0);
        assert!(self.tree.all.values().all(|n| !n.holds && n.waiting == 0));
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(4096))]

    /// A million steps in all: 250 in each case, more or less.
    #[test]
    fn the_tree_does_what_the_model_does(steps in steps(0..=500)) {
        let mut both = Both::default();
        for step in &steps {
            both.step(step);
            both.compare(step);
        }
        both.finish();
    }
}

/// Else the test above could pass because nothing ever waited.
#[test]
fn the_steps_reach_what_is_hard() {
    let mut runner = proptest::test_runner::TestRunner::deterministic();
    let mut both = Both::default();
    for step in &steps(20_000).new_tree(&mut runner).unwrap().current() {
        both.step(step);
        both.compare(step);
    }
    both.finish();
    let counted = &both.counted;
    assert!(counted.applied > 2000, "{counted:?}");
    assert!(counted.later > 200, "{counted:?}");
    assert!(counted.with_a_part > 200, "{counted:?}");
    assert!(counted.for_no_parent > 100, "{counted:?}");
}
