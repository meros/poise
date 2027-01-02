//! A real GTK 4 app. The program is that of `poise-harness` (`tests/clients/gtk-probe.c`), and
//! `POISE_GTK_PROBE` names it. Without it the test only says that it did not run.

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use poise_types::SurfaceId;

use crate::support::{Desk, screen};

const KEY_W: u32 = 17;

struct App(Child);

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Wait until this is there.
#[track_caller]
fn wait<T>(app: &mut App, what: &str, mut look: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(found) = look() {
            return found;
        }
        assert!(app.0.try_wait().unwrap().is_none(), "{what}: GTK ended");
        assert!(Instant::now() < until, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn windows(desk: &Desk) -> Vec<(SurfaceId, Option<String>)> {
    desk.with(|tiny| {
        let clients = &tiny.clients;
        let all = clients.surfaces.ids();
        let all = all.filter_map(|s| Some((s, clients.toplevel_wish(s)?.title)));
        all.collect()
    })
}

fn picture(desk: &Desk) -> Vec<u32> {
    desk.with(|tiny| {
        tiny.draw();
        tiny.screens[0].pixels.clone()
    })
}

#[test]
fn a_gtk_app_opens_is_typed_into_and_closes() {
    let Some(program) = std::env::var_os("POISE_GTK_PROBE") else {
        eprintln!("NOT RUN: POISE_GTK_PROBE does not name the GTK program");
        return;
    };
    let desk = Desk::new();
    let home = tempfile::tempdir().unwrap();
    let app = Command::new(program)
        .env("XDG_RUNTIME_DIR", home.path())
        .env("HOME", home.path())
        .env("WAYLAND_DISPLAY", desk.socket())
        .env("GDK_BACKEND", "wayland")
        .env("GSK_RENDERER", "cairo")
        .env("GTK_A11Y", "none")
        .env("GSETTINGS_BACKEND", "memory")
        .env("MALLOC_PERTURB_", "85")
        .env_remove("DISPLAY")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .stdout(Stdio::null())
        .spawn()
        .expect("start the GTK program");
    let mut app = App(app);
    let probe = wait(&mut app, "its window", || {
        let named = |(_, title): &(_, Option<String>)| title.as_deref() == Some("probe");
        Some(windows(&desk).into_iter().find(named)?.0)
    });
    let drawn = |desk: &Desk| picture(desk).iter().filter(|p| **p != 0xff00_0000).count();
    wait(&mut app, "its picture", || {
        (drawn(&desk) > 300 * 200).then_some(())
    });

    // There is no panel, so GTK makes the bar a window too, and the later one is above.
    desk.point(200, 200);
    // It shows that it has the keyboard. After that only a cursor blinks.
    std::thread::sleep(Duration::from_millis(500));
    let before = picture(&desk);
    desk.with(|tiny| {
        for _ in 0..20 {
            tiny.key(KEY_W, true);
            tiny.key(KEY_W, false);
        }
    });
    wait(&mut app, "what was typed", || {
        let now = picture(&desk);
        let other = now.iter().zip(&before).filter(|(now, old)| now != old);
        (other.count() > 400).then_some(())
    });

    desk.with(|tiny| tiny.set_screens(vec![]));
    std::thread::sleep(Duration::from_millis(300));
    desk.with(|tiny| tiny.set_screens(vec![screen(1)]));
    wait(&mut app, "the screen is back", || {
        (drawn(&desk) > 300 * 200).then_some(())
    });
    desk.with(move |tiny| tiny.clients.close_toplevel(probe));
    wait(&mut app, "its window closes", || {
        windows(&desk).iter().all(|w| w.0 != probe).then_some(())
    });
}
