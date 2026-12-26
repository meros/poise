//! When the pointer hides (sway's `seat <name> hide_cursor`).

use serde::{Deserialize, Serialize};

use crate::setting::switch;

/// `None` is what nobody set: sway's default, which is not to hide.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HideCursor {
    /// `hide_cursor <ms>`: after so long without a use of the mouse. 0 is never.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after_ms: Option<u32>,
    /// `hide_cursor when-typing`: at every key press, a modifier's and a shortcut's too, as sway.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub when_typing: Option<bool>,
}

impl HideCursor {
    /// What comes after `hide_cursor`. As sway, a time under 100 ms counts as 100 ms.
    ///
    /// # Errors
    ///
    /// Sway has no such form, or the word after `when-typing` is neither yes nor no (sway takes
    /// that for no).
    pub fn parse(args: &[&str]) -> Result<Self, String> {
        match args {
            ["when-typing", word] => {
                let on = switch(word).ok_or_else(|| {
                    format!("hide_cursor when-typing {word}: must be `enable` or `disable`")
                })?;
                Ok(Self {
                    when_typing: Some(on),
                    ..Self::default()
                })
            }
            [time] => {
                let ms = time.parse::<i32>().map_err(|_| {
                    format!(
                        "hide_cursor {time}: must be a time in ms, or `when-typing enable|disable`"
                    )
                })?;
                Ok(Self {
                    after_ms: Some(if ms == 0 {
                        0
                    } else {
                        ms.max(100).unsigned_abs()
                    }),
                    ..Self::default()
                })
            }
            _ => Err(
                "expected `hide_cursor <ms>` or `hide_cursor when-typing enable|disable`".into(),
            ),
        }
    }

    /// This, and `later` where it says something.
    #[must_use]
    pub const fn with(self, later: Self) -> Self {
        Self {
            after_ms: match later.after_ms {
                None => self.after_ms,
                set => set,
            },
            when_typing: match later.when_typing {
                None => self.when_typing,
                set => set,
            },
        }
    }

    /// The time without a use of the mouse after which it hides, if it does.
    #[must_use]
    pub fn timeout_ms(self) -> Option<u64> {
        self.after_ms.filter(|&ms| ms > 0).map(u64::from)
    }

    #[must_use]
    pub fn typing_hides(self) -> bool {
        self.when_typing == Some(true)
    }

    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_reads_what_sway_reads() {
        let after = |ms| HideCursor {
            after_ms: Some(ms),
            when_typing: None,
        };
        let typing = |on| HideCursor {
            after_ms: None,
            when_typing: Some(on),
        };
        for (args, wanted) in [
            (&["3000"][..], after(3000)),
            (&["0"], after(0)),
            (&["1"], after(100)),
            (&["-5"], after(100)),
            (&["when-typing", "enable"], typing(true)),
            (&["when-typing", "yes"], typing(true)),
            (&["when-typing", "disable"], typing(false)),
        ] {
            assert_eq!(HideCursor::parse(args), Ok(wanted), "{args:?}");
        }
        for args in [
            &[][..],
            &["soon"],
            &["when-typing"],
            &["when-typing", "maybe"],
            &["3000", "enable"],
            &["when-typing", "enable", "now"],
        ] {
            assert!(HideCursor::parse(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn both_words_hold_beside_each_other() {
        let both = HideCursor::parse(&["500"])
            .unwrap()
            .with(HideCursor::parse(&["when-typing", "enable"]).unwrap());
        assert_eq!(both.timeout_ms(), Some(500));
        assert!(both.typing_hides());
        let off = both.with(HideCursor::parse(&["0"]).unwrap());
        assert_eq!(off.timeout_ms(), None);
        assert!(off.typing_hides());
    }
}
