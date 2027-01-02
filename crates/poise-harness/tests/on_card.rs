//! A whole Poise on a fake card with two screens: from an app's request down to the call to the
//! kernel, in the test's own time.

use std::time::Duration;

use poise_harness::common::run;
use poise_harness::on_card::{OnCard, ThreeBuffers};
use poise_kms::fake::Odd;

const HOUR: Duration = Duration::from_secs(3600);

#[test]
fn both_screens_light_up() {
    let on = OnCard::start();
    for port in ["DP-1", "DP-2"] {
        let seen = on.seen(port).expect("a lit screen");
        assert_eq!((seen.size, seen.link_good), ((1024, 768), true), "{port}");
        assert!(!seen.layers.is_empty(), "{port} shows nothing");
    }
    let names: Vec<String> = on.get_outputs().into_iter().map(|o| o.name).collect();
    assert_eq!(names, ["DP-1", "DP-2"]);
}

/// A frame for a screen is one commit, an app is asked for its next picture once a refresh, and a
/// desktop that rests asks nothing of the kernel.
#[test]
fn each_picture_of_an_app_is_one_commit() {
    let on = OnCard::start();
    let mut app = on.window("app");
    on.refresh(3);
    let before = on.stage.card().calls();
    for _ in 0..20 {
        on.draws_again(&mut app, 1);
    }
    let after = on.stage.card().calls();
    assert_eq!(after.commits - before.commits, 20);
    assert_eq!(
        after.tests, before.tests,
        "a frame like the last one needs no test"
    );
    assert_eq!(
        after.framebuffers, before.framebuffers,
        "the buffers are there already"
    );

    on.refresh(3);
    let before = on.stage.card().calls();
    on.stage.advance(HOUR);
    assert_eq!(
        on.stage.card().calls(),
        before,
        "nothing changed in an hour"
    );
}

/// Under the lock the desktop's memory goes, and with dark screens their own buffers too.
fn lock_until_all_is_freed(on: &OnCard) {
    let released = on.drawn.now().released;
    let locker = on.lock();
    on.stage.advance(Duration::from_secs(20));
    let now = on.drawn.now().released;
    assert!(now > released, "the hidden desktop keeps its memory");

    run(on, "output * power off");
    on.refresh(2);
    let dark = on.seen("DP-1").is_none() && on.seen("DP-2").is_none();
    assert!(dark, "a screen is lit");
    on.stage.advance(Duration::from_secs(20));
    assert_eq!(
        on.stage.memory().alive(),
        0,
        "dark screens keep their buffers"
    );

    run(on, "output * power on");
    on.until("both screens are lit", || {
        on.seen("DP-1").is_some() && on.seen("DP-2").is_some()
    });
    on.refresh(3);
    locker.unlock();
    on.refresh(3);
}

#[test]
fn an_app_draws_on_after_a_lock_that_freed_its_desktop() {
    let on = OnCard::start();
    let mut app = on.window("app");
    lock_until_all_is_freed(&on);
    app.turn();
    on.draws_again(&mut app, 2);
    for _ in 0..10 {
        on.draws_again(&mut app, 1);
    }
    let drawn = on.drawn.now();
    assert_eq!(
        drawn.without_picture, 0,
        "a window was drawn without its picture"
    );
    assert!(!drawn.last.is_empty(), "the window is not drawn");
}

/// There is no memory for a dark screen's new buffers at first. It lights up once there is.
#[test]
fn a_screen_that_finds_no_memory_lights_up_later() {
    let on = OnCard::start();
    let mut app = on.window("app");
    run(&on, "output * power off");
    on.stage.advance(Duration::from_secs(20));
    assert_eq!(on.stage.memory().alive(), 0, "the buffers were not freed");
    let made = on.stage.memory().made().len();
    on.stage.memory().set_left(Some(0));
    run(&on, "output * power on");
    on.refresh(3);
    assert!(on.seen("DP-1").is_none() && on.seen("DP-2").is_none());
    assert_eq!(on.stage.memory().made().len(), made);
    on.stage.memory().set_left(None);
    on.until("both screens are lit", || {
        on.seen("DP-1").is_some() && on.seen("DP-2").is_some()
    });
    app.turn();
    on.draws_again(&mut app, 2);
    assert_eq!(on.drawn.now().without_picture, 0);
}

/// The same for an app that stops for good when one buffer does not come back: in a small window,
/// which Poise draws, and in one that fills the screen, whose buffers the card shows itself.
#[test]
fn an_app_with_three_buffers_draws_on_after_such_a_lock() {
    for (size, before) in [((400, 300), None), ((1024, 768), Some("fullscreen enable"))] {
        let on = OnCard::start();
        let mut app = ThreeBuffers::open(&on, "chrome", size);
        before.into_iter().for_each(|command| run(&on, command));
        app.draws_in(&on, 5);
        let frames = on.drawn.now().frames;
        assert!(app.draws_in(&on, 20) >= 19, "{size:?}: before the lock");
        let drew = on.drawn.now().frames > frames;
        assert_eq!(drew, before.is_none(), "{size:?}: whether Poise draws it");
        lock_until_all_is_freed(&on);
        app.draws_in(&on, 3);
        assert!(app.draws_in(&on, 20) >= 19, "{size:?}: after it");
        assert_eq!(on.drawn.now().without_picture, 0, "{size:?}");
    }
}

/// The card shows its buffers itself, and the new ones change nothing in sight: only what the app
/// cuts off. It still gets the old ones back.
#[test]
fn an_app_that_changes_nothing_in_sight_draws_on() {
    let on = OnCard::start();
    let mut app = ThreeBuffers::open(&on, "chrome", (1024, 768));
    run(&on, "fullscreen enable");
    app.draws_in(&on, 5);
    let frames = on.drawn.now().frames;
    app.only_unseen = true;
    let drew = app.draws_in(&on, 20);
    assert!(drew >= 19, "{drew} pictures in 20 refreshes");
    assert_eq!(on.drawn.now().frames, frames, "Poise draws it");
}

/// It draws also while the lock hides it, on a desktop whose memory was freed.
#[test]
fn an_app_that_draws_under_the_lock_draws_on_after_it() {
    let on = OnCard::start();
    let mut app = ThreeBuffers::open(&on, "chrome", (400, 300));
    app.draws_in(&on, 20);
    let locker = on.lock();
    for _ in 0..30 {
        on.stage.advance(Duration::from_secs(1));
        app.turn();
    }
    locker.unlock();
    app.draws_in(&on, 3);
    assert!(app.draws_in(&on, 20) >= 19, "after the lock");
    assert_eq!(on.drawn.now().without_picture, 0);
}

/// Another session has the card meanwhile, and a picture was on its way that never came on the
/// screen. Poise asks the card nothing, and lights the screens at once when it is back.
#[test]
fn an_app_draws_on_after_another_session() {
    let on = OnCard::start();
    let mut app = on.window("app");
    on.refresh(3);
    for _ in 0..2 {
        on.stage.card().odd_flip(Odd::Never);
    }
    app.draw(0xff88_8888);
    app.turn();
    on.stage.switch_away();
    let away = on.stage.card().calls();
    app.draw(0xff00_ff00);
    app.turn();
    on.stage.advance(Duration::from_secs(60));
    assert_eq!(on.stage.card().calls(), away, "the card is not ours");
    // The other session turned the screens off when it ended.
    let card = on.stage.card();
    for port in ["DP-1", "DP-2"] {
        let screen = card.screen_of(card.connector(port)).expect("lit");
        card.meddle(screen, "ACTIVE", 0);
    }

    on.stage.switch_back();
    on.refresh(5);
    let lit = on.seen("DP-1").is_some() && on.seen("DP-2").is_some();
    assert!(lit, "a screen stays dark");
    app.turn();
    for _ in 0..10 {
        on.draws_again(&mut app, 2);
    }
}
