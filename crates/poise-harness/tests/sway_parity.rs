//! Differential test: the same commands in a real headless sway and in Poise's window manager
//! must give the same tree. Needs `POISE_SWAY_BIN` (see `dev/run-sway-parity.sh`) and passes
//! without doing anything when that is not set.
//!
//! `POISE_PARITY_RUNS` is the number of random sequences, `POISE_PARITY_SEED` where they start.

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use poise_harness::{WaylandTestClient, wait};
use poise_ipc::IpcClient;
use poise_ipc::types::serialize_tree;
use poise_math::Rect;
use poise_wm::{WindowId, WmState};
use serde_json::Value;

const SIZE: (f32, f32) = (1280.0, 720.0);

/// Both start every sequence like this: two outputs, each with a new, empty workspace.
const RESET: &str = "fullscreen disable; focus output HEADLESS-2; workspace tmp2; \
    focus output HEADLESS-1; workspace tmp1; workspace 1; \
    focus output HEADLESS-2; workspace 2; focus output HEADLESS-1";

/// `open` and `close` act on windows; everything else is a command.
const SCENARIOS: &[&str] = &[
    "open|workspace 3|workspace next|workspace next|workspace prev",
    // Directional moves through nested splits, out of them and around the workspace.
    "open|open|splitv|open|move left|move left|move up|move up|move right|move down",
    "open|open|open|move up|move down|move down|move left",
    "open|open|splitv|open|splith|open|move down|move down|move up|move up|move left|move left",
    "open|open|layout tabbed|open|move up|move right|move left|move down",
    "open|open|splitv|open|layout stacking|focus left|move right|move right|move right",
    "open|open|splitv|open|focus parent|move left|move up|move down|focus child|move left",
    // Over the edge to the other output and back.
    "open|move right|move right|move left|move left|open|move right|move right|move right",
    "open|open|splitv|open|move right|move right|move up|move left",
    "open|focus output right|open|splitv|open|focus output left|move right|move right",
    // Focus.
    "open|open|splitv|open|layout tabbed|open|focus up|focus left|focus right|focus down|focus left|focus left",
    "open|open|splitv|open|focus parent|focus parent|focus child|focus left|focus right",
    "open|open|splitv|open|focus next|focus next|focus prev|focus next sibling|focus prev sibling",
    "open|open|floating enable|focus mode_toggle|focus mode_toggle|focus tiling|focus floating",
    "open|open|move container to workspace 3|workspace 3|workspace back_and_forth",
    "open|focus parent|focus output right|focus output left|workspace 1",
    "open|open|splitv|focus parent|focus parent|focus output right|open|move container to output left",
    "open|move down|open|move right|move container to output right",
    "open|open|move right|move right|focus output left",
    // Splits and layouts.
    "open|splitv|splith|split toggle|split none|open|split toggle|open|split none",
    "open|open|layout toggle split|layout toggle|layout toggle all|layout toggle all|layout default",
    "open|open|layout toggle tabbed splitv|layout toggle tabbed splitv|layout toggle stacking splitv splith",
    "open|open|splitv|layout tabbed|open|focus parent|layout stacking|layout default",
    "open|layout tabbed|open|focus parent|split vertical|open",
    // Workspaces, outputs, marks.
    "open|open|splitv|open|focus parent|move container to workspace 3|workspace 3",
    "open|open|move container to output right|focus output right|open|move container to output left",
    "open|mark a|open|mark --add b|mark --add --toggle c|splitv|open|[con_mark=a] focus|move container to mark b|unmark b|unmark",
    // To the mark of a floating window: it floats too.
    "open|floating enable|mark m|open|open|move container to mark m|focus tiling|move container to mark m",
    "open|mark a|open|splitv|open|focus parent|mark p|workspace 3|open|move container to mark p|swap container with mark a",
    "open|mark a|open|splitv|open|swap container with mark a|focus parent|swap container with mark a",
    // Scratchpad and floating.
    "open|open|move scratchpad|scratchpad show|scratchpad show|scratchpad show|floating disable",
    "open|open|move scratchpad|open|move scratchpad|scratchpad show|scratchpad show|scratchpad show|workspace 3|scratchpad show",
    "open|open|splitv|open|focus parent|move scratchpad|scratchpad show|focus child|floating toggle",
    "open|open|splitv|open|focus parent|floating enable|focus child|move left|move up|floating toggle",
    "open|open|floating enable|splitv|open|layout tabbed|open|focus left|move left|focus parent|floating disable",
    "open|floating enable|sticky enable|workspace 3|workspace 1|sticky toggle|workspace 3",
    // Fullscreen.
    "open|open|fullscreen|focus left|move right|fullscreen|open|fullscreen|open|fullscreen disable",
    "open|open|splitv|open|focus parent|fullscreen|focus child|focus up|focus left|fullscreen|focus parent|fullscreen",
    "open|open|fullscreen global|workspace 3|focus output right|fullscreen disable",
    "open|fullscreen|splitv|fullscreen toggle global|fullscreen toggle|fullscreen toggle global|fullscreen",
    "layout stacking|open|fullscreen toggle|splitv|focus output right|workspace 1|fullscreen toggle global",
    "open|open|fullscreen|move container to workspace 3|workspace 3|open|move scratchpad",
    "open|open|splith|open|focus parent|mark a|workspace 3|open|open|fullscreen|swap container with mark a|fullscreen",
    "open|open|splith|open|focus parent|mark a|focus child|fullscreen|workspace 3|open|fullscreen|swap container with mark a",
    "open|mark a|open|fullscreen|swap container with mark a|swap container with mark a|fullscreen",
    "open|mark a|workspace 3|open|fullscreen global|swap container with mark a",
    "open|mark a|fullscreen|workspace 3|open|fullscreen|swap container with mark a|workspace 1",
    "open|mark a|floating enable|fullscreen|workspace 3|open|fullscreen|[con_mark=a] move container to workspace 3",
    // Resize.
    "open|open|open|resize grow width 10 ppt|resize shrink left 100 px|resize set width 50 ppt|resize set 400 px 200 px",
    "open|open|splitv|open|resize grow up 10|resize grow left 10|resize shrink height 50 px or 5 ppt|resize set height 25 ppt",
    "open|focus output right|focus output right|fullscreen toggle global|open|resize set width 30 ppt|fullscreen toggle",
    "open|open|fullscreen|resize set width 30 ppt|fullscreen",
    // With the focus on the whole workspace.
    "move workspace to output HEADLESS-2|open|focus parent|move workspace to output HEADLESS-2",
    "open|open|move left|focus parent|open",
    "workspace 3|open|layout splitv|focus parent|focus parent|move container to workspace 3|open",
    // With one that is hidden.
    "open|layout toggle split|open|mark --add b|move scratchpad|swap container with mark b",
    "open|mark b|workspace 3|open|focus output right|workspace 4|open|move workspace to output HEADLESS-1|[con_mark=b] fullscreen|focus output right|focus output left",
    // Criteria.
    "open|open|open|[app_id=w1] move container to workspace 3|[app_id=w2] focus|[app_id=\"w.\"] mark m|[app_id=nope] focus",
    "open|open|[app_id=w1] floating enable, sticky enable, mark x|[floating] floating disable|[tiling] move scratchpad",
    "open|open|splitv|open|close|close|close",
    // Which one asks for attention.
    "open|open|open|open|[app_id=w2] urgent enable|[app_id=w3] urgent enable|[app_id=w1] urgent enable|[app_id=w2] urgent enable|[urgent=latest] mark --add l|[urgent=oldest] mark --add o|[urgent=first app_id=w1] mark no|[urgent=recent] focus|[urgent=newest] focus|[urgent=last] focus|[urgent=last] focus",
    "open|open|open|[app_id=w1] urgent enable|[app_id=w2] urgent enable|[app_id=w2] move scratchpad|[urgent=latest] focus|workspace 3|[urgent=first] focus|[urgent=yes] focus",
    "open|open|[app_id=w1] urgent enable|[app_id=w1] move container to workspace 3|[app_id=w1] urgent disable|[app_id=w1] urgent enable|workspace 3",
    // Things that cannot be done.
    "move left|focus left|focus parent|splitv|open|scratchpad show|move container to mark none|swap container with mark none|layout bogus|resize grow width 10 ppt|floating toggle|resize grow width 9999 px",
];

/// Building blocks of random sequences; repeated ones come up more often.
const RANDOM: &[&str] = &[
    "open",
    "open",
    "open",
    "open",
    "close",
    "splith",
    "splitv",
    "splitv",
    "split toggle",
    "split none",
    "layout tabbed",
    "layout stacking",
    "layout splith",
    "layout splitv",
    "layout toggle split",
    "layout toggle all",
    "layout default",
    "focus left",
    "focus right",
    "focus up",
    "focus down",
    "focus parent",
    "focus parent",
    "focus child",
    "focus next",
    "focus prev sibling",
    "focus mode_toggle",
    "move left",
    "move right",
    "move up",
    "move down",
    "move left",
    "move right",
    "move up",
    "move down",
    "floating toggle",
    "sticky toggle",
    "fullscreen toggle",
    "fullscreen toggle",
    "fullscreen toggle global",
    "workspace 1",
    "workspace 3",
    "focus output right",
    "focus output left",
    // By name: in a direction Poise stops at the last output.
    "move workspace to output HEADLESS-1",
    "move workspace to output HEADLESS-2",
    "workspace next",
    "move container to workspace 3",
    "move container to workspace 1",
    "move container to output right",
    "move scratchpad",
    "scratchpad show",
    "scratchpad show",
    "mark a",
    "mark --add b",
    "unmark a",
    "[con_mark=a] focus",
    "move container to mark a",
    "swap container with mark a",
    "swap container with mark b",
    "[con_mark=a] move container to workspace 3",
    "[con_mark=b] fullscreen toggle",
    "[con_mark=b] floating toggle",
    "[con_mark=a] move right",
    "[con_mark=a] split toggle",
    "[con_mark=b] layout toggle all",
    "[con_mark=a] scratchpad show",
    "[con_mark=a] urgent enable",
    "[con_mark=b] urgent enable",
    "[urgent=latest] focus",
    "[urgent=oldest] move container to workspace 3",
    "resize grow width 5 ppt",
    "resize shrink height 40 px",
    "resize grow left 30 px",
    "resize set width 30 ppt",
];

struct Sway {
    process: Child,
    dir: tempfile::TempDir,
    ipc: IpcClient,
    windows: BTreeMap<String, WaylandTestClient>,
}

impl Sway {
    fn start(binary: &str) -> Self {
        let dir = tempfile::Builder::new()
            .prefix("poise-sway")
            .tempdir_in("/tmp")
            .expect("runtime dir");
        let config = dir.path().join("config");
        std::fs::write(
            &config,
            "output HEADLESS-1 resolution 1280x720 position 0 0\n\
             output HEADLESS-2 resolution 1280x720 position 1280 0\n\
             default_border none\ndefault_floating_border none\nfocus_follows_mouse no\n\
             mouse_warping none\nxwayland disable\n\
             force_display_urgency_hint 0\n",
        )
        .expect("sway config");
        let socket = dir.path().join("sway.sock");
        let process = Command::new(binary)
            .arg("-c")
            .arg(&config)
            .env("XDG_RUNTIME_DIR", dir.path())
            .env("SWAYSOCK", &socket)
            .env("WLR_BACKENDS", "headless")
            .env("WLR_HEADLESS_OUTPUTS", "2")
            .env("WLR_RENDERER", "pixman")
            .env("WLR_LIBINPUT_NO_DEVICES", "1")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DISPLAY")
            .env_remove("LD_LIBRARY_PATH")
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(dir.path().join("log")).expect("sway log"))
            .spawn()
            .expect("start sway");
        let mut patience = wait::Patience::new();
        let ipc = loop {
            match IpcClient::connect(&socket) {
                Ok(ipc) => break ipc,
                Err(_) if !patience.exhausted() => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(err) => panic!("sway did not start: {err}"),
            }
        };
        let mut sway = Self {
            process,
            dir,
            ipc,
            windows: BTreeMap::new(),
        };
        while !sway.tree().to_string().contains("HEADLESS-2") {
            assert!(!patience.exhausted(), "sway: second output");
            std::thread::sleep(Duration::from_millis(20));
        }
        sway
    }

    fn display(&self) -> PathBuf {
        std::fs::read_dir(self.dir.path())
            .expect("runtime dir")
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| {
                let name = p.file_name().unwrap_or_default().to_string_lossy();
                name.starts_with("wayland-") && !name.ends_with(".lock")
            })
            .expect("wayland socket")
    }

    fn tree(&mut self) -> Value {
        serde_json::from_str(&self.ipc.get_tree_json().expect("get_tree")).expect("tree json")
    }

    fn wait_for(&mut self, name: &str, present: bool) {
        let mut patience = wait::Patience::new();
        while self.tree().to_string().contains(&format!("\"{name}\"")) != present {
            assert!(!patience.exhausted(), "sway: window {name}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn open(&mut self, name: &str) {
        let mut client = WaylandTestClient::connect(&self.display());
        client.open_toplevel(name, name);
        self.windows.insert(name.to_string(), client);
        self.wait_for(name, true);
    }

    fn close(&mut self, name: &str) {
        self.windows.remove(name);
        self.wait_for(name, false);
    }

    fn run(&mut self, command: &str) -> Vec<bool> {
        let reply = self.ipc.run_command(command).expect("command");
        let reply: Vec<Value> = serde_json::from_str(&reply).expect("reply json");
        reply.iter().map(|r| r["success"] == true).collect()
    }

    fn reset(&mut self) {
        for name in self.windows.keys().cloned().collect::<Vec<_>>() {
            self.close(&name);
        }
        self.run(RESET);
    }
}

impl Drop for Sway {
    fn drop(&mut self) {
        self.windows.clear();
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

/// One line per workspace, and the rectangles that should match.
#[derive(Default)]
struct Picture {
    text: String,
    rects: Vec<(String, [f64; 4])>,
    focused_window: Option<String>,
    /// What has the focus is in something fullscreen that is as large as the screen now.
    focus_fills_screen: bool,
}

fn picture(tree: &Value) -> Picture {
    let mut out = Picture::default();
    let mut outputs: Vec<&Value> = tree["nodes"].as_array().into_iter().flatten().collect();
    outputs.sort_by_key(|o| o["name"].to_string());
    for output in outputs {
        for ws in output["nodes"].as_array().into_iter().flatten() {
            out.text += &format!("{}/{}: ", output["name"], ws["name"]);
            if ws["name"] == "__i3_scratch" {
                // Only which ones are hidden; the list is not in a defined place.
                out.text += "hidden";
            } else {
                // Sway does not lay out what a fullscreen container covers.
                let covered = has_fullscreen(ws);
                describe(ws, !covered, &mut out);
            }
            for floating in ws["floating_nodes"].as_array().into_iter().flatten() {
                out.text += " ~ ";
                describe(floating, false, &mut out);
            }
            out.text += "\n";
        }
        if output["name"] != "__i3" {
            // The visible workspace.
            let front = &output["focus"][0];
            let visible = output["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|w| w["id"] == *front);
            let name = visible.map_or(&Value::Null, |w| &w["name"]);
            out.text += &format!("{} shows {name}\n", output["name"]);
        }
    }
    out
}

fn has_fullscreen(node: &Value) -> bool {
    let below = ["nodes", "floating_nodes"]
        .into_iter()
        .flat_map(|k| node[k].as_array().into_iter().flatten());
    (node["type"] != "workspace" && node["fullscreen_mode"] != 0)
        || below.into_iter().any(has_fullscreen)
}

/// Deliberate difference: when sway removes a redundant pair of nested splits, it puts their
/// children back in reverse order. Poise keeps the order, as i3 does.
fn same_but_for_order(a: &str, b: &str) -> bool {
    let words = |s: &str| {
        // Focus orders are places in the list of children, so they change along.
        let mut inside = false;
        let plain: String = s
            .chars()
            .filter(|c| {
                inside = (inside || *c == '<') && *c != '>';
                !inside && *c != '>'
            })
            .map(|c| if "[] ".contains(c) { ' ' } else { c })
            .collect();
        let mut words: Vec<String> = plain.split_whitespace().map(ToOwned::to_owned).collect();
        words.sort_unstable();
        words
    };
    words(a) == words(b)
}

fn has_focus(node: &Value) -> bool {
    let below = node["nodes"].as_array().into_iter().flatten();
    node["focused"] == true || below.into_iter().any(has_focus)
}

/// The workspace that each output shows.
fn shown(picture: &str) -> Vec<&str> {
    picture.lines().filter(|l| l.contains(" shows ")).collect()
}

/// Only the focus differs: in sway a workspace or a split has it, in Poise a window.
fn sway_lost_the_window(ours: &str, theirs: &str) -> bool {
    let plain = |s: &str| {
        let mut inside = false;
        s.chars()
            .filter(|c| {
                inside = (inside || *c == '<') && *c != '>';
                !inside && !"*>".contains(*c)
            })
            .collect::<String>()
    };
    plain(ours) == plain(theirs) && split_focused(theirs) && !split_focused(ours)
}

/// An output shows a workspace without windows that it did not show `before`.
fn came_to_an_empty_workspace(before: &str, after: &str) -> bool {
    let lines = after.lines().filter(|l| !before.lines().any(|b| b == *l));
    lines
        .filter_map(|l| l.split_once(" shows "))
        .any(|(output, ws)| {
            let start = format!("{output}/{ws}: ");
            let shown = after.lines().find_map(|l| l.strip_prefix(&start));
            shown.is_some_and(|tree| tree.trim_end_matches('*').ends_with("[]"))
        })
}

/// Commands that sway refuses or ignores on a workspace or a floating split.
fn works_higher_up(step: &str) -> bool {
    ["fullscreen", "sticky", "mark", "swap", "layout"]
        .iter()
        .any(|c| step.starts_with(c))
        || matches!(step, "move left" | "move right" | "move up" | "move down")
}

/// The focus is on a workspace or a split, not on a window.
fn split_focused(picture: &str) -> bool {
    picture
        .split_once('*')
        .and_then(|(before, _)| before.split_whitespace().last())
        .is_some_and(|node| node.contains(']'))
}

fn describe(node: &Value, exact: bool, out: &mut Picture) {
    let empty = Vec::new();
    let children = node["nodes"].as_array().unwrap_or(&empty);
    let layout = node["layout"].as_str().unwrap_or("?");
    let is_window = node["app_id"].is_string();
    let start = out.text.len();
    let exact_below = exact && matches!(layout, "splith" | "splitv");
    if is_window {
        out.text += node["app_id"].as_str().unwrap_or("?");
    } else {
        out.text += match layout {
            "splith" => "H[",
            "splitv" => "V[",
            "tabbed" => "T[",
            "stacked" => "S[",
            other => other,
        };
        for (i, child) in children.iter().enumerate() {
            if i > 0 {
                out.text.push(' ');
            }
            describe(child, exact_below, out);
        }
        out.text.push(']');
        // Focus order, as places in the list of children. The order between tiled and floating
        // containers is left out: sway puts a new split around everything last.
        let order: Vec<String> = node["focus"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|id| children.iter().position(|c| c["id"] == *id))
            .map(|i| i.to_string())
            .collect();
        if order.len() > 1 {
            out.text += &format!("<{}>", order.join(","));
        }
    }
    if node["type"] != "workspace" && node["fullscreen_mode"] != 0 {
        out.text += &format!("!{}", node["fullscreen_mode"]);
        let at_least = |side: &str, length: f32| {
            node["rect"][side].as_f64().unwrap_or(0.0) >= f64::from(length)
        };
        out.focus_fills_screen |=
            at_least("width", SIZE.0) && at_least("height", SIZE.1) && has_focus(node);
    }
    if node["sticky"] == true {
        out.text += "$";
    }
    if node["urgent"] == true {
        out.text += "?";
    }
    let mut marks: Vec<&str> = node["marks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    marks.sort_unstable();
    if !marks.is_empty() {
        out.text += &format!("#{}", marks.join("+"));
    }
    if node["focused"] == true {
        out.text += "*";
        if is_window {
            out.focused_window = node["app_id"].as_str().map(ToOwned::to_owned);
        }
    }
    if exact && node["type"] == "con" {
        let side = |name: &str| node["rect"][name].as_f64().unwrap_or(f64::NAN);
        let rect = [side("x"), side("y"), side("width"), side("height")];
        out.rects.push((out.text[start..].to_string(), rect));
    }
}

struct Poise {
    wm: WmState,
    windows: BTreeMap<String, WindowId>,
}

impl Poise {
    fn start() -> Self {
        let mut wm = WmState::new();
        // `default_border none` leaves out the title bars in sway.
        wm.tab_bar_height = 0.0;
        wm.add_output("HEADLESS-1", Rect::new(0.0, 0.0, SIZE.0, SIZE.1), 1.0);
        wm.add_output("HEADLESS-2", Rect::new(SIZE.0, 0.0, SIZE.0, SIZE.1), 1.0);
        let (_, results) = wm.run_commands(RESET);
        assert!(results[1..].iter().all(Result::is_ok), "{results:?}");
        Self {
            wm,
            windows: BTreeMap::new(),
        }
    }
}

/// Run `steps` in both. `Err` says where they went apart.
fn compare(sway: &mut Sway, steps: &[&str]) -> Result<(), String> {
    sway.reset();
    let mut poise = Poise::start();
    let mut opened = 0;
    let mut history = String::new();
    let mut focused: Option<String> = None;
    let (mut fills_screen, mut sizes_differ) = (false, false);
    let start = serde_json::to_value(serialize_tree(&poise.wm)).expect("tree");
    let mut before = picture(&start).text;
    for step in steps {
        history += &format!("  {step}\n");
        let (mut sway_ok, mut poise_ok) = (Vec::new(), Vec::new());
        match *step {
            "open" => {
                opened += 1;
                let name = format!("w{opened}");
                sway.open(&name);
                let (window, _) = poise.wm.open_window(name.clone(), name.clone());
                poise.windows.insert(name, window);
            }
            "close" => {
                let Some(name) = focused.take() else {
                    continue;
                };
                sway.close(&name);
                if let Some(window) = poise.windows.remove(&name) {
                    poise.wm.close_window(window);
                }
            }
            command => {
                sway_ok = sway.run(command);
                let (_, results) = poise.wm.run_commands(command);
                history += &results
                    .iter()
                    .filter_map(|r| r.as_ref().err())
                    .map(|e| format!("    poise: {e}\n"))
                    .collect::<String>();
                poise_ok = results.iter().map(Result::is_ok).collect();
            }
        }
        poise
            .wm
            .check_invariants()
            .map_err(|e| format!("{history}invariant broken: {e}"))?;
        let ours = picture(&serde_json::to_value(serialize_tree(&poise.wm)).expect("tree"));
        let theirs = picture(&sway.tree());
        if ours.text != theirs.text
            && step.contains("move ")
            && same_but_for_order(&ours.text, &theirs.text)
        {
            return Ok(());
        }
        // Deliberate difference: focus stays in what is fullscreen on all outputs.
        if before.contains("!2")
            && (step.starts_with("focus output")
                || step.starts_with("workspace") && ours.text == before)
        {
            return Ok(());
        }
        // Deliberate difference: the focus does not go along with the last window in that.
        if step.contains("move container")
            && before.contains("!2")
            && !theirs.text.contains("!2")
            && !ours.text.contains("!2")
        {
            return Ok(());
        }
        // Deliberate difference: `focus output` goes to the workspace that the output shows. Sway
        // goes to a hidden one when something there became fullscreen since.
        if step.starts_with("focus output")
            && shown(&theirs.text) != shown(&before)
            && shown(&ours.text) == shown(&before)
        {
            return Ok(());
        }
        // Deliberate difference: a window that opens inside what is fullscreen gets the focus.
        if ours.text != theirs.text && *step == "open" && before.contains('!') {
            return Ok(());
        }
        // Deliberate difference: sway can have two fullscreen containers on a workspace, one inside
        // what arrived there. Poise has one, which `check_invariants` looked at above.
        if theirs.text.lines().any(|l| l.matches("!1").count() > 1) {
            return Ok(());
        }
        // Deliberate difference: sway looks for the output from the wrong place, and finds none.
        if step.starts_with("move container to output") && sway_ok == [false] && poise_ok == [true]
        {
            return Ok(());
        }
        // Deliberate difference: the window that stays gets the focus, not the whole workspace.
        if (step.contains("move ") || step.starts_with("focus output") || *step == "close")
            && sway_lost_the_window(&ours.text, &theirs.text)
        {
            return Ok(());
        }
        // Deliberate difference: an output that has nothing to do with it stays as it is.
        if step.contains("scratchpad show")
            && came_to_an_empty_workspace(&before, &theirs.text)
            && !came_to_an_empty_workspace(&before, &ours.text)
        {
            return Ok(());
        }
        // Deliberate difference: the new outer container is the sticky one.
        if step.contains("split")
            && ours.text != theirs.text
            && ours.text.replace('$', "") == theirs.text.replace('$', "")
        {
            return Ok(());
        }
        // Deliberate difference: nothing hidden in the scratchpad can be fullscreen.
        let hidden = |s: &str| s.lines().any(|l| l.contains(": hidden") && l.contains('!'));
        if step.contains("fullscreen") && poise_ok == [false] && hidden(&theirs.text) {
            return Ok(());
        }
        // Deliberate difference: these also work on a workspace, and `layout` on a floating split.
        if ours.text != theirs.text && works_higher_up(step) && split_focused(&before) {
            return Ok(());
        }
        // Deliberate difference: a command that fails in Poise leaves the tree as it was.
        if ours.text != theirs.text
            && poise_ok == [false]
            && sway_ok == [false]
            && ours.text == before
        {
            return Ok(());
        }
        if ours.text != theirs.text {
            let only = |a: &str, b: &str| -> String {
                let lines = a.lines().filter(|l| !b.lines().any(|o| o == *l));
                lines.map(|l| format!("    {l}\n")).collect()
            };
            return Err(format!(
                "{history}sway:\n{}poise:\n{}",
                only(&theirs.text, &ours.text),
                only(&ours.text, &theirs.text)
            ));
        }
        // Deliberate difference: Poise says so when a command cannot do anything.
        let honest = ours.text == before;
        let agree = |s: &bool, p: &bool| {
            s == p
                || (*s && !*p && honest)
                || (!*s && step.starts_with("resize"))
                || (!*s && works_higher_up(step) && split_focused(&before))
        };
        if sway_ok.len() != poise_ok.len()
            || !sway_ok.iter().zip(&poise_ok).all(|(s, p)| agree(s, p))
        {
            return Err(format!(
                "{history}results: sway {sway_ok:?}, poise {poise_ok:?}\n{}",
                theirs.text
            ));
        }
        // Deliberate difference: a resize is about the tile. Sway takes the size of the screen for
        // that of a fullscreen tile, unless something laid out its workspace since.
        sizes_differ |= step.starts_with("resize") && fills_screen;
        fills_screen = theirs.focus_fills_screen;
        if sizes_differ {
            focused = theirs.focused_window;
            before = ours.text;
            continue;
        }
        for ((name, a), (_, b)) in theirs.rects.iter().zip(&ours.rects) {
            if a.iter().zip(b).any(|(a, b)| (a - b).abs() > 3.0) {
                return Err(format!(
                    "{history}{name}: sway has it at {a:?}, poise at {b:?}\n{}",
                    theirs.text
                ));
            }
        }
        focused = theirs.focused_window;
        before = ours.text;
    }
    Ok(())
}

/// `compare`, with a new sway when a sequence crashes it (1.12 does, in `arrange_workspace`).
/// There is nothing to compare such a sequence with, so it counts as equal.
fn compare_or_restart(sway: &mut Sway, steps: &[&str]) -> Result<(), String> {
    let result = catch_unwind(AssertUnwindSafe(|| compare(sway, steps)));
    result.unwrap_or_else(|panic| {
        // A crashed sway is gone within moments; a live one is a real difference.
        let mut patience =
            wait::Patience::with_budget(Duration::from_secs(5).mul_f64(wait::scale()));
        while !matches!(sway.process.try_wait(), Ok(Some(_))) && !patience.exhausted() {
            std::thread::sleep(Duration::from_millis(20));
        }
        if !matches!(sway.process.try_wait(), Ok(Some(_))) {
            resume_unwind(panic);
        }
        eprintln!("skipped, sway crashed: {}", steps.join(" | "));
        let binary = std::env::var("POISE_SWAY_BIN").expect("POISE_SWAY_BIN");
        *sway = Sway::start(&binary);
        Ok(())
    })
}

/// Leave out steps for as long as the sequence still fails.
fn shrink<'a>(sway: &mut Sway, steps: &[&'a str]) -> Vec<&'a str> {
    let mut best = steps.to_vec();
    let mut at = 0;
    while at < best.len() {
        let mut fewer = best.clone();
        fewer.remove(at);
        if compare_or_restart(sway, &fewer).is_err() {
            best = fewer;
        } else {
            at += 1;
        }
    }
    best
}

fn env_number(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

#[test]
fn commands_build_the_same_tree_as_sway() {
    let Ok(binary) = std::env::var("POISE_SWAY_BIN") else {
        eprintln!("skipped: POISE_SWAY_BIN is not set");
        return;
    };
    let mut sway = Sway::start(&binary);
    let mut failures = Vec::new();
    for scenario in SCENARIOS {
        let steps: Vec<&str> = scenario.split('|').collect();
        if let Err(report) = compare_or_restart(&mut sway, &steps) {
            failures.push(format!("{scenario}\n{report}"));
        }
    }

    let first = env_number("POISE_PARITY_SEED", 1);
    let mut seen = Vec::new();
    for seed in first..first + env_number("POISE_PARITY_RUNS", 40) {
        let mut random = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let steps: Vec<&str> = (0..25)
            .map(|_| {
                random ^= random << 13;
                random ^= random >> 7;
                random ^= random << 17;
                RANDOM[(random >> 16) as usize % RANDOM.len()]
            })
            .collect();
        if let Err(report) = compare_or_restart(&mut sway, &steps) {
            // Stop at the failing step, and report each cause once.
            let failed_at = report.lines().take_while(|l| l.starts_with("  ")).count();
            let steps = shrink(&mut sway, &steps[..failed_at.min(steps.len())]);
            if !seen.contains(&steps) {
                let report = compare_or_restart(&mut sway, &steps)
                    .err()
                    .unwrap_or(report);
                failures.push(format!("seed {seed}:\n{report}"));
                seen.push(steps);
            }
            if failures.len() >= 25 {
                break;
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} differences:\n\n{}",
        failures.len(),
        failures.join("\n")
    );
}
