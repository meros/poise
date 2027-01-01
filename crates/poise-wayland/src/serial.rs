//! The number that an event carries, and that an app names again when it answers.

use std::num::NonZeroU32;

use smithay::utils::SERIAL_COUNTER;

/// A serial. Never 0, which libraries and apps take for "none".
///
/// They count up and start again after the last number, so "older" is a question of the nearer way
/// round, and there is no order of all of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Serial(NonZeroU32);

impl Serial {
    /// What an app named. `None`: it named none.
    #[must_use]
    pub const fn new(raw: u32) -> Option<Self> {
        match NonZeroU32::new(raw) {
            Some(raw) => Some(Self(raw)),
            None => None,
        }
    }

    /// The next one. The counter is the one of the copy of Smithay, whose seat takes from it as
    /// well (until #290).
    #[must_use]
    pub fn next() -> Self {
        loop {
            if let Some(serial) = Self::new(SERIAL_COUNTER.next_serial().into()) {
                return serial;
            }
        }
    }

    #[must_use]
    pub const fn raw(self) -> u32 {
        self.0.get()
    }

    /// Whether this one was given out before `other`.
    #[must_use]
    pub const fn is_before(self, other: Self) -> bool {
        let ahead = other.raw().wrapping_sub(self.raw());
        ahead != 0 && ahead < u32::MAX / 2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn serial(raw: u32) -> Serial {
        Serial::new(raw).unwrap()
    }

    #[test]
    fn zero_is_none() {
        assert_eq!(Serial::new(0), None);
    }

    #[test]
    fn they_wrap_around() {
        assert!(serial(1).is_before(serial(2)));
        assert!(!serial(2).is_before(serial(2)));
        assert!(!serial(3).is_before(serial(2)));
        assert!(serial(u32::MAX - 1).is_before(serial(3)));
        assert!(!serial(3).is_before(serial(u32::MAX - 1)));
    }

    #[test]
    fn the_next_one_is_newer() {
        let first = Serial::next();
        assert!(first.is_before(Serial::next()));
    }
}
