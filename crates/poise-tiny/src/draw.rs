//! A frame: what shows is copied onto the screens, and the apps may draw the next one.

use crate::surfaces::Picture;
use crate::{Screen, Tiny};

const EMPTY: u32 = 0xff00_0000;

impl Screen {
    /// Copy `picture` with its corner at `corner`, both in the coordinates of all screens. Where an app drew
    /// nothing, what is below shows.
    fn copy(&mut self, picture: &Picture, corner: (i32, i32)) {
        let (w, h) = self.info.logical_size();
        let (left, top) = (corner.0 - self.info.place.0, corner.1 - self.info.place.1);
        let skip = (-left).max(0) as usize;
        let columns = (w - left.max(0)).max(0) as usize;
        for (line, from) in picture
            .pixels
            .chunks_exact(picture.width.max(1))
            .enumerate()
        {
            let y = top + line as i32;
            if !(0..h).contains(&y) {
                continue;
            }
            let start = (y * w + left.max(0)) as usize;
            let to = self.pixels[start..].iter_mut().take(columns);
            for (to, from) in to.zip(from.iter().skip(skip)) {
                if from >> 24 != 0 {
                    *to = *from | EMPTY;
                }
            }
        }
    }
}

impl Tiny {
    /// Draw all screens anew, if anything changed. Returns whether it did. Who waits for a frame hears of it, as
    /// long as there is a screen that shows it.
    pub fn draw(&mut self) -> bool {
        if !std::mem::take(&mut self.dirty) || self.screens.is_empty() {
            return false;
        }
        let mut screens = std::mem::take(&mut self.screens);
        for screen in &mut screens {
            screen.pixels.fill(EMPTY);
        }
        for shown in &self.shown {
            let from = self.picture_corner(shown);
            for (surface, at) in self.parts(shown.surface) {
                if let Some(picture) = self.pictures.get(&surface) {
                    for screen in &mut screens {
                        screen.copy(picture, (from.0 + at.0, from.1 + at.1));
                    }
                }
                for callback in self.take_waiting(surface) {
                    callback.done(self.now_ms as u32);
                }
            }
        }
        self.screens = screens;
        true
    }
}
