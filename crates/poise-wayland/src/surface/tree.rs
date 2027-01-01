//! Pure: names no Wayland type.
//!
//! In which order the commits of surfaces count.
//!
//! ```text
//!              commit                 parent commits          nothing to wait for
//!   pending ──────────► held, if it ─────────────────► batch ─────────────────────► current
//!                       goes with its parent             │ ▲
//!                                                        ▼ │ `met`
//!                                                      waiting
//! ```
//!
//! A commit counts at once, unless
//! - its surface goes with its parent ([`Tree::set_sync`]). Then it is held until the parent commits;
//! - it has a reason to wait, a [`Wait`];
//! - an earlier commit of the same surface still waits.
//!
//! What a parent takes with it is one batch: all of it counts together, or waits together. What counts
//! is given out in [`Applied`], a parent before its children, and those from the bottom up. By then
//! all of it is current.
//!
//! Nothing uses this until #292.

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::mem;

use poise_types::SurfaceId;

/// What a commit carries. The tree knows nothing of it.
///
/// It holds only what the app said since its last commit, so a part that did not change is empty. Two
/// kinds of parts are in it. Some stay until the app changes them, such as the scale. Others count
/// once, such as damage.
pub(crate) trait Carried: Default + Debug {
    /// Of the parts that stay, what counts now.
    type Stays: Default + Debug;

    /// Put `later` on top: a part that stays replaces the one before, one that counts once is added
    /// to those before. What is left in `later` is cleared.
    fn put(&mut self, later: &mut Self);

    /// This counts from now on: put the parts that stay onto `stays`.
    fn stay(&self, stays: &mut Self::Stays);

    /// Make it empty. Its memory can be used again if this keeps it.
    fn clear(&mut self) {
        *self = Self::default();
    }
}

/// Why a commit does not count yet. The host says when that is over: [`Tree::met`]. That a surface
/// waits for its parent is no reason to give: the tree knows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Wait {
    /// For what the host knows by this number, such as the app's drawing.
    Fence(u64),
    /// For this time of the host's clock.
    Until(u64),
}

/// A surface in the order of its parent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Place {
    pub surface: SurfaceId,
    /// Where its corner is, from that of the parent.
    pub at: (i32, i32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    Above,
    Below,
}

/// The surface cannot go there: it has a parent, or would be below itself.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct NoParent;

/// The other surface is neither the parent nor another child of it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct NoNeighbour;

/// What one or more commits of a surface say.
#[derive(Debug, Default)]
struct Commit<X> {
    parts: X,
    /// Its children changed, and this is their new order.
    restacked: bool,
    order: Vec<Place>,
}

impl<X: Carried> Commit<X> {
    fn clear(&mut self) {
        self.parts.clear();
        self.restacked = false;
        self.order.clear();
    }
}

/// A list of commits. It keeps the memory of those that were in it.
#[derive(Debug)]
struct Commits<X> {
    /// The first `count` are in the list, the others are empty.
    all: Vec<(SurfaceId, Commit<X>)>,
    count: usize,
}

impl<X> Default for Commits<X> {
    fn default() -> Self {
        Self {
            all: Vec::new(),
            count: 0,
        }
    }
}

impl<X: Carried> Commits<X> {
    /// How many empty commits a list keeps for later.
    const SPARE: usize = 64;

    fn list(&self) -> &[(SurfaceId, Commit<X>)] {
        &self.all[..self.count]
    }

    fn list_mut(&mut self) -> &mut [(SurfaceId, Commit<X>)] {
        &mut self.all[..self.count]
    }

    /// Move `commit` to the end of the list. An empty one is left in its place.
    fn add(&mut self, surface: SurfaceId, commit: &mut Commit<X>) {
        if self.count == self.all.len() {
            self.all.push((surface, Commit::default()));
        }
        let slot = &mut self.all[self.count];
        slot.0 = surface;
        mem::swap(&mut slot.1, commit);
        self.count += 1;
    }

    fn remove(&mut self, surface: SurfaceId) {
        if let Some(at) = self.list().iter().position(|(s, _)| *s == surface) {
            self.all[at].1.clear();
            self.list_mut()[at..].rotate_left(1);
            self.count -= 1;
        }
    }

    /// The list is empty: each commit was cleared or moved away.
    fn emptied(&mut self) {
        self.count = 0;
        self.all.truncate(Self::SPARE);
    }
}

/// What counts since this was last read, in order. Commands add to it. Use one again and again: it
/// keeps its memory.
#[derive(Debug)]
pub(crate) struct Applied<X>(Commits<X>);

impl<X> Default for Applied<X> {
    fn default() -> Self {
        Self(Commits::default())
    }
}

impl<X: Carried> Applied<X> {
    /// Hand each commit to `each`, with whether the children of its surface changed: which there are,
    /// where, or in which order. What `each` leaves in it is dropped, so nothing counts twice.
    pub(crate) fn take(&mut self, mut each: impl FnMut(SurfaceId, &mut X, bool)) {
        for (surface, commit) in self.0.list_mut() {
            each(*surface, &mut commit.parts, commit.restacked);
            commit.clear();
        }
        self.0.emptied();
    }
}

/// Commits that count together.
#[derive(Debug)]
struct Batch<X> {
    commits: Commits<X>,
    waits: Vec<Wait>,
}

#[derive(Debug, Default)]
struct Node<X: Carried> {
    parent: Option<SurfaceId>,
    /// It goes with its parent. Says nothing without one.
    sync: bool,
    /// What the app said since its last commit.
    pending: X,
    /// Its children from the bottom up as the app wants them, with itself. Empty: never had one.
    next: Vec<Place>,
    /// `next` is not what was committed last.
    restacked: bool,
    /// Committed, and in no batch yet.
    held: Commit<X>,
    holds: bool,
    /// How many batches wait with a commit of it.
    waiting: u32,
    stays: X::Stays,
    /// What counts of `next`.
    order: Vec<Place>,
    /// It is in the set with this number: [`Tree::new_set`].
    set: u64,
}

/// All surfaces.
#[derive(Debug)]
pub(crate) struct Tree<X: Carried> {
    all: BTreeMap<SurfaceId, Node<X>>,
    /// The oldest first.
    waiting: Vec<Batch<X>>,
    /// The reasons of what is held.
    held: Vec<(SurfaceId, Wait)>,
    /// How many surfaces hold something.
    holding: usize,
    last_set: u64,
    /// The rest is memory to use again.
    spare: Vec<Batch<X>>,
    group: Vec<SurfaceId>,
    stack: Vec<SurfaceId>,
}

impl<X: Carried> Default for Tree<X> {
    fn default() -> Self {
        Self {
            all: BTreeMap::new(),
            waiting: Vec::new(),
            held: Vec::new(),
            holding: 0,
            last_set: 0,
            spare: Vec::new(),
            group: Vec::new(),
            stack: Vec::new(),
        }
    }
}

/// What a command is told of a surface that is not there changes nothing.
impl<X: Carried> Tree<X> {
    /// How many empty batches are kept for later.
    const SPARE: usize = 8;

    pub(crate) fn add(&mut self, surface: SurfaceId) {
        self.all.entry(surface).or_default();
    }

    /// `surface` is gone, with all that it said and that does not count yet. Its children have no
    /// parent then, so what was held for it counts now.
    pub(crate) fn remove(&mut self, surface: SurfaceId, applied: &mut Applied<X>) {
        self.leave_parent(surface);
        let Some(node) = self.all.remove(&surface) else {
            return;
        };
        self.held.retain(|(s, _)| *s != surface);
        self.holding -= usize::from(node.holds);
        if node.waiting > 0 {
            for batch in &mut self.waiting {
                batch.commits.remove(surface);
            }
        }
        let children = || {
            node.next
                .iter()
                .map(|p| p.surface)
                .filter(|s| *s != surface)
        };
        for child in children() {
            self.node(child).parent = None;
        }
        // First what waited only behind a commit of this surface: it is older.
        self.apply_ready(applied);
        for child in children() {
            self.release(child, applied);
        }
    }

    // What the app says, which counts from a commit on.

    /// What the next commit of `surface` carries.
    pub(crate) fn pending(&mut self, surface: SurfaceId) -> Option<&mut X> {
        Some(&mut self.all.get_mut(&surface)?.pending)
    }

    /// `child` becomes the top child of `parent` with the next commit of `parent`, and goes with it
    /// from now on.
    pub(crate) fn attach(&mut self, child: SurfaceId, parent: SurfaceId) -> Result<(), NoParent> {
        let free = self.all.get(&child).is_some_and(|c| c.parent.is_none());
        let mut above = Some(parent);
        while let Some(surface) = above {
            if surface == child {
                return Err(NoParent);
            }
            above = self.parent(surface);
        }
        if !free || !self.all.contains_key(&parent) {
            return Err(NoParent);
        }
        let node = self.node(child);
        node.parent = Some(parent);
        node.sync = true;
        let at = (0, 0);
        let node = self.node(parent);
        if node.next.is_empty() {
            node.next.push(Place {
                surface: parent,
                at,
            });
        }
        node.next.push(Place { surface: child, at });
        node.restacked = true;
        Ok(())
    }

    /// `child` has no parent any more, at once. So what was held for that counts now. Returns the
    /// parent that it had.
    pub(crate) fn detach(
        &mut self,
        child: SurfaceId,
        applied: &mut Applied<X>,
    ) -> Option<SurfaceId> {
        let parent = self.leave_parent(child)?;
        self.release(child, applied);
        Some(parent)
    }

    /// Whether `surface` goes with its parent. It does in any case if the parent goes with its own.
    /// At once: what was held for the parent counts now if it does not.
    pub(crate) fn set_sync(&mut self, surface: SurfaceId, sync: bool, applied: &mut Applied<X>) {
        let Some(node) = self.all.get_mut(&surface) else {
            return;
        };
        let was = mem::replace(&mut node.sync, sync);
        if was && !sync {
            self.release(surface, applied);
        }
    }

    /// `surface` goes to `at` with the next commit of its parent.
    pub(crate) fn move_to(&mut self, surface: SurfaceId, at: (i32, i32)) {
        let Some(parent) = self.parent(surface) else {
            return;
        };
        let parent = self.node(parent);
        for place in parent.next.iter_mut().filter(|p| p.surface == surface) {
            place.at = at;
        }
        parent.restacked = true;
    }

    /// `surface` goes next to `other` with the next commit of its parent.
    pub(crate) fn place(
        &mut self,
        surface: SurfaceId,
        side: Side,
        other: SurfaceId,
    ) -> Result<(), NoNeighbour> {
        let parent = self.parent(surface).ok_or(NoNeighbour)?;
        let parent = self.node(parent);
        let index = |order: &[Place], s| order.iter().position(|p| p.surface == s);
        if surface == other || index(&parent.next, other).is_none() {
            return Err(NoNeighbour);
        }
        let from = index(&parent.next, surface).ok_or(NoNeighbour)?;
        let place = parent.next.remove(from);
        let beside = index(&parent.next, other).ok_or(NoNeighbour)?;
        let to = beside + usize::from(side == Side::Above);
        parent.next.insert(to, place);
        parent.restacked = true;
        Ok(())
    }

    // What counts, and when.

    /// The app commits what it said of `surface`, which waits for all of `waits`. Name only what is
    /// not met yet. [`Self::met`] has to come for each, also when the surface is gone by then.
    pub(crate) fn commit(&mut self, surface: SurfaceId, waits: &[Wait], applied: &mut Applied<X>) {
        let Some(node) = self.all.get_mut(&surface) else {
            return;
        };
        if node.holds {
            node.held.parts.put(&mut node.pending);
            node.pending.clear();
        } else {
            node.holds = true;
            self.holding += 1;
            mem::swap(&mut node.held.parts, &mut node.pending);
        }
        if mem::take(&mut node.restacked) {
            node.held.restacked = true;
            node.held.order.clone_from(&node.next);
        }
        self.held.extend(waits.iter().map(|w| (surface, *w)));
        if !self.goes_with_parent(surface) {
            self.send(surface, applied);
        }
    }

    /// The reasons that `over` names are no more.
    pub(crate) fn met(&mut self, over: impl Fn(Wait) -> bool, applied: &mut Applied<X>) {
        self.held.retain(|(_, w)| !over(*w));
        for batch in &mut self.waiting {
            batch.waits.retain(|w| !over(*w));
        }
        self.apply_ready(applied);
    }

    /// What is waited for, in no order.
    pub(crate) fn waits(&self) -> impl Iterator<Item = Wait> {
        let held = self.held.iter().map(|(_, w)| *w);
        held.chain(self.waiting.iter().flat_map(|b| b.waits.iter().copied()))
    }

    // What there is.

    pub(crate) fn parent(&self, surface: SurfaceId) -> Option<SurfaceId> {
        self.all.get(&surface)?.parent
    }

    /// Whether the commits of `surface` are held until its parent commits.
    pub(crate) fn goes_with_parent(&self, mut surface: SurfaceId) -> bool {
        while let Some((node, parent)) = self.all.get(&surface).and_then(|n| Some((n, n.parent?))) {
            if node.sync {
                return true;
            }
            surface = parent;
        }
        false
    }

    /// Of the parts that stay, what counts of `surface` now.
    pub(crate) fn stays(&self, surface: SurfaceId) -> Option<&X::Stays> {
        Some(&self.all.get(&surface)?.stays)
    }

    /// What `read` finds in the newest of what the app said of `surface` and that does not count yet,
    /// committed or not. `None`: what counts now is the newest.
    pub(crate) fn newest<T>(
        &self,
        surface: SurfaceId,
        read: impl Fn(&X) -> Option<T>,
    ) -> Option<T> {
        let node = self.all.get(&surface)?;
        let waiting = || {
            let batches = self.waiting.iter().rev().filter(|_| node.waiting > 0);
            let mut commits = batches.flat_map(|b| b.commits.list());
            commits.find_map(|(s, c)| (*s == surface).then(|| read(&c.parts)).flatten())
        };
        read(&node.pending)
            .or_else(|| read(&node.held.parts))
            .or_else(waiting)
    }

    /// The children of `surface` that count now, from the bottom up, with the surface itself. Empty:
    /// it has none.
    pub(crate) fn order(&self, surface: SurfaceId) -> &[Place] {
        self.all.get(&surface).map_or(&[], |n| &n.order)
    }

    /// `root` and all below it that counts now, from the bottom up. `into` makes of what a surface has
    /// what its child gets, such as where that is.
    pub(crate) fn stacked<T>(
        &self,
        root: SurfaceId,
        top: T,
        mut into: impl FnMut(&T, SurfaceId, Place) -> T,
        mut each: impl FnMut(SurfaceId, &T),
    ) {
        if self.order(root).is_empty() {
            each(root, &top);
            return;
        }
        let mut stack = vec![(root, 0, top)];
        while let Some((surface, next, has)) = stack.last_mut() {
            let (surface, order) = (*surface, self.order(*surface));
            let place = order.get(*next).copied();
            *next += 1;
            match place {
                Some(place) if place.surface != surface => {
                    let given = into(has, surface, place);
                    stack.push((place.surface, 0, given));
                }
                Some(_) => each(surface, has),
                None => {
                    if order.is_empty() {
                        each(surface, has);
                    }
                    stack.pop();
                }
            }
        }
    }

    // How it works.

    /// A surface that is known to be there: a parent, a child, or one with a commit.
    fn node(&mut self, surface: SurfaceId) -> &mut Node<X> {
        self.all
            .get_mut(&surface)
            .expect("the tree names only surfaces that it has")
    }

    /// A surface is in the new set once its `set` is this number. So a set takes no memory.
    fn new_set(&mut self) -> u64 {
        self.last_set += 1;
        self.last_set
    }

    fn leave_parent(&mut self, child: SurfaceId) -> Option<SurfaceId> {
        let parent = self.all.get_mut(&child)?.parent.take()?;
        let node = self.node(parent);
        // Out of what waits too: it may get the same parent again, and would count too early.
        for order in [&mut node.next, &mut node.order, &mut node.held.order] {
            order.retain(|p| p.surface != child);
        }
        if node.waiting > 0 {
            let commits = self.waiting.iter_mut().flat_map(|b| b.commits.list_mut());
            for (_, commit) in commits.filter(|(s, _)| *s == parent) {
                commit.order.retain(|p| p.surface != child);
            }
        }
        Some(parent)
    }

    /// `surface` may have stopped to go with its parent, and with it children that do not say
    /// themselves that they do. What they hold for no parent any more counts.
    fn release(&mut self, surface: SurfaceId, applied: &mut Applied<X>) {
        if self.goes_with_parent(surface) {
            return;
        }
        let mut free = vec![surface];
        while let Some(surface) = free.pop() {
            if self.all[&surface].holds {
                self.send(surface, applied);
            }
            let children = self.all[&surface].next.iter().rev().map(|p| p.surface);
            free.extend(children.filter(|c| *c != surface && !self.all[c].sync));
        }
    }

    /// What `top` holds, and all that is held below it for it, becomes a batch. It counts now if
    /// nothing is in its way.
    fn send(&mut self, top: SurfaceId, applied: &mut Applied<X>) {
        self.group.clear();
        self.stack.clear();
        self.stack.push(top);
        let set = self.new_set();
        let mut waits = false;
        while let Some(surface) = self.stack.pop() {
            let node = self.all.get_mut(&surface).expect("a child is there");
            if node.holds {
                node.holds = false;
                self.holding -= 1;
                node.set = set;
                waits |= node.waiting > 0;
                self.group.push(surface);
            }
            // A window whose parts are still pays nothing for them.
            if self.holding == 0 {
                break;
            }
            let children = self.all[&surface].next.iter().rev().map(|p| p.surface);
            // Below a surface that goes with its parent, all do.
            let goes = |c: &SurfaceId| *c != surface && (surface != top || self.all[c].sync);
            self.stack.extend(children.filter(goes));
        }
        waits |= self.held.iter().any(|(s, _)| self.all[s].set == set);

        if !waits {
            for surface in &self.group {
                let node = self.all.get_mut(surface).expect("it holds a commit");
                apply(
                    *surface,
                    &mut node.stays,
                    &mut node.order,
                    &mut node.held,
                    applied,
                );
            }
            return;
        }
        let mut batch = self.spare.pop().unwrap_or_else(|| Batch {
            commits: Commits::default(),
            waits: Vec::new(),
        });
        for surface in &self.group {
            let node = self.all.get_mut(surface).expect("it holds a commit");
            node.waiting += 1;
            batch.commits.add(*surface, &mut node.held);
        }
        self.held.retain(|(surface, wait)| {
            let here = self.all[surface].set == set;
            if here {
                batch.waits.push(*wait);
            }
            !here
        });
        self.waiting.push(batch);
    }

    /// Apply the batches that have nothing to wait for, and none before them with the same surface.
    fn apply_ready(&mut self, applied: &mut Applied<X>) {
        let behind = self.new_set();
        let mut left = 0;
        for at in 0..self.waiting.len() {
            let batch = &mut self.waiting[at];
            let mut surfaces = batch.commits.list().iter().map(|(s, _)| s);
            let waits = !batch.waits.is_empty() || surfaces.any(|s| self.all[s].set == behind);
            let commits = batch.commits.list_mut();
            // One whose surfaces are all gone has nothing left to wait with.
            if waits && !commits.is_empty() {
                for (surface, _) in commits {
                    self.all.get_mut(surface).expect("it waits").set = behind;
                }
                self.waiting.swap(left, at);
                left += 1;
                continue;
            }
            for (surface, commit) in commits {
                let node = self.all.get_mut(surface).expect("it waits");
                node.waiting -= 1;
                apply(*surface, &mut node.stays, &mut node.order, commit, applied);
            }
            batch.commits.emptied();
            batch.waits.clear();
        }
        self.spare.extend(self.waiting.drain(left..));
        self.spare.truncate(Self::SPARE);
    }
}

/// `commit` counts from now on.
fn apply<X: Carried>(
    surface: SurfaceId,
    stays: &mut X::Stays,
    order: &mut Vec<Place>,
    commit: &mut Commit<X>,
    applied: &mut Applied<X>,
) {
    commit.parts.stay(stays);
    if commit.restacked {
        order.clone_from(&commit.order);
    }
    applied.0.add(surface, commit);
}

#[cfg(test)]
mod tests;
