use std::rc::Rc;
use std::time::Duration;

use poise_buffer::{Fourcc, Modifier};
use rustix::io::Errno;
use smithay::reexports::drm::control::from_u32;

use super::*;
use crate::drm::desk::{Desk, FRAME, PLAIN, SIZE, buffer, dark_desk, fence, picture};

type Owner = Rc<&'static str>;

/// A screen that shows, and the card it is on.
struct Table {
    desk: Desk,
    showing: Showing<Owner>,
}

fn table() -> Table {
    let desk = dark_desk();
    let planes = desk.screen.planes.clone();
    let screen = Screen::new(
        desk.screen.crtc,
        desk.screen.connector,
        planes,
        desk.screen.mode,
    );
    Table {
        showing: Showing::new(screen),
        desk,
    }
}

impl Table {
    fn drawn(&mut self, owner: &Owner) -> Layered<Owner> {
        let Picture {
            picture,
            crop,
            place,
            transform,
            alpha,
            coding,
            ..
        } = self.desk.next();
        Layered {
            picture,
            crop,
            place,
            transform,
            alpha,
            coding,
            ready: None,
            buffer: owner.clone(),
        }
    }

    fn frame(&mut self, owner: &Owner) -> NewFrame<Owner> {
        NewFrame {
            main: self.drawn(owner),
            damage: Vec::new(),
            windows: Vec::new(),
            pointer: None,
            drawn_pointer: false,
            direct: false,
            tears: false,
            began: Instant::now(),
        }
    }

    fn overlay(&mut self, owner: &Owner) -> Layered<Owner> {
        let window = buffer(Fourcc::Xrgb8888, (64, 64), PLAIN);
        let small = picture(&mut self.desk.card, &window);
        let plane = self.showing.screen.planes.overlays[0];
        let window = Window {
            picture: &window,
            opaque: true,
            coding: YuvCoding::default(),
            ready: None,
            buffer: owner.clone(),
        };
        let layout = (small.crop, small.place, u16::MAX);
        let shown = self
            .showing
            .window(&mut self.desk.card, plane, window, layout);
        shown.expect("a plain buffer")
    }

    fn show(&mut self, frame: NewFrame<Owner>) -> Result<(), Refusal> {
        let sent = self.showing.show(&mut self.desk.card, &frame)?;
        self.showing.keep(sent, frame);
        Ok(())
    }

    /// Time goes by, and the screen hears of its flips.
    fn refresh(&mut self, time: Duration) -> Vec<Shown> {
        let results = self.desk.after(time);
        let shown = results.iter().map(|r| self.showing.shown(r.commit));
        shown.flatten().collect()
    }
}

#[test]
fn a_frame_keeps_its_buffers_until_the_next_one_shows() {
    let mut table = table();
    let (first, window, second) = (Rc::new("first"), Rc::new("window"), Rc::new("second"));
    let mut frame = table.frame(&first);
    frame.windows = vec![table.overlay(&window)];
    table.show(frame).expect("both fit");
    table.refresh(FRAME);
    assert_eq!(table.showing.frames().look().overlays, 1);

    let frame = table.frame(&second);
    table.show(frame).expect("a plain frame");
    let held = || [&first, &window, &second].map(|owner| Rc::strong_count(owner) - 1);
    assert_eq!(held(), [1, 1, 1], "the screen still reads the first");
    table.refresh(FRAME);
    assert_eq!(held(), [0, 0, 1]);
    table.showing.gone();
    assert_eq!(held(), [0, 0, 0]);
}

#[test]
fn what_the_card_refuses_stays_with_the_caller() {
    let mut table = table();
    let (first, refused) = (Rc::new("first"), Rc::new("refused"));
    let frame = table.frame(&first);
    table.show(frame).expect("a plain frame");
    table.refresh(FRAME);
    let seen = table.desk.seen();

    let mut frame = table.frame(&refused);
    frame.windows = vec![table.overlay(&refused)];
    table.desk.refuse(Errno::INVAL, |a| {
        a.screens.iter().any(|screen| screen.layers.len() > 1)
    });
    let sent = table.showing.show(&mut table.desk.card, &frame);
    assert!(sent.is_err());
    assert!(table.showing.frames().coming().is_none());
    assert_eq!(table.desk.seen(), seen, "the screen shows what it did");

    // The same frame without the window.
    frame.windows.clear();
    table.show(frame).expect("nothing is in the way");
    assert_eq!(table.refresh(FRAME).len(), 1);
    assert_eq!(Rc::strong_count(&first), 1);
}

#[test]
fn a_frame_that_cannot_tear_waits_for_the_refresh() {
    let mut table = table();
    let pointer = table.desk.pointer.clone();
    let set = table.showing.set_pointer(&mut table.desk.card, &pointer);
    set.expect("it can be shown");
    let owner = Rc::new("app");
    for pointer_was_on in [true, false] {
        let mut frame = table.frame(&owner);
        frame.pointer = pointer_was_on.then_some((5, 5));
        table.show(frame).expect("a plain frame");
        table.refresh(FRAME);
        let mut frame = table.frame(&owner);
        (frame.tears, frame.direct) = (true, true);
        table.show(frame).expect("one of the two ways");
        let look = table.showing.frames().look();
        assert_eq!((look.direct, look.async_flip), (true, !pointer_was_on));
        table.refresh(FRAME);
    }
}

#[test]
fn the_pointer_moves_over_a_picture_that_stays() {
    let mut table = table();
    let pointer = table.desk.pointer.clone();
    let set = table.showing.set_pointer(&mut table.desk.card, &pointer);
    set.expect("it can be shown");
    let owner = Rc::new("picture");
    let mut frame = table.frame(&owner);
    frame.pointer = Some((5, 5));
    table.show(frame).expect("a plain frame");
    table.refresh(FRAME);
    for at in [Some((9, 9)), None] {
        let moved = table.showing.point(&mut table.desk.card, at);
        moved.expect("only the pointer");
        assert_eq!(table.showing.frames().look().hardware_cursor, at.is_some());
        assert_eq!(table.refresh(FRAME).len(), 1);
        assert_eq!(Rc::strong_count(&owner), 2, "the picture is still shown");
    }
}

#[test]
fn a_video_that_the_plane_reads_in_other_colours_is_not_for_it() {
    let mut table = table();
    // One that does not say how it reads video.
    let plane = from_u32(9999).expect("not 0");
    let video = buffer(Fourcc::Nv12, SIZE, Modifier::Linear);
    let whole = Crop::whole(SIZE);
    let place = Place {
        x: 0,
        y: 0,
        width: SIZE.0,
        height: SIZE.1,
    };
    let window = Window {
        picture: &video,
        opaque: true,
        coding: YuvCoding::default(),
        ready: None,
        buffer: Rc::new("video"),
    };
    let shown = table.showing.window(
        &mut table.desk.card,
        plane,
        window,
        (whole, place, u16::MAX),
    );
    assert_eq!(shown.map(|_| ()), Err(NotShown::Coding));
}

#[test]
fn a_frame_tells_when_its_drawing_was_done() {
    let mut table = table();
    let (done, writer) = fence();
    let mut frame = table.frame(&Rc::new("drawn"));
    frame.main.ready = Some(done);
    table.show(frame).expect("it waits for the fence");
    let ready = table.showing.frames().ready().expect("it has one");
    assert!(!ready.is_signaled());
    drop(writer);
    let last = table.showing.drawn_after(None);
    assert!(last.is_some(), "for the next screen that this GPU draws");
}
