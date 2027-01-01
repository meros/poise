//! `ext_session_lock_v1`.

use fussy::client::{A, RawClient};
use poise_types::{OutputId, SurfaceId};
use poise_wayland::{ClientEvent, LockEvent};

use crate::support::{Desk, orders, screen};

const SIZE: (u32, u32) = (1000, 500);

fn desk() -> Desk {
    let mut desk = Desk::new();
    desk.screens(&[screen(1)]);
    desk
}

fn ask(desk: &mut Desk, app: &mut RawClient) -> u32 {
    let manager = app.global("ext_session_lock_manager_v1");
    let lock = app.call(manager, "lock", vec![]);
    desk.roundtrip(app);
    lock
}

/// A lock screen that asked, was told that it holds, and has a surface without a size.
struct Locker {
    app: RawClient,
    lock: u32,
    output: u32,
    surface: u32,
    role: u32,
    id: SurfaceId,
}

fn surface_of(desk: &mut Desk) -> SurfaceId {
    match &desk.heard()[..] {
        [ClientEvent::Lock(LockEvent::Surface { surface, screen })] => {
            assert_eq!(*screen, Some(OutputId(1)));
            *surface
        }
        other => panic!("heard {other:?}"),
    }
}

impl Locker {
    fn on(desk: &mut Desk, mut app: RawClient) -> Self {
        let lock = ask(desk, &mut app);
        desk.heard();
        desk.host.clients.screens_covered();
        desk.roundtrip(&mut app);
        assert_eq!(app.count(lock, "locked"), 1);
        let output = app.global("wl_output");
        let surface = app.surface();
        let role = app.call(lock, "get_lock_surface", vec![A::O(surface), A::O(output)]);
        desk.roundtrip(&mut app);
        let id = surface_of(desk);
        Self {
            app,
            lock,
            output,
            surface,
            role,
            id,
        }
    }

    fn new(desk: &mut Desk) -> Self {
        let app = desk.app();
        Self::on(desk, app)
    }

    fn resize(&mut self, desk: &mut Desk, size: (u32, u32)) {
        desk.host.clients.resize_lock_surface(self.id, size);
        desk.roundtrip(&mut self.app);
    }

    fn sizes(&self) -> Vec<(u32, u32)> {
        let told = self.app.of(self.role, "configure");
        told.map(|e| (e.word(1), e.word(2))).collect()
    }

    fn attach(&mut self) {
        let buffer = self.app.buffer(10, 10, 0);
        let args = vec![A::O(buffer), A::I(0), A::I(0)];
        self.app.call(self.surface, "attach", args);
        self.app.call(self.surface, "commit", vec![]);
    }

    fn unlock(&mut self, desk: &mut Desk) {
        self.app.call(self.lock, "unlock_and_destroy", vec![]);
        desk.roundtrip(&mut self.app);
    }
}

fn asked(was_open: bool) -> ClientEvent {
    LockEvent::Asked { was_open }.into()
}

#[test]
fn from_the_request_to_the_unlock() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    assert!(!desk.host.clients.is_locked());
    let lock = ask(&mut desk, &mut app);
    assert_eq!(desk.heard(), [asked(true)]);
    let clients = &mut desk.host.clients;
    assert!(clients.is_locked() && clients.lock_waits() && !clients.lock_must_last());
    assert_eq!(app.count(lock, "locked"), 0, "a screen can show something");
    for _ in 0..2 {
        desk.host.clients.screens_covered();
        desk.roundtrip(&mut app);
        assert_eq!(app.count(lock, "locked"), 1);
    }
    let clients = &desk.host.clients;
    assert!(clients.is_locked() && !clients.lock_waits() && clients.lock_must_last());
    app.call(lock, "unlock_and_destroy", vec![]);
    desk.roundtrip(&mut app);
    assert_eq!(desk.heard(), [LockEvent::Unlocked.into()]);
    assert!(!desk.host.clients.is_locked());
    desk.crash(app);
    desk.is_as_new();
}

#[test]
fn no_app_in_a_sandbox_can_lock() {
    let mut desk = desk();
    let app = desk.sandboxed_app();
    assert!(!app.globals.contains_key("ext_session_lock_manager_v1"));
}

#[test]
fn a_size_is_told_once_and_answered() {
    let mut desk = desk();
    let mut l = Locker::new(&mut desk);
    assert_eq!(l.sizes(), []);
    l.resize(&mut desk, SIZE);
    l.resize(&mut desk, SIZE);
    assert_eq!(l.sizes(), [SIZE]);
    l.resize(&mut desk, (800, 400));
    assert_eq!(l.sizes(), [SIZE, (800, 400)]);
    desk.host.picture = (800, 400);
    l.attach();
    desk.roundtrip(&mut l.app);
}

/// Whoever comes second is turned down, and what it does then is nobody's concern.
#[test]
fn a_second_lock_is_turned_down_and_can_do_nothing() {
    let mut desk = desk();
    let mut first = Locker::new(&mut desk);
    let mut app = desk.app();
    let lock = ask(&mut desk, &mut app);
    assert_eq!(app.count(lock, "finished"), 1);
    let (output, surface) = (app.global("wl_output"), app.surface());
    for surface in [surface, app.surface()] {
        let args = vec![A::O(surface), A::O(output)];
        app.call(lock, "get_lock_surface", args);
        app.call(surface, "commit", vec![]);
    }
    desk.roundtrip(&mut app);
    assert_eq!(desk.heard(), []);
    app.call(lock, "destroy", vec![]);
    desk.roundtrip(&mut app);
    desk.crash(app);
    assert!(desk.host.clients.lock_must_last());

    let mut app = desk.app();
    let lock = ask(&mut desk, &mut app);
    app.call(lock, "unlock_and_destroy", vec![]);
    desk.refuses(&mut app, "ext_session_lock_v1 error 1");
    assert!(desk.host.clients.lock_must_last());
    first.unlock(&mut desk);
    assert!(!desk.host.clients.is_locked());
}

#[test]
fn a_lock_screen_that_dies_leaves_it_locked_for_the_next_one() {
    let mut desk = desk();
    for _ in 0..2 {
        let l = Locker::new(&mut desk);
        desk.crash(l.app);
        assert!(desk.host.clients.is_locked() && desk.host.clients.lock_must_last());
        desk.heard();
    }
    let mut app = desk.app();
    let lock = ask(&mut desk, &mut app);
    assert_eq!(desk.heard(), [asked(false)]);
    assert!(desk.host.clients.lock_must_last(), "the whole time");
    app.call(lock, "unlock_and_destroy", vec![]);
    desk.refuses(&mut app, "ext_session_lock_v1 error 1");
    assert!(desk.host.clients.lock_must_last());
    let mut l = Locker::new(&mut desk);
    l.unlock(&mut desk);
    assert!(!desk.host.clients.is_locked());
}

/// The mistake ends its connection and nothing else, and the next one need not wait.
#[test]
fn a_lock_screen_that_breaks_the_rules_is_replaced() {
    let mut desk = desk();
    let mut l = Locker::new(&mut desk);
    let mut next = desk.app();
    let manager = next.global("ext_session_lock_manager_v1");
    desk.roundtrip(&mut next);
    l.app.call(l.lock, "destroy", vec![]);
    desk.refuses(&mut l.app, "ext_session_lock_v1 error 0");
    let lock = next.call(manager, "lock", vec![]);
    desk.roundtrip(&mut next);
    assert_eq!(next.count(lock, "finished"), 0);
    desk.host.clients.screens_covered();
    desk.roundtrip(&mut next);
    assert_eq!(next.count(lock, "locked"), 1);
}

#[test]
fn a_lock_given_up_before_it_holds_stays_for_the_next_one() {
    let mut desk = desk();
    let mut app = desk.app();
    let lock = ask(&mut desk, &mut app);
    app.call(lock, "destroy", vec![]);
    desk.roundtrip(&mut app);
    assert!(desk.host.clients.is_locked());
    desk.host.clients.screens_covered();
    assert!(desk.host.clients.lock_must_last());
    let mut l = Locker::on(&mut desk, app);
    l.unlock(&mut desk);
    assert!(!desk.host.clients.is_locked());
}

#[test]
fn what_a_lock_surface_may_not_do() {
    type Mistake = fn(&mut Desk, &mut Locker);
    let all: &[(&str, Mistake)] = &[
        ("ext_session_lock_surface_v1 error 0", |_, l| {
            l.app.call(l.surface, "commit", vec![]);
        }),
        ("ext_session_lock_surface_v1 error 1", |desk, l| {
            l.resize(desk, SIZE);
            let args = vec![A::O(0), A::I(0), A::I(0)];
            l.app.call(l.surface, "attach", args);
            l.app.call(l.surface, "commit", vec![]);
        }),
        ("ext_session_lock_surface_v1 error 2", |desk, l| {
            l.resize(desk, (800, 500));
            l.attach();
        }),
        ("ext_session_lock_surface_v1 error 3", |_, l| {
            l.app.call(l.role, "ack_configure", vec![A::U(77)]);
        }),
        ("ext_session_lock_v1 error 3", |_, l| {
            let args = vec![A::O(l.app.surface()), A::O(l.output)];
            l.app.call(l.lock, "get_lock_surface", args);
        }),
        ("ext_session_lock_v1 error 0", |_, l| {
            l.app.call(l.lock, "destroy", vec![]);
        }),
    ];
    for (error, mistake) in all {
        let mut desk = desk();
        let mut l = Locker::new(&mut desk);
        mistake(&mut desk, &mut l);
        desk.refuses(&mut l.app, error);
        assert!(desk.host.clients.lock_must_last(), "{error}");
    }
}

/// It may not have heard yet that it is over.
#[test]
fn after_the_unlock_its_surfaces_are_nobodys_concern() {
    let mut desk = desk();
    let mut l = Locker::new(&mut desk);
    l.resize(&mut desk, SIZE);
    l.unlock(&mut desk);
    desk.host.picture = (1, 1);
    l.attach();
    l.app.call(l.role, "ack_configure", vec![A::U(77)]);
    desk.roundtrip(&mut l.app);
}

/// A change of scale: the picture for the old size may come until the new one is answered.
#[test]
fn a_picture_has_the_size_that_was_answered_last() {
    let mut desk = desk();
    let mut l = Locker::new(&mut desk);
    l.resize(&mut desk, SIZE);
    l.app.polite = false;
    l.resize(&mut desk, (800, 400));
    l.attach();
    desk.roundtrip(&mut l.app);
    let serial = l.app.of(l.role, "configure").last().expect("two").word(0);
    l.app.call(l.role, "ack_configure", vec![A::U(serial)]);
    l.attach();
    desk.refuses(&mut l.app, "ext_session_lock_surface_v1 error 2");
}

/// Its surface, what makes it a lock surface, and the lock, in any order: the host hears of one end
/// at most, and nothing stays.
#[test]
fn what_it_has_can_go_in_any_order() {
    for order in orders() {
        let mut desk = desk();
        let mut app = desk.app();
        let lock = ask(&mut desk, &mut app);
        let (output, surface) = (app.global("wl_output"), app.surface());
        let args = vec![A::O(surface), A::O(output)];
        let role = app.call(lock, "get_lock_surface", args);
        desk.roundtrip(&mut app);
        desk.heard();
        for object in order.map(|i| [surface, role, lock][i]) {
            app.call(object, "destroy", vec![]);
            desk.roundtrip(&mut app);
        }
        let ends = desk.heard().len();
        // Without its surface, the host knows from that.
        let surface_first = order.iter().position(|i| *i == 0) < order.iter().position(|i| *i == 1);
        assert_eq!(ends, usize::from(!surface_first), "{order:?}");
        assert!(desk.host.clients.is_locked());
    }
}

/// The surface is a lock surface again before the app destroys what it was first.
#[test]
fn the_end_of_an_older_role_does_not_end_the_newer_one() {
    let mut desk = desk();
    desk.screens(&[screen(1), screen(2)]);
    let mut l = Locker::new(&mut desk);
    let second = l.app.globals["wl_output"][1];
    let output = l.app.bind("wl_output", second.0, second.1);
    let args = vec![A::O(l.surface), A::O(output)];
    let newer = l.app.call(l.lock, "get_lock_surface", args);
    l.app.call(l.role, "destroy", vec![]);
    desk.roundtrip(&mut l.app);
    let surface = l.id;
    let screen = Some(OutputId(2));
    assert_eq!(
        desk.heard(),
        [LockEvent::Surface { surface, screen }.into()]
    );
    l.role = newer;
    l.resize(&mut desk, SIZE);
    assert_eq!(l.sizes(), [SIZE]);
}

/// The app names a screen that has just gone: it hears a size all the same, if the host says one.
#[test]
fn a_surface_for_a_screen_that_has_gone() {
    let mut desk = desk();
    let mut app = desk.app();
    let lock = ask(&mut desk, &mut app);
    desk.heard();
    let (output, surface) = (app.global("wl_output"), app.surface());
    desk.roundtrip(&mut app);
    desk.screens(&[]);
    app.call(lock, "get_lock_surface", vec![A::O(surface), A::O(output)]);
    desk.roundtrip(&mut app);
    let surface = desk.only_surface();
    let none = LockEvent::Surface {
        surface,
        screen: None,
    };
    assert_eq!(desk.heard(), [none.into()]);
}

// ── After another Poise ──────────────────────────────────────────────────

#[test]
fn a_lock_that_held_is_for_who_had_it() {
    let mut desk = desk();
    desk.host.clients.inherit_lock(true);
    let owner = desk.app();
    let owner_id = desk.last_app();
    let mut thief = desk.app();
    let thief_id = desk.last_app();
    desk.host.clients.expect_back(owner_id.clone(), true);
    desk.host.clients.expect_back(thief_id, false);
    let lock = ask(&mut desk, &mut thief);
    assert_eq!(thief.count(lock, "finished"), 1);
    assert_eq!(desk.heard(), []);

    let mut owner = owner;
    let lock = ask(&mut desk, &mut owner);
    assert_eq!(owner.count(lock, "locked"), 1, "it was all the time");
    assert!(!desk.host.clients.lock_waits());
    desk.host.clients.is_back(&owner_id);
    desk.host.clients.all_are_back();
    assert!(!desk.host.clients.end_unclaimed_lock());
    owner.call(lock, "unlock_and_destroy", vec![]);
    desk.roundtrip(&mut owner);
    assert!(!desk.host.clients.is_locked());
}

/// The lock screen did not outlive the switch: the session stays locked, and any other can take over.
#[test]
fn a_lock_whose_owner_does_not_come_back_is_anybodys() {
    let mut desk = desk();
    desk.host.clients.inherit_lock(true);
    let gone = desk.app();
    desk.host.clients.expect_back(desk.last_app(), true);
    desk.crash(gone);
    desk.host.clients.all_are_back();
    assert!(!desk.host.clients.end_unclaimed_lock());
    assert!(desk.host.clients.lock_must_last());
    let mut app = desk.app();
    let lock = ask(&mut desk, &mut app);
    assert_eq!(app.count(lock, "locked"), 1);
}

#[test]
fn a_lock_that_was_only_asked_for_opens_if_nobody_comes() {
    let mut desk = desk();
    desk.host.clients.inherit_lock(false);
    assert!(desk.host.clients.is_locked() && !desk.host.clients.lock_must_last());
    assert!(desk.host.clients.end_unclaimed_lock());
    assert!(!desk.host.clients.is_locked());
}

/// The host answers for an app that is on its way back. The pictures that it drew for the last Poise
/// may have any size, until it answers this one itself.
#[test]
fn pictures_from_before_may_have_another_size() {
    let mut desk = desk();
    desk.host.clients.inherit_lock(true);
    let app = desk.app();
    let id = desk.last_app();
    desk.host.clients.expect_back(id.clone(), true);
    let mut l = Locker::on(&mut desk, app);
    l.resize(&mut desk, (800, 400));
    l.attach();
    desk.roundtrip(&mut l.app);
    desk.host.clients.is_back(&id);
    l.attach();
    desk.roundtrip(&mut l.app);
    l.resize(&mut desk, (900, 450));
    l.attach();
    desk.refuses(&mut l.app, "ext_session_lock_surface_v1 error 2");
    assert!(desk.host.clients.lock_must_last());
}
