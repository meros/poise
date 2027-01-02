//! When a screen gets an HDR10 signal, and what the signal says of the picture.
//!
//! Nothing here asks the kernel: what a screen is to carry is a [`Signal`], a part of its state like the
//! mode, and `screen.rs` shows it. So all of this is tested without a card.

use std::time::{Duration, Instant};

use poise_kms::{HdrMetadata, Signal, SignalColors};
use poise_math::{Chromaticity, ColorDescription, ColorPrimaries, TransferFunction};

use crate::clock;
use crate::drm::edid::EdidHdr;
use crate::outputs::HDR_BY_DEFAULT;

/// CTA-861-G.
const EOTF_PQ: u8 = 2;
const EOTF_HLG: u8 = 3;

/// What goes over the cable for a picture with these colours. `None`: SDR.
#[must_use]
pub fn signal(picture: Option<&ColorDescription>) -> Signal {
    picture
        .and_then(metadata)
        .map_or_else(Signal::default, |hdr| Signal {
            hdr: Some(hdr),
            colors: SignalColors::Bt2020Rgb,
            max_bpc: None,
        })
}

fn metadata(picture: &ColorDescription) -> Option<HdrMetadata> {
    if !picture.is_hdr() {
        return None;
    }
    let all = f32::from(u16::MAX);
    let target = picture.target_primaries();
    let point = |of: Chromaticity| <[u16; 2]>::from(of.to_cea861_u16());
    let (darkest, brightest) = picture.target_luminance_range();
    let max_luminance = brightest.round().clamp(1.0, all) as u16;
    let nits = |v: u32| v.min(u32::from(u16::MAX)) as u16;
    let light = picture.content_light_level;
    let max_cll = light.max_cll_nits.map_or(max_luminance, nits);
    Some(HdrMetadata {
        eotf: match picture.transfer {
            TransferFunction::Hlg => EOTF_HLG,
            _ => EOTF_PQ,
        },
        primaries: [target.red, target.green, target.blue].map(point),
        white: point(target.white),
        max_luminance,
        min_luminance: (darkest * 10_000.0).round().clamp(0.0, all) as u16,
        max_cll,
        max_fall: light.max_fall_nits.map_or(max_cll / 2, nits),
    })
}

/// What a screen's EDID makes of an HDR10 signal.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplayHdr {
    pub peak_nits: f32,
    pub frame_average_nits: Option<f32>,
    pub min_nits: f32,
    pub primaries: ColorPrimaries,
}

/// Peak for a screen that takes PQ but does not say how bright it gets (DisplayHDR 400).
const UNKNOWN_PEAK_NITS: f32 = 400.0;
/// SDR white where nothing better is known (ITU-R BT.2408).
pub const DEFAULT_SDR_WHITE_NITS: f32 = 203.0;

impl DisplayHdr {
    /// `None` for a screen that must stay SDR: no PQ, or fewer than 10 bits a channel.
    #[must_use]
    pub fn from_edid(edid: &EdidHdr) -> Option<Self> {
        if !edid.pq || edid.bits.is_some_and(|b| b < 10) {
            return None;
        }
        let [r, g, b, w] = edid.chromaticities.map(|(x, y)| Chromaticity { x, y });
        let area = ((g.x - r.x) * (b.y - r.y) - (b.x - r.x) * (g.y - r.y)).abs() / 2.0;
        // An EDID without real chromaticities has zeros or one point three times.
        let primaries = if area > 0.05 && w.y > 0.1 {
            ColorPrimaries {
                red: r,
                green: g,
                blue: b,
                white: w,
            }
        } else {
            ColorPrimaries::BT2020
        };
        Some(Self {
            peak_nits: edid.peak_nits.unwrap_or(UNKNOWN_PEAK_NITS),
            frame_average_nits: edid.frame_average_nits,
            min_nits: edid.min_nits.unwrap_or(0.005),
            primaries,
        })
    }

    #[must_use]
    pub fn description(&self, sdr_white_nits: f32) -> ColorDescription {
        ColorDescription::hdr10_for_display(
            self.peak_nits,
            self.frame_average_nits,
            self.min_nits,
            self.primaries,
            sdr_white_nits,
        )
    }
}

/// The screen for `POISE_TEST_HDR`, where the card only pretends HDR.
pub const PRETENDED: DisplayHdr = DisplayHdr {
    peak_nits: 993.0,
    frame_average_nits: Some(497.0),
    min_nits: 0.000_2,
    primaries: ColorPrimaries::DISPLAY_P3,
};

/// How long a VT switch may take to pause the session before HDR comes back.
const LEAVE_LIMIT: Duration = Duration::from_secs(2);
/// How long a screen shows an SDR picture after a sleep before HDR comes on. After a console switch,
/// which brings the picture back, it has shown one for 2 to 3 s; less than this was never tried.
const SDR_AFTER_SLEEP: Duration = Duration::from_secs(1);
/// Failed frames in a row that take an output that has shown HDR back to SDR. One can be a
/// passing link problem after a resume.
const MAX_FAILURES: u32 = 2;

/// The way back to HDR after a sleep: a laptop's built-in OLED (eDP 1.5, `xe`, kernel 7.3.9) stayed
/// black when its first picture after a sleep was HDR, though every commit and flip went well.
/// HDR came back with a console switch, which lights the screen in SDR first. So does this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SdrFirst {
    /// No SDR picture has shown since the sleep.
    Waiting,
    /// One shows, and HDR may come on then.
    Until(Instant),
}

/// HDR on one screen: what is asked for, and how the frames with it went.
#[derive(Debug, Default)]
pub struct ScreenHdr {
    /// `None`: this screen stays SDR.
    display: Option<DisplayHdr>,
    /// `hdr on|off`, `None` when not set: [`HDR_BY_DEFAULT`].
    setting: Option<bool>,
    sdr_white_nits: f32,
    /// What the frames are drawn for.
    on: bool,
    /// A frame has been shown since HDR was turned on, or the output lit.
    shown: bool,
    ever_shown: bool,
    failures: u32,
    refused: Option<String>,
    left_at: Option<Instant>,
    sdr_first: Option<SdrFirst>,
    /// Something above changed since the presenter last looked.
    dirty: bool,
}

impl ScreenHdr {
    /// `display`: what the screen makes of HDR10, when the card can send it.
    #[must_use]
    pub fn new(display: Option<DisplayHdr>) -> Self {
        Self {
            display,
            sdr_white_nits: DEFAULT_SDR_WHITE_NITS,
            dirty: true,
            ..Self::default()
        }
    }

    #[must_use]
    pub const fn supported(&self) -> bool {
        self.display.is_some()
    }

    /// Whether frames are drawn for HDR10.
    #[must_use]
    pub const fn on(&self) -> bool {
        self.on
    }

    #[must_use]
    pub fn refused(&self) -> Option<&str> {
        self.refused.as_deref()
    }

    /// The `hdr` setting. A refusal stands until the setting changes: trying again on every
    /// reload would blank the screen each time.
    pub fn set_setting(&mut self, setting: Option<bool>) {
        if self.setting != setting {
            self.setting = setting;
            self.refused = None;
            self.dirty = true;
        }
    }

    pub fn set_sdr_white(&mut self, nits: f32) {
        if (self.sdr_white_nits - nits).abs() > 0.01 {
            self.sdr_white_nits = nits;
            // In SDR the backlight alone does it, and nothing has to be drawn.
            self.dirty |= self.target().is_some();
        }
    }

    /// The output's colours as they should be now: HDR10, or `None` for SDR.
    #[must_use]
    pub fn target(&self) -> Option<ColorDescription> {
        let leaving = self.leaves_for(clock::now()).is_some();
        let wanted = self.setting.unwrap_or(HDR_BY_DEFAULT);
        if !wanted || self.refused.is_some() || leaving || self.sdr_first.is_some() {
            return None;
        }
        self.display.map(|d| d.description(self.sdr_white_nits))
    }

    /// Whether the presenter must look at [`Self::target`] again.
    #[must_use]
    pub fn take_dirty(&mut self) -> bool {
        if self.left_at.is_some() && self.leaves_for(clock::now()).is_none() {
            self.left_at = None;
            self.dirty = true;
        }
        std::mem::take(&mut self.dirty)
    }

    #[must_use]
    pub const fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// From now on frames are drawn for HDR, or not.
    pub const fn draw_for(&mut self, hdr: bool) {
        if self.on != hdr {
            self.on = hdr;
            self.shown = false;
            self.ever_shown = false;
            self.failures = 0;
        }
    }

    /// The session is back (VT switch, resume): somebody else may have had the screen.
    pub const fn session_back(&mut self) {
        self.left_at = None;
        self.sdr_first = None;
        self.shown = false;
        self.dirty = true;
    }

    /// The computer slept. `at_once`: HDR comes back with the first picture. Else a screen that is to
    /// show HDR shows an SDR picture first. Returns whether it does.
    pub fn after_sleep(&mut self, at_once: bool) -> bool {
        self.sdr_first = None;
        if !at_once && self.target().is_some() {
            self.sdr_first = Some(SdrFirst::Waiting);
        }
        self.shown = false;
        self.dirty = true;
        self.sdr_first.is_some()
    }

    /// Whether an SDR picture shows after a sleep, before HDR.
    #[must_use]
    pub const fn sdr_first_shows(&self) -> bool {
        matches!(self.sdr_first, Some(SdrFirst::Until(_)))
    }

    /// Whether the SDR picture after a sleep has shown for long enough: the next frame turns HDR on.
    #[must_use]
    pub fn sdr_first_is_over(&mut self, now: Instant) -> bool {
        let over = matches!(self.sdr_first, Some(SdrFirst::Until(at)) if now >= at);
        if over {
            self.sdr_first = None;
            self.dirty = true;
        }
        over
    }

    /// When the loop must wake up to ask [`Self::sdr_first_is_over`].
    #[must_use]
    pub fn sdr_first_ends_in(&self, now: Instant) -> Option<Duration> {
        match self.sdr_first {
            Some(SdrFirst::Until(at)) => Some(at.saturating_duration_since(now)),
            _ => None,
        }
    }

    /// Whether HDR waits for the end of the SDR picture after a sleep.
    #[must_use]
    pub const fn comes_back(&self) -> bool {
        self.sdr_first.is_some()
    }

    /// Before a VT switch: no HDR from now on, until the session is back or [`LEAVE_LIMIT`] is over, when
    /// no switch came.
    pub fn leave(&mut self) {
        self.sdr_first = None;
        self.left_at = Some(clock::now());
        self.dirty = true;
    }

    /// How much longer a VT switch may take.
    #[must_use]
    pub fn leaves_for(&self, now: Instant) -> Option<Duration> {
        let left = LEAVE_LIMIT.checked_sub(now.saturating_duration_since(self.left_at?))?;
        Some(left).filter(|left| !left.is_zero())
    }

    /// The output went dark; the next frame must light it again.
    pub const fn went_dark(&mut self) {
        self.shown = false;
    }

    /// A frame is on the screen. Returns `true` for the first one after HDR was turned on.
    pub fn frame_shown(&mut self) -> bool {
        // One from before the sleep does not count: nobody has looked since.
        if self.sdr_first == Some(SdrFirst::Waiting) && !self.on && !self.dirty {
            self.sdr_first = Some(SdrFirst::Until(clock::now() + SDR_AFTER_SLEEP));
        }
        let first = self.on() && !self.ever_shown;
        self.shown = true;
        self.ever_shown = true;
        self.failures = 0;
        first
    }

    /// HDR is on and no frame has shown with it yet.
    #[must_use]
    pub const fn unproven(&self) -> bool {
        self.on() && !self.shown
    }

    /// A frame failed. Returns `true` when the output must go back to SDR now: HDR is on, no
    /// frame has shown since the screen lit, and it is not a passing failure.
    #[must_use]
    pub const fn frame_failed(&mut self) -> bool {
        if !self.unproven() {
            return false;
        }
        self.failures += 1;
        !self.ever_shown || self.failures >= MAX_FAILURES
    }

    pub fn refuse(&mut self, reason: String) {
        self.refused = Some(reason);
        self.dirty = true;
    }

    #[must_use]
    pub fn debug_json(&self) -> serde_json::Value {
        serde_json::json!({
            "supported": self.supported(),
            "on": self.on(),
            "setting": self.setting,
            "refused": self.refused,
            "sdr_first": self.sdr_first.is_some(),
            "sdr_white_nits": self.sdr_white_nits,
            "peak_nits": self.display.map(|d| d.peak_nits),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oled() -> ScreenHdr {
        let mut hdr = ScreenHdr::new(Some(PRETENDED));
        hdr.set_setting(Some(true));
        hdr.set_sdr_white(496.0);
        hdr
    }

    /// What the presenter does before a frame. Returns whether that frame is HDR.
    fn draw(hdr: &mut ScreenHdr) -> bool {
        if hdr.take_dirty() {
            let on = hdr.target().is_some();
            hdr.draw_for(on);
        }
        hdr.on()
    }

    /// On, and a frame has shown.
    fn shows_hdr() -> ScreenHdr {
        let mut hdr = oled();
        assert!(draw(&mut hdr) && hdr.frame_shown());
        hdr
    }

    #[test]
    fn hdr_waits_for_the_setting_and_needs_support() {
        let mut unset = ScreenHdr::new(Some(PRETENDED));
        assert!(unset.target().is_none(), "SDR until `hdr on`");
        unset.set_setting(Some(true));
        assert!(unset.target().is_some());
        let mut on = ScreenHdr::new(None);
        on.set_setting(Some(true));
        assert!(on.target().is_none(), "asked for, but not supported");
    }

    #[test]
    fn off_and_on_at_runtime() {
        let mut hdr = shows_hdr();
        hdr.set_setting(Some(false));
        assert!(!draw(&mut hdr));
        hdr.set_setting(Some(true));
        assert!(draw(&mut hdr) && hdr.unproven());
    }

    #[test]
    fn a_new_sdr_white_changes_nothing_on_the_cable() {
        let mut hdr = shows_hdr();
        let before = signal(hdr.target().as_ref());
        hdr.set_sdr_white(120.0);
        assert!(hdr.is_dirty());
        let target = hdr.target().unwrap();
        assert_eq!(target.luminances.reference_white_nits, 120.0);
        assert_eq!(signal(Some(&target)), before);
    }

    #[test]
    fn a_new_sdr_white_costs_an_sdr_screen_nothing() {
        let mut sdr = oled();
        sdr.set_setting(Some(false));
        assert!(!draw(&mut sdr));
        sdr.set_sdr_white(120.0);
        assert!(!sdr.is_dirty() && sdr.target().is_none());
    }

    #[test]
    fn the_first_frame_refused_means_sdr_until_the_setting_changes() {
        let mut hdr = oled();
        assert!(draw(&mut hdr) && hdr.frame_failed());
        hdr.refuse("no".into());
        assert!(!draw(&mut hdr));
        hdr.set_setting(Some(true));
        assert!(hdr.target().is_none(), "a reload does not try again");
        hdr.set_setting(Some(false));
        hdr.set_setting(Some(true));
        assert!(hdr.target().is_some());
    }

    #[test]
    fn a_frame_that_fails_later_is_not_the_fault_of_hdr() {
        let mut hdr = shows_hdr();
        assert!(!hdr.frame_shown());
        assert!(!hdr.frame_failed());
        // Lighting it again may fail once, not twice.
        hdr.went_dark();
        assert!(!hdr.frame_failed());
        assert!(hdr.frame_failed());
    }

    /// The bug: HDR was on before the sleep, and lighting the screen with it left it black.
    #[test]
    fn after_a_sleep_the_screen_shows_sdr_before_hdr_comes_on_again() {
        let mut hdr = shows_hdr();
        hdr.went_dark();

        assert!(hdr.after_sleep(false));
        let now = Instant::now();
        assert!(
            !hdr.sdr_first_is_over(now + SDR_AFTER_SLEEP * 9),
            "still dark"
        );
        assert_eq!(
            hdr.sdr_first_ends_in(now),
            None,
            "a dark screen needs no timer"
        );

        assert!(!draw(&mut hdr) && !hdr.frame_shown());
        assert!(!hdr.sdr_first_is_over(now) && hdr.target().is_none());
        assert!(hdr.sdr_first_ends_in(now).is_some());
        assert!(!hdr.frame_shown(), "more frames do not make it longer");
        let end = Instant::now() + SDR_AFTER_SLEEP;
        assert!(hdr.sdr_first_is_over(end));
        assert_eq!(hdr.sdr_first_ends_in(end), None);
        assert!(draw(&mut hdr));
    }

    /// `poise_hdr_switch direct`.
    #[test]
    fn after_a_sleep_hdr_can_come_with_the_first_picture() {
        let mut hdr = shows_hdr();
        hdr.went_dark();
        assert!(!hdr.after_sleep(true));
        assert!(draw(&mut hdr) && hdr.unproven());
    }

    #[test]
    fn a_frame_from_before_the_sleep_does_not_count_as_the_sdr_picture() {
        let mut hdr = shows_hdr();
        for _ in 0..2 {
            assert!(hdr.after_sleep(false));
            let _ = hdr.frame_shown();
            assert_eq!(hdr.sdr_first_ends_in(Instant::now()), None);
            // The second time the one before is SDR already.
            assert!(!draw(&mut hdr));
        }
    }

    #[test]
    fn hdr_off_during_the_sdr_picture_stays_off() {
        let mut hdr = shows_hdr();
        assert!(hdr.after_sleep(false) && !draw(&mut hdr));
        let _ = hdr.frame_shown();
        hdr.set_setting(Some(false));
        assert!(!draw(&mut hdr));
        assert!(hdr.sdr_first_is_over(Instant::now() + SDR_AFTER_SLEEP));
        assert!(!draw(&mut hdr), "HDR does not come back");
    }

    #[test]
    fn a_screen_in_sdr_waits_for_nothing_after_a_sleep() {
        for setting in [None, Some(false)] {
            let mut sdr = oled();
            sdr.set_setting(setting);
            assert!(!draw(&mut sdr) && !sdr.after_sleep(false));
            assert!(!draw(&mut sdr));
            let _ = sdr.frame_shown();
            assert_eq!(sdr.sdr_first_ends_in(Instant::now()), None);
        }
    }

    #[test]
    fn hdr_is_back_when_no_console_came() {
        let mut hdr = shows_hdr();
        hdr.leave();
        let now = Instant::now();
        assert!(hdr.target().is_none() && hdr.leaves_for(now).is_some());
        assert_eq!(hdr.leaves_for(now + LEAVE_LIMIT), None);
        hdr.session_back();
        assert!(hdr.leaves_for(now).is_none() && hdr.target().is_some());
    }

    #[test]
    fn screens_without_pq_or_ten_bits_stay_sdr() {
        let good = EdidHdr {
            pq: true,
            bits: Some(10),
            peak_nits: Some(993.0),
            frame_average_nits: Some(497.0),
            min_nits: Some(0.000_2),
            chromaticities: [(0.68, 0.32), (0.25, 0.71), (0.14, 0.04), (0.313, 0.329)],
            kernel_max_nits: Some(496),
        };
        let d = DisplayHdr::from_edid(&good).expect("HDR screen");
        assert_eq!(d.primaries.red, Chromaticity { x: 0.68, y: 0.32 });
        assert!(DisplayHdr::from_edid(&EdidHdr { pq: false, ..good }).is_none());
        assert!(
            DisplayHdr::from_edid(&EdidHdr {
                bits: Some(8),
                ..good
            })
            .is_none()
        );
        // HDMI screens often do not say their depth.
        assert!(DisplayHdr::from_edid(&EdidHdr { bits: None, ..good }).is_some());
        let blank = EdidHdr {
            chromaticities: [(0.0, 0.0); 4],
            ..good
        };
        assert_eq!(
            DisplayHdr::from_edid(&blank).unwrap().primaries,
            ColorPrimaries::BT2020
        );
    }

    #[test]
    fn the_signal_has_what_the_screen_says_of_itself() {
        let of = signal(Some(&PRETENDED.description(496.0)));
        let hdr = of.hdr.expect("HDR10");
        assert_eq!(of.colors, SignalColors::Bt2020Rgb);
        assert_eq!(
            (hdr.max_luminance, hdr.max_fall, hdr.min_luminance),
            (993, 497, 2)
        );
    }

    #[test]
    fn a_signal_is_in_the_units_of_the_standard() {
        assert_eq!(signal(None), Signal::default());
        assert_eq!(signal(Some(&ColorDescription::srgb())), Signal::default());
        let hdr10 = ColorDescription::hdr10_bt2020_pq(1000.0, 203.0);
        let hdr = signal(Some(&hdr10)).hdr.expect("HDR10");
        assert_eq!(hdr.eotf, EOTF_PQ);
        // BT.2020 red (0.708, 0.292) * 50000, and white (0.3127, 0.3290) * 50000.
        assert_eq!(hdr.primaries[0], [35_400, 14_600]);
        assert_eq!(hdr.white, [15_635, 16_450]);
        // 0.005 cd/m² * 10000.
        assert_eq!((hdr.max_luminance, hdr.min_luminance), (1000, 50));
        assert_eq!(hdr.max_cll, 1000);
        let hlg = signal(Some(&ColorDescription::hdr_hlg(1000.0)));
        assert_eq!(hlg.hdr.expect("HLG").eotf, EOTF_HLG);
    }
}
