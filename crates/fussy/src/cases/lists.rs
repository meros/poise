//! What a task bar and a workspace switcher get to know.

use std::collections::HashSet;

use crate::case::{Case, Group, Need, Outcome};
use crate::client::A;
use crate::stage::{App, Stage};

pub static WINDOWS: Case = Case {
    name: "window-list",
    group: Group::Capture,
    title: "What a task bar knows",
    to_do: "Nothing.",
    expect: "Both lists have every window, with its title of now, and the bar can bring one to the front and close it.",
    needs: &[
        Need::Global("ext_foreign_toplevel_list_v1", 1),
        Need::Global("zwlr_foreign_toplevel_manager_v1", 1),
    ],
    changes: None,
    run: windows,
};

pub static WORKSPACES: Case = Case {
    name: "workspace-list",
    group: Group::Capture,
    title: "What a workspace switcher knows",
    to_do: "Nothing.",
    expect: "It hears of every workspace, and which one is shown.",
    needs: &[Need::Global("ext_workspace_manager_v1", 1)],
    changes: None,
    run: workspaces,
};

/// `zwlr_foreign_toplevel_handle_v1.state`
const IS_ACTIVE: u32 = 2;

/// The last text of an event on each object that a list made, that is not gone.
fn entries(s: &Stage, bar: App, list: u32, what: &str) -> Vec<(u32, String)> {
    let all = s[bar].of(list, "toplevel").map(|e| e.word(0));
    let here = all.filter(|h| s[bar].count(*h, "closed") == 0);
    here.map(|h| {
        let last = s[bar].of(h, what).last();
        (h, last.map(|e| e.text(0)).unwrap_or_default())
    })
    .collect()
}

fn windows(s: &mut Stage) -> Outcome {
    let bar = s.app("task bar")?;
    let new = s.global(bar, "ext_foreign_toplevel_list_v1")?;
    let old = s.global(bar, "zwlr_foreign_toplevel_manager_v1")?;
    let app = s.app("app")?;
    let first = s.window(app, "The first", "")?;
    let second = s.window(app, "The second", "")?;
    let have = |s: &Stage, title: &str| {
        [new, old].map(|list| {
            let of = entries(s, bar, list, "title");
            of.iter().filter(|(_, t)| t == title).count()
        })
    };
    s.expect("Both lists have both windows, once", |s| {
        have(s, "The first") == [1, 1] && have(s, "The second") == [1, 1]
    })?;
    let names = entries(s, bar, new, "identifier");
    let different: HashSet<&String> = names.iter().map(|(_, n)| n).collect();
    s.check(
        "Each window has a name of its own",
        different.len() == names.len() && !different.contains(&String::new()),
    )?;
    let apps = |list| {
        let titles = entries(s, bar, list, "title");
        let ids = entries(s, bar, list, "app_id");
        let own = titles
            .iter()
            .zip(&ids)
            .filter(|((_, t), _)| t.starts_with("The "));
        own.filter(|(_, (_, id))| id == "fussy").count()
    };
    let right = apps(new) == 2 && apps(old) == 2;
    s.check("Both know which app they are of", right)?;

    s[app].call(first.role, "set_title", vec![A::S("Another title")]);
    s[app].call(first.surface, "commit", vec![]);
    s.expect("Both hear a new title", |s| {
        have(s, "Another title") == [1, 1] && have(s, "The first") == [0, 0]
    })?;

    let find = |s: &Stage, title: &str| {
        let of = entries(s, bar, old, "title");
        of.iter().find(|(_, t)| t == title).map_or(0, |(h, _)| *h)
    };
    let seat = s.global(bar, "wl_seat")?;
    let is_active = |s: &Stage, handle: u32| {
        let last = s[bar].of(handle, "state").last();
        last.is_some_and(|e| e.list(0).contains(&IS_ACTIVE))
    };
    for title in ["Another title", "The second", "Another title"] {
        let handle = find(s, title);
        s[bar].call(handle, "activate", vec![A::O(seat)]);
        s.expect(&format!("The bar brings \"{title}\" to the front"), |s| {
            is_active(s, handle)
        })?;
    }
    let other = find(s, "The second");
    s.check("Only one window is in front", !is_active(s, other))?;
    s[bar].call(other, "close", vec![]);
    s.expect("The app is asked to close its window", |s| {
        s[app].count(second.role, "close") > 0
    })?;
    s.close(app, second);
    s.expect("Both hear that it is gone", |s| {
        have(s, "The second") == [0, 0]
    })
}

fn workspaces(s: &mut Stage) -> Outcome {
    let bar = s.app("switcher")?;
    let list = s.global(bar, "ext_workspace_manager_v1")?;
    s.expect("The switcher hears of all of them at once", |s| {
        s[bar].count(list, "done") > 0
    })?;
    let all: Vec<u32> = s[bar].of(list, "workspace").map(|e| e.word(0)).collect();
    let groups: Vec<u32> = s[bar]
        .of(list, "workspace_group")
        .map(|e| e.word(0))
        .collect();
    s.check("There is a workspace", !all.is_empty())?;
    let name = |w: &u32| s[bar].of(*w, "name").last().map(|e| e.text(0));
    let names: Vec<String> = all.iter().filter_map(name).collect();
    let right = names.len() == all.len();
    s.note(format!("They are called {}", names.join(", ")));
    s.check("Each has a name", right)?;
    let shown = all.iter().filter(|w| {
        let last = s[bar].of(**w, "state").last();
        last.is_some_and(|e| e.word(0) & 1 != 0)
    });
    let right = shown.count() >= 1;
    s.check("One of them is shown", right)?;
    let entered = |g: &u32| s[bar].of(*g, "workspace_enter").map(|e| e.word(0));
    let placed: HashSet<u32> = groups.iter().flat_map(entered).collect();
    s.check(
        "Each belongs to a group",
        all.iter().all(|w| placed.contains(w)),
    )
}
