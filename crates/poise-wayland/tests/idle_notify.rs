//! `ext_idle_notify_v1`. Who is due when is tested in `idle_notify/waits.rs`; here is what an app
//! sees of it.

use fussy::client::{A, RawClient};

use crate::support::{Desk, orders};

const MINUTE: u32 = 60_000;

fn wait(app: &mut RawClient, request: &str, time: u32) -> u32 {
    let seat = app.global("wl_seat");
    let notifier = app.global("ext_idle_notifier_v1");
    app.call(notifier, request, vec![A::U(time), A::O(seat)])
}

/// How often `object` was told that the user is idle, and that it is over.
fn told(app: &RawClient, object: u32) -> (usize, usize) {
    (app.count(object, "idled"), app.count(object, "resumed"))
}

/// Poise's loop: it sleeps until somebody is due, or until `now`.
fn sleep_until(desk: &mut Desk, now: u64) -> u32 {
    let mut wakeups = 0;
    while let Some(due) = desk.host.clients.next_idle().filter(|due| *due <= now) {
        desk.host.now = due.max(desk.host.now);
        desk.host.clients.tell_idle(desk.host.now);
        wakeups += 1;
    }
    desk.host.now = now;
    wakeups
}

#[test]
fn an_evening_at_the_desk() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let dim = wait(&mut app, "get_idle_notification", 5 * MINUTE);
    let lock = wait(&mut app, "get_idle_notification", 10 * MINUTE);
    let hands = wait(&mut app, "get_input_idle_notification", 5 * MINUTE);
    desk.roundtrip(&mut app);
    let minute = u64::from(MINUTE);

    // The user works for two hours, and nobody wakes up for it.
    for at in 0..120 {
        assert_eq!(sleep_until(&mut desk, at * minute), 0);
        desk.host.clients.user_acted(desk.host.now);
    }
    // Then a film for two hours, a cup of tea, and a key.
    desk.host.clients.keep_awake(true, desk.host.now);
    assert_eq!(sleep_until(&mut desk, 240 * minute), 1);
    desk.roundtrip(&mut app);
    assert_eq!((told(&app, dim), told(&app, hands)), ((0, 0), (1, 0)));
    desk.host.clients.keep_awake(false, desk.host.now);
    assert_eq!(sleep_until(&mut desk, 249 * minute), 1);
    desk.host.clients.user_acted(desk.host.now);
    desk.roundtrip(&mut app);
    assert_eq!((told(&app, dim), told(&app, lock)), ((1, 1), (0, 0)));
    assert_eq!(told(&app, hands), (1, 1));

    // The night.
    assert_eq!(sleep_until(&mut desk, 1000 * minute), 2);
    desk.roundtrip(&mut app);
    assert_eq!((told(&app, dim), told(&app, lock)), ((2, 1), (1, 0)));
    // A film that starts by itself lights the screen, and is no hand.
    desk.host.clients.keep_awake(true, desk.host.now);
    desk.roundtrip(&mut app);
    assert_eq!((told(&app, dim), told(&app, lock)), ((2, 2), (1, 1)));
    assert_eq!(told(&app, hands), (2, 1));
}

#[test]
fn the_time_counts_from_the_request() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    desk.host.now = 7_000;
    let object = wait(&mut app, "get_idle_notification", 500);
    let at_once = wait(&mut app, "get_idle_notification", 0);
    let never = wait(&mut app, "get_idle_notification", u32::MAX);
    desk.roundtrip(&mut app);
    assert_eq!(desk.host.clients.next_idle(), Some(7_000));
    desk.host.clients.tell_idle(7_000);
    assert_eq!(desk.host.clients.next_idle(), Some(7_500));
    desk.host.clients.tell_idle(7_500);
    desk.roundtrip(&mut app);
    assert_eq!((told(&app, object), told(&app, at_once)), ((1, 0), (1, 0)));
    assert_eq!(told(&app, never), (0, 0));
}

#[test]
fn the_objects_go_in_any_order() {
    let mut desk = Desk::new();
    for order in orders() {
        let mut app = desk.app();
        let (seat, notifier) = (app.global("wl_seat"), app.global("ext_idle_notifier_v1"));
        let object = wait(&mut app, "get_idle_notification", 0);
        desk.roundtrip(&mut app);
        desk.host.clients.tell_idle(desk.host.now);
        for at in order {
            let end = ["release", "destroy", "destroy"][at];
            app.call([seat, notifier, object][at], end, vec![]);
            desk.roundtrip(&mut app);
            desk.host.clients.user_acted(desk.host.now);
            desk.host.clients.tell_idle(desk.host.now);
        }
        desk.is_as_new();
    }
    let mut app = desk.app();
    wait(&mut app, "get_idle_notification", 0);
    desk.roundtrip(&mut app);
    desk.crash(app);
    assert_eq!(desk.host.clients.next_idle(), None);
    desk.is_as_new();
}
