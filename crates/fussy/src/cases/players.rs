//! Players that say less about themselves than a desktop expects.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use zbus::zvariant::{ObjectPath, OwnedValue, Value};

use crate::bus::Bus;
use crate::case::{Case, Group, Need, Outcome};
use crate::client::Way;
use crate::record::Record;
use crate::stage::Stage;

pub static ODD: Case = Case {
    name: "player-odd",
    group: Group::Notifications,
    title: "A player that knows little",
    to_do: "Press pause for \"fussy\" where the desktop shows what plays.",
    expect: "The long title is cut, and nothing is shown for what is not known: no length, no cover, no artist.",
    needs: &[Need::Service("org.freedesktop.DBus")],
    changes: None,
    run: odd,
};

pub static SEVERAL: Case = Case {
    name: "player-several",
    group: Group::Notifications,
    title: "Three players",
    to_do: "Press pause for the second one.",
    expect: "The desktop shows the one that plays, and pauses that one.",
    needs: &[Need::Service("org.freedesktop.DBus")],
    changes: None,
    run: several,
};

const AT: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";

struct App(String);

#[zbus::interface(name = "org.mpris.MediaPlayer2")]
impl App {
    #[zbus(property)]
    fn identity(&self) -> &str {
        &self.0
    }
    #[zbus(property)]
    fn can_quit(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn can_raise(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn has_track_list(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn supported_uri_schemes(&self) -> Vec<String> {
        Vec::new()
    }
    #[zbus(property)]
    fn supported_mime_types(&self) -> Vec<String> {
        Vec::new()
    }
    fn raise(&self) {}
    fn quit(&self) {}
}

#[derive(Clone)]
struct Player {
    record: Record,
    name: &'static str,
    title: String,
    plays: Arc<AtomicBool>,
    /// The buttons that were pressed.
    heard: Arc<Mutex<Vec<&'static str>>>,
}

impl Player {
    fn hear(&self, what: &'static str) {
        let line = format!("{}.{what}", self.name);
        self.record.line(Way::Came, "D-Bus", &line, "");
        let mut heard = self.heard.lock().unwrap_or_else(PoisonError::into_inner);
        heard.push(what);
    }

    fn was_paused(&self) -> bool {
        let heard = self.heard.lock().unwrap_or_else(PoisonError::into_inner);
        heard
            .iter()
            .any(|h| ["Pause", "PlayPause", "Stop"].contains(h))
    }

    const fn status_of(plays: bool) -> &'static str {
        if plays { "Playing" } else { "Paused" }
    }
}

#[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
impl Player {
    #[zbus(property)]
    fn playback_status(&self) -> &str {
        Self::status_of(self.plays.load(Ordering::SeqCst))
    }
    #[zbus(property)]
    fn metadata(&self) -> HashMap<String, OwnedValue> {
        let track = ObjectPath::from_static_str_unchecked("/fussy/track");
        [
            ("mpris:trackid", Value::from(track)),
            ("xesam:title", Value::from(self.title.as_str())),
        ]
        .into_iter()
        .filter_map(|(k, v)| Some((k.to_owned(), v.try_to_owned().ok()?)))
        .collect()
    }
    #[zbus(property)]
    fn rate(&self) -> f64 {
        1.0
    }
    #[zbus(property)]
    fn minimum_rate(&self) -> f64 {
        1.0
    }
    #[zbus(property)]
    fn maximum_rate(&self) -> f64 {
        1.0
    }
    #[zbus(property)]
    fn volume(&self) -> f64 {
        1.0
    }
    #[zbus(property)]
    fn position(&self) -> i64 {
        0
    }
    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn can_play(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_pause(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_seek(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn can_control(&self) -> bool {
        true
    }

    fn play(&self) {
        self.hear("Play");
    }
    fn pause(&self) {
        self.hear("Pause");
    }
    fn play_pause(&self) {
        self.hear("PlayPause");
    }
    fn stop(&self) {
        self.hear("Stop");
    }
    fn next(&self) {
        self.hear("Next");
    }
    fn previous(&self) {
        self.hear("Previous");
    }
    fn seek(&self, _by: i64) {
        self.hear("Seek");
    }
    fn set_position(&self, _track: ObjectPath<'_>, _at: i64) {
        self.hear("SetPosition");
    }
}

fn player(s: &Stage, name: &'static str, title: String, plays: bool) -> Outcome<(Bus, Player)> {
    let bus = s.bus()?;
    let player = Player {
        record: s.record.clone(),
        name,
        title,
        plays: Arc::new(AtomicBool::new(plays)),
        heard: Arc::default(),
    };
    bus.serve(AT, App(name.to_owned()))?;
    bus.serve(AT, player.clone())?;
    let own = format!(
        "org.mpris.MediaPlayer2.{name}.instance{}",
        std::process::id()
    );
    bus.own(&own)?;
    Ok((bus, player))
}

/// Start or pause a player, and tell the desktop.
fn play(bus: &Bus, player: &Player, plays: bool) -> Outcome {
    player.plays.store(plays, Ordering::SeqCst);
    let status = Value::from(Player::status_of(plays));
    let changed = HashMap::from([("PlaybackStatus", status)]);
    let gone: Vec<&str> = Vec::new();
    let news = (PLAYER, changed, gone);
    let place = "org.freedesktop.DBus.Properties";
    bus.tell(AT, place, "PropertiesChanged", &news)
}

fn odd(s: &mut Stage) -> Outcome {
    let title = "A title that is far too long for any bar, card or button. ".repeat(12);
    let (bus, player) = player(s, "fussy", title, true)?;
    play(&bus, &player, true)?;
    s.by_person(
        "Look at what plays, and press pause for it.",
        "The player hears that it shall pause",
        |_| player.was_paused(),
    )?;
    play(&bus, &player, false)?;
    s.judge_desktop(
        "Is it shown as paused, with its title cut and without a length?",
        |_| Ok(()),
    )
}

fn several(s: &mut Stage) -> Outcome {
    let first = player(s, "fussy_one", "The first song".into(), true)?;
    let second = player(s, "fussy_two", "The second song".into(), false)?;
    let third = player(s, "fussy_three", "The third song".into(), false)?;
    play(&first.0, &first.1, true)?;
    play(&first.0, &first.1, false)?;
    play(&second.0, &second.1, true)?;
    s.by_person(
        "Press pause for \"The second song\", which plays now.",
        "A player hears that it shall pause",
        |_| [&first, &second, &third].iter().any(|p| p.1.was_paused()),
    )?;
    s.check("It is the one that plays", second.1.was_paused())?;
    s.check(
        "The others are left alone",
        !first.1.was_paused() && !third.1.was_paused(),
    )
}
