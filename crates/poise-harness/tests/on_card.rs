//! A whole Poise on a fake card with two screens: from an app's request down to the call to the
//! kernel, in the test's own time.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use poise_buffer::Fourcc;
use poise_harness::HeadlessCompositor;
use poise_harness::common::run;
use poise_harness::on_card::{OnCard, ThreeBuffers};
use poise_kms::fake::{Driver, FakeCard, Odd};
use rustix::io::Errno;

/// The whole of `DP-1`.
const SCREEN: (u32, u32) = (1024, 768);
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

/// The kernel says that it is busy, and takes the frame at the next try. Poise waits for that try and
/// for the refresh, and does not go round and round meanwhile, which the stage would not let pass.
#[test]
fn a_busy_card_does_not_keep_the_loop_going() {
    let on = OnCard::start();
    let mut app = on.window("app");
    on.refresh(3);
    for times in 1..4 {
        for _ in 0..times {
            on.stage.card().refuse_next(Errno::BUSY);
        }
        on.draws_again(&mut app, times + 2);
        on.refresh(5);
    }
    for _ in 0..10 {
        on.draws_again(&mut app, 1);
    }
}

/// Each kind of driver that is known to refuse something: both screens get a picture, and so do a
/// window, an app that fills the screen and a video on top of one.
#[test]
fn every_driver_shows_what_apps_draw() {
    for driver in Driver::ALL {
        let card = FakeCard::with_driver(driver);
        let on = OnCard::start_with(card, HeadlessCompositor::plain_config());
        let lit = |what: &str| {
            for port in ["DP-1", "DP-2"] {
                let seen = on.seen(port);
                let seen = seen.unwrap_or_else(|| panic!("{driver:?}, {what}: {port} is dark"));
                assert!(!seen.layers.is_empty(), "{driver:?}, {what}: {port}");
            }
        };
        lit("at the start");
        let mut app = on.window("app");
        for _ in 0..10 {
            on.draws_again(&mut app, 1);
        }
        lit("a window");
        let mut app = ThreeBuffers::open(&on, "chrome", SCREEN);
        run(&on, "fullscreen enable");
        app.draws_in(&on, 5);
        let drew = app.draws_in(&on, 20);
        assert!(drew >= 19, "{driver:?}: {drew} fullscreen pictures");
        lit("fullscreen");
        run(&on, "workspace 5");
        let mut app = ThreeBuffers::open_video(&on, "video", SCREEN, (1024, 576));
        run(&on, "fullscreen enable");
        app.draws_in(&on, 5);
        let drew = app.draws_in(&on, 20);
        assert!(drew >= 19, "{driver:?}: {drew} pictures of a video");
        lit("a video");
        assert_eq!(on.drawn.now().without_picture, 0, "{driver:?}");
    }
}

/// The card shows a video on a layer of its own, then refuses that half way. Every picture is shown
/// all the same, the card is not asked again for each of them, and the layer comes back.
#[test]
fn a_video_goes_on_when_its_layer_is_refused() {
    let on = OnCard::start();
    let mut video = ThreeBuffers::open_video(&on, "video", SCREEN, (1024, 576));
    run(&on, "fullscreen enable");
    let on_a_layer = || {
        let layers = on.seen("DP-1").expect("lit").layers;
        layers.iter().any(|l| l.format.code == Fourcc::Nv12)
    };
    video.draws_in(&on, 5);
    assert!(on_a_layer(), "the card shows the video itself");
    let before = on.stage.card().calls();
    assert!(video.draws_in(&on, 20) >= 19);
    let after = on.stage.card().calls();
    let drawn = on.drawn.now().last.len();
    assert_eq!(drawn, 1, "the window without its video");
    assert_eq!(
        (after.commits - before.commits, after.tests),
        (20, before.tests)
    );

    let refuses = Arc::new(AtomicBool::new(true));
    let now = Arc::clone(&refuses);
    on.stage.card().rule(move |attempt| {
        let mut layers = attempt.screens.iter().flat_map(|s| &s.layers);
        let video = layers.any(|l| l.format.code == Fourcc::Nv12);
        (video && now.load(Ordering::Relaxed)).then_some(Errno::INVAL)
    });
    let before = on.stage.card().calls();
    assert!(video.draws_in(&on, 50) >= 49);
    let asked = on.stage.card().calls().commits - before.commits;
    assert!(
        (51..=53).contains(&asked),
        "{asked} commits for 50 pictures"
    );
    assert!(!on_a_layer());
    assert_eq!(on.drawn.now().last.len(), 2, "the video is not drawn");

    refuses.store(false, Ordering::Relaxed);
    on.until("the card shows the video itself again", || {
        video.turn();
        on_a_layer()
    });
    assert_eq!(on.drawn.now().without_picture, 0);
}
