//! What is on the screen, for a test session: there nobody looks, so `fussy` takes a picture of the
//! screen and compares colours. In a session with a person, that person is asked.

use std::fs::File;
use std::os::unix::fs::FileExt as _;
use std::time::Instant;

use crate::case::{Outcome, Stop};
use crate::client::{A, RawClient, Window};
use crate::stage::{App, Stage};

/// How far a colour may be off, for each of red, green and blue.
const NEAR: i32 = 12;

/// A picture in memory that the compositor draws into.
pub struct Shot {
    pub width: u32,
    pub height: u32,
    stride: u32,
    format: u32,
    /// The first row is the lowest.
    pub upside_down: bool,
    file: File,
    pub buffer: u32,
}

impl Shot {
    /// None for a format that this cannot read: it takes the four with 8 bits and red or blue first.
    pub fn new(
        client: &mut RawClient,
        format: u32,
        (width, height): (u32, u32),
        stride: u32,
    ) -> Option<Self> {
        if swapped(format).is_none() || width == 0 || height == 0 {
            return None;
        }
        let file = tempfile::tempfile().ok()?;
        let size = stride.checked_mul(height)?;
        file.set_len(size.into()).ok()?;
        let shm = client.global("wl_shm");
        let copy = file.try_clone().ok()?;
        let pool = client.call(
            shm,
            "create_pool",
            vec![A::Fd(copy.into()), A::I(size as i32)],
        );
        let args = [0, width, height, stride].map(|v| A::I(v as i32));
        let mut args = Vec::from(args);
        args.push(A::U(format));
        let buffer = client.call(pool, "create_buffer", args);
        client.call(pool, "destroy", vec![]);
        Some(Self {
            width,
            height,
            stride,
            format,
            upside_down: false,
            file,
            buffer,
        })
    }

    /// The colour of a pixel as `0xRRGGBB`.
    #[must_use]
    pub fn at(&self, x: u32, y: u32) -> u32 {
        let (x, y) = (x.min(self.width - 1), y.min(self.height - 1));
        let y = if self.upside_down {
            self.height - 1 - y
        } else {
            y
        };
        let mut bytes = [0; 4];
        let place = u64::from(y) * u64::from(self.stride) + u64::from(x) * 4;
        if self.file.read_exact_at(&mut bytes, place).is_err() {
            return 0;
        }
        let [a, b, c, _] = bytes.map(u32::from);
        if swapped(self.format) == Some(true) {
            (a << 16) | (b << 8) | c
        } else {
            (c << 16) | (b << 8) | a
        }
    }
}

/// Whether red comes first in memory, for the formats that are known: `wl_shm.format`.
fn swapped(format: u32) -> Option<bool> {
    match format {
        0 | 1 => Some(false),
        // AB24 and XB24
        0x3432_4241 | 0x3432_4258 => Some(true),
        _ => None,
    }
}

impl Shot {
    /// How many pixels have a colour.
    #[must_use]
    pub fn count(&self, colour: u32) -> usize {
        let all = (0..self.height).flat_map(|y| (0..self.width).map(move |x| (x, y)));
        all.filter(|(x, y)| is_near(self.at(*x, *y), colour))
            .count()
    }
}

#[must_use]
pub fn is_near(a: u32, b: u32) -> bool {
    [16, 8, 0].iter().all(|shift| {
        let part = |v: u32| ((v >> shift) & 0xff) as i32;
        (part(a) - part(b)).abs() <= NEAR
    })
}

impl Stage {
    /// A picture of the first screen, without the pointer.
    ///
    /// # Errors
    /// The compositor gives none.
    pub fn screen(&mut self, app: App) -> Outcome<Shot> {
        let manager = self.global(app, "zwlr_screencopy_manager_v1")?;
        let output = self.global(app, "wl_output")?;
        let of = vec![A::I(0), A::O(output)];
        let frame = self[app].call(manager, "capture_output", of);
        self.copy_frame(app, frame)
    }

    /// Fill a `zwlr_screencopy_frame_v1`.
    ///
    /// # Errors
    /// The compositor does not.
    pub fn copy_frame(&mut self, app: App, frame: u32) -> Outcome<Shot> {
        let said = |s: &Self, name: &str| s[app].count(frame, name) > 0;
        let limit = self.options.answer;
        // Before version 3 there is only the one buffer, and no word that it was the last.
        self.pump_until(limit, |s| said(s, "buffer") || said(s, "failed"))?;
        let asked = self[app].of(frame, "buffer").next();
        let asked = asked.map(|e| (e.word(0), (e.word(1), e.word(2)), e.word(3)));
        let shot = asked
            .and_then(|(format, size, stride)| Shot::new(&mut self[app], format, size, stride));
        let Some(mut shot) = shot else {
            return Err(Stop::Failed("The screen gives no picture to read.".into()));
        };
        self[app].call(frame, "copy", vec![A::O(shot.buffer)]);
        self.pump_until(limit, |s| said(s, "ready") || said(s, "failed"))?;
        if !said(self, "ready") {
            return Err(Stop::Failed(
                "The picture of the screen never comes.".into(),
            ));
        }
        let flags = self[app].of(frame, "flags").last().map_or(0, |e| e.word(0));
        shot.upside_down = flags & 1 != 0;
        let buffer = shot.buffer;
        self[app].call(frame, "destroy", vec![]);
        self[app].call(buffer, "destroy", vec![]);
        Ok(shot)
    }

    /// Whether a window looks as it should: in a test session these places have these colours, and
    /// otherwise a person says so.
    ///
    /// # Errors
    /// It does not look right, or nobody said.
    pub fn looks(
        &mut self,
        app: App,
        window: Window,
        question: &str,
        places: &[((f64, f64), u32)],
    ) -> Outcome {
        if !self.has_hands() {
            return self.judge_beside(question, |_| Ok(()));
        }
        let first = places.first().map_or((1.0, 1.0), |p| p.0);
        // Once is enough. Later a part of the window may be on top of the place.
        if self.on_desktop(app, window, first).is_none() {
            self.point_at(app, window, first)?;
        }
        let until = Instant::now() + self.options.answer;
        loop {
            let shot = self.screen(app)?;
            let wrong = places.iter().find_map(|(place, colour)| {
                let (x, y) = self.on_desktop(app, window, *place)?;
                let x = (x * f64::from(shot.width)) as u32;
                let y = (y * f64::from(shot.height)) as u32;
                let seen = shot.at(x, y);
                let right = is_near(seen, *colour);
                (!right).then_some((*place, seen, *colour & 0xff_ffff))
            });
            let Some(((x, y), seen, wanted)) = wrong else {
                return self.check(&format!("Seen on the screen: {question}"), true);
            };
            if Instant::now() >= until {
                return Err(Stop::Failed(format!(
                    "{question} No: at {x}, {y} the screen has #{seen:06x}, not #{wanted:06x}."
                )));
            }
            self.pump()?;
        }
    }
}
