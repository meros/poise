//! Icons in the tray, with a menu that the desktop draws.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

use crate::bus::{Bus, Place};
use crate::case::{Case, Group, Need, Outcome};
use crate::cases::notice::SECOND;
use crate::client::Way;
use crate::record::Record;
use crate::stage::Stage;

pub static MENU: Case = Case {
    name: "tray-menu",
    group: Group::Notifications,
    title: "An icon with a menu",
    to_do: "Open the menu of the red icon, go to \"More\", \"Deeper\", and press \"The deepest\".",
    expect: "The app hears of the right entry. The number in the menu goes on while it is open.",
    needs: &[Need::Service("org.kde.StatusNotifierWatcher")],
    changes: None,
    run: menu,
};

pub static CHANGES: Case = Case {
    name: "tray-changes",
    group: Group::Notifications,
    title: "An icon that changes",
    to_do: "Look at the icon in the tray.",
    expect: "It changes its colour each second, and stands out while it asks for attention.",
    needs: &[Need::Service("org.kde.StatusNotifierWatcher")],
    changes: None,
    run: changes,
};

const WATCHER: Place<'_> = Place(
    "org.kde.StatusNotifierWatcher",
    "/StatusNotifierWatcher",
    "org.kde.StatusNotifierWatcher",
);
const ITEM: &str = "org.kde.StatusNotifierItem";
const ITEM_AT: &str = "/StatusNotifierItem";
const MENU_TYPE: &str = "com.canonical.dbusmenu";
const MENU_AT: &str = "/MenuBar";
const RED: u32 = 0xffd0_3030;
const BLUE: u32 = 0xff30_50c0;

/// Width, height, and the pixels as ARGB with the highest byte first.
type Picture = (i32, i32, Vec<u8>);

fn square(colour: u32) -> Vec<Picture> {
    let one = |side: i32| {
        let pixel = colour.to_be_bytes();
        (side, side, pixel.repeat((side * side) as usize))
    };
    vec![one(22), one(44)]
}

#[derive(Clone)]
struct State {
    record: Record,
    colour: Arc<AtomicU32>,
    status: Arc<Mutex<&'static str>>,
    /// How often the icon itself was clicked.
    clicks: Arc<AtomicI32>,
}

struct Item(State);

impl Item {
    fn heard(&self, what: &str, x: i32, y: i32) {
        let name = format!("StatusNotifierItem.{what}");
        let args = format!("({x}, {y})");
        self.0.record.line(Way::Came, "D-Bus", &name, &args);
        self.0.clicks.fetch_add(1, Ordering::SeqCst);
    }
}

#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl Item {
    #[zbus(property)]
    fn category(&self) -> &str {
        "ApplicationStatus"
    }
    #[zbus(property)]
    fn id(&self) -> &str {
        "fussy"
    }
    #[zbus(property)]
    fn title(&self) -> &str {
        "fussy, a test client"
    }
    #[zbus(property)]
    fn status(&self) -> String {
        let status = self.0.status.lock();
        (*status.unwrap_or_else(PoisonError::into_inner)).to_owned()
    }
    #[zbus(property)]
    fn window_id(&self) -> i32 {
        0
    }
    #[zbus(property)]
    fn icon_name(&self) -> &str {
        ""
    }
    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<Picture> {
        square(self.0.colour.load(Ordering::SeqCst))
    }
    #[zbus(property)]
    fn overlay_icon_name(&self) -> &str {
        ""
    }
    #[zbus(property)]
    fn attention_icon_name(&self) -> &str {
        ""
    }
    #[zbus(property)]
    fn attention_icon_pixmap(&self) -> Vec<Picture> {
        square(0xfff0_c020)
    }
    #[zbus(property)]
    fn tool_tip(&self) -> (String, Vec<Picture>, String, String) {
        let text = "Sent by fussy, a test client.".to_owned();
        (String::new(), Vec::new(), "An icon".to_owned(), text)
    }
    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn menu(&self) -> OwnedObjectPath {
        ObjectPath::from_static_str_unchecked(MENU_AT).into()
    }

    fn activate(&self, x: i32, y: i32) {
        self.heard("Activate", x, y);
    }
    fn secondary_activate(&self, x: i32, y: i32) {
        self.heard("SecondaryActivate", x, y);
    }
    fn context_menu(&self, x: i32, y: i32) {
        self.heard("ContextMenu", x, y);
    }
    fn scroll(&self, by: i32, _direction: &str) {
        self.heard("Scroll", by, 0);
    }
}

/// An entry of the menu: its number, that of the entry it is under, and its text.
const ENTRIES: [(i32, i32, &str); 11] = [
    (1, 0, "Do _something"),
    (2, 0, "Not now"),
    (3, 0, ""),
    (4, 0, "Ticked"),
    (5, 0, "One of two: this"),
    (6, 0, "One of two: that"),
    (7, 0, "More"),
    (8, 7, "Deeper"),
    (THE_DEEPEST, 8, "The deepest"),
    (10, 8, "Beside it"),
    (COUNTER, 0, "Counts"),
];
const THE_DEEPEST: i32 = 9;
const COUNTER: i32 = 11;

#[derive(Clone)]
struct Menu {
    record: Record,
    /// The entries that were clicked.
    clicked: Arc<Mutex<Vec<i32>>>,
    count: Arc<AtomicI32>,
    revision: Arc<AtomicU32>,
}

type Properties = HashMap<String, OwnedValue>;
type Node = (i32, Properties, Vec<OwnedValue>);

fn owned<'a>(value: impl Into<Value<'a>>) -> OwnedValue {
    // Only a file descriptor cannot be copied.
    value.into().try_to_owned().expect("no descriptors")
}

impl Menu {
    fn properties(&self, id: i32) -> Properties {
        let text = ENTRIES.iter().find(|e| e.0 == id).map_or("", |e| e.2);
        let mut all = Properties::new();
        let mut set = |name: &str, value: OwnedValue| {
            all.insert(name.to_owned(), value);
        };
        match id {
            3 => set("type", owned("separator")),
            COUNTER => {
                let text = format!("{text} {}", self.count.load(Ordering::SeqCst));
                set("label", owned(text));
            }
            _ => set("label", owned(text)),
        }
        match id {
            2 => set("enabled", owned(false)),
            4 => {
                set("toggle-type", owned("checkmark"));
                set("toggle-state", owned(1_i32));
            }
            5 | 6 => {
                set("toggle-type", owned("radio"));
                set("toggle-state", owned(i32::from(id == 5)));
            }
            _ => {}
        }
        if ENTRIES.iter().any(|e| e.1 == id) {
            set("children-display", owned("submenu"));
        }
        all
    }

    /// `depth` -1 is everything below.
    fn node(&self, id: i32, depth: i32) -> Node {
        let below = ENTRIES
            .iter()
            .filter(|e| e.1 == id && e.0 != id && depth != 0);
        let below = below.map(|e| owned(self.node(e.0, depth - 1))).collect();
        (id, self.properties(id), below)
    }
}

#[zbus::interface(name = "com.canonical.dbusmenu")]
impl Menu {
    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }
    #[zbus(property)]
    fn text_direction(&self) -> &str {
        "ltr"
    }
    #[zbus(property)]
    fn status(&self) -> &str {
        "normal"
    }
    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }

    fn get_layout(&self, parent: i32, depth: i32, _names: Vec<String>) -> (u32, Node) {
        let revision = self.revision.load(Ordering::SeqCst);
        (revision, self.node(parent, depth))
    }

    fn get_group_properties(&self, ids: Vec<i32>, _names: Vec<String>) -> Vec<(i32, Properties)> {
        let every = || ENTRIES.iter().map(|e| e.0).collect();
        let ids = if ids.is_empty() { every() } else { ids };
        ids.into_iter()
            .map(|id| (id, self.properties(id)))
            .collect()
    }

    fn get_property(&self, id: i32, name: &str) -> zbus::fdo::Result<OwnedValue> {
        let missing = || zbus::fdo::Error::InvalidArgs(format!("no {name}"));
        self.properties(id).remove(name).ok_or_else(missing)
    }

    fn event(&self, id: i32, kind: &str, _data: Value<'_>, _time: u32) {
        let args = format!("({id}, {kind})");
        self.record
            .line(Way::Came, "D-Bus", "dbusmenu.Event", &args);
        if kind == "clicked" {
            let mut clicked = self.clicked.lock().unwrap_or_else(PoisonError::into_inner);
            clicked.push(id);
        }
    }

    fn event_group(&self, events: Vec<(i32, String, OwnedValue, u32)>) -> Vec<i32> {
        for (id, kind, data, time) in events {
            self.event(id, &kind, data.into(), time);
        }
        Vec::new()
    }

    fn about_to_show(&self, _id: i32) -> bool {
        false
    }

    fn about_to_show_group(&self, _ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        (Vec::new(), Vec::new())
    }
}

/// An icon in the tray, from its app's side.
struct Icon {
    bus: Bus,
    state: State,
    menu: Menu,
}

fn icon(s: &mut Stage) -> Outcome<Icon> {
    let bus = s.bus()?;
    let record = s.record.clone();
    let state = State {
        record: record.clone(),
        colour: Arc::new(AtomicU32::new(RED)),
        status: Arc::new(Mutex::new("Active")),
        clicks: Arc::default(),
    };
    let menu = Menu {
        record,
        clicked: Arc::default(),
        count: Arc::default(),
        revision: Arc::new(AtomicU32::new(1)),
    };
    bus.serve(ITEM_AT, Item(state.clone()))?;
    bus.serve(MENU_AT, menu.clone())?;
    let name = format!("{ITEM}-{}-1", std::process::id());
    bus.own(&name)?;
    let there = property(&bus, "IsStatusNotifierHostRegistered")?;
    let there = bool::try_from(there).unwrap_or(false);
    s.note(if there {
        "There is a tray"
    } else {
        "Nobody says that there is a tray"
    });
    bus.call(WATCHER, "RegisterStatusNotifierItem", &name)?;
    let own = bus.connection().unique_name().map(ToString::to_string);
    let own = own.unwrap_or_default();
    let until = Instant::now() + s.options.answer;
    let mut listed = false;
    while !listed && Instant::now() < until {
        let all = property(&bus, "RegisteredStatusNotifierItems")?;
        let all = Vec::<String>::try_from(all).unwrap_or_default();
        listed = all.iter().any(|i| i.contains(&name) || i.contains(&own));
        s.pump()?;
    }
    s.check("The icon is in the list of the tray", listed)?;
    Ok(Icon { bus, state, menu })
}

fn property(bus: &Bus, name: &str) -> Outcome<OwnedValue> {
    let place = Place(WATCHER.0, WATCHER.1, "org.freedesktop.DBus.Properties");
    let answer = bus.call(place, "Get", &(WATCHER.2, name))?;
    let value = answer.body().deserialize::<OwnedValue>();
    value.map_err(|e| crate::case::Stop::Failed(format!("{name} is no property: {e}.")))
}

fn menu(s: &mut Stage) -> Outcome {
    let icon = icon(s)?;
    let clicked = icon.menu.clicked.clone();
    let clicked = move || {
        let all = clicked.lock().unwrap_or_else(PoisonError::into_inner);
        all.clone()
    };
    let mut last = Instant::now();
    let menu = icon.menu.clone();
    let bus = &icon.bus;
    s.by_person_with(
        "Open the menu of the red icon, go to \"More\", \"Deeper\", and press \"The deepest\".",
        "The app hears that an entry was pressed",
        |_| !clicked().is_empty(),
        |_| {
            if last.elapsed() < Duration::from_secs(1) {
                return Ok(());
            }
            last = Instant::now();
            menu.count.fetch_add(1, Ordering::SeqCst);
            let changed = vec![(COUNTER, menu.properties(COUNTER))];
            let gone: Vec<(i32, Vec<String>)> = Vec::new();
            let news = (changed, gone);
            bus.tell(MENU_AT, MENU_TYPE, "ItemsPropertiesUpdated", &news)
        },
    )?;
    s.check("It was \"The deepest\"", clicked() == [THE_DEEPEST])?;
    s.never("It is pressed once", SECOND, |_| clicked().len() > 1)
}

fn changes(s: &mut Stage) -> Outcome {
    let icon = icon(s)?;
    let mut last = Instant::now();
    let mut turn = 0;
    s.judge_desktop(
        "Does the icon change between red and blue, and stand out every third time?",
        |_| {
            if last.elapsed() < Duration::from_secs(1) {
                return Ok(());
            }
            last = Instant::now();
            turn += 1;
            let colour = if turn % 2 == 0 { RED } else { BLUE };
            icon.state.colour.store(colour, Ordering::SeqCst);
            let status = if turn % 3 == 0 {
                "NeedsAttention"
            } else {
                "Active"
            };
            *icon
                .state
                .status
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = status;
            icon.bus.tell(ITEM_AT, ITEM, "NewIcon", &())?;
            icon.bus.tell(ITEM_AT, ITEM, "NewToolTip", &())?;
            icon.bus.tell(ITEM_AT, ITEM, "NewStatus", &status)
        },
    )?;
    s.note(format!(
        "The icon was clicked {} times",
        icon.state.clicks.load(Ordering::SeqCst)
    ));
    Ok(())
}
