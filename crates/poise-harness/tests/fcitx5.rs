//! A real input method, fcitx5, types Japanese and Chinese into an app.
//!
//! `POISE_FCITX5` names it (`nix/fcitx5-for-tests.nix`); the dev shell sets it.

use std::process::{Child, Command, Stdio};

use poise_harness::HeadlessCompositor;
use poise_harness::common::{run, still_config};
use poise_harness::raw_client::{A, RawClient};
use poise_harness::wait::wait_for;
use tempfile::TempDir;

struct Fcitx {
    child: Child,
    /// Its settings and what it learns.
    _home: TempDir,
}

impl Fcitx {
    fn start(desk: &HeadlessCompositor, language: &str) -> Option<Self> {
        let Some(program) = std::env::var_os("POISE_FCITX5") else {
            assert!(
                std::env::var_os("POISE_REQUIRE_FCITX5").is_none(),
                "POISE_FCITX5 does not name fcitx5"
            );
            eprintln!("NOT RUN: POISE_FCITX5 does not name fcitx5");
            return None;
        };
        let home = tempfile::tempdir().expect("a folder");
        let settings = home.path().join(".config/fcitx5");
        std::fs::create_dir_all(&settings).expect("a folder");
        let profile = format!(
            "[Groups/0]\nName=Default\nDefault Layout=us\nDefaultIM={language}\n\n\
             [Groups/0/Items/0]\nName=keyboard-us\nLayout=\n\n\
             [Groups/0/Items/1]\nName={language}\nLayout=\n\n[GroupOrder]\n0=Default\n"
        );
        std::fs::write(settings.join("profile"), profile).expect("written");
        let on = "[Behavior]\nActiveByDefault=True\n";
        std::fs::write(settings.join("config"), on).expect("written");
        // At its first start Rime makes its dictionaries, of each way to write that it has. One is enough.
        let rime = home.path().join(".local/share/fcitx5/rime");
        std::fs::create_dir_all(&rime).expect("a folder");
        let one = "patch:\n  schema_list:\n    - schema: luna_pinyin\n";
        std::fs::write(rime.join("default.custom.yaml"), one).expect("written");
        let parts = format!("wayland,waylandim,keyboard,classicui,{language}");
        let child = Command::new(program)
            .args(["--disable", "all", "--enable", &parts])
            .env("HOME", home.path())
            .env("XDG_CONFIG_HOME", home.path().join(".config"))
            .env("XDG_DATA_HOME", home.path().join(".local/share"))
            .env("XDG_CACHE_HOME", home.path().join(".cache"))
            .env("XDG_RUNTIME_DIR", home.path())
            .env("WAYLAND_DISPLAY", &desk.wayland_socket)
            .env("LC_ALL", "C.UTF-8")
            .env_remove("DISPLAY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .stdin(Stdio::null())
            .spawn()
            .expect("start fcitx5");
        Some(Self { child, _home: home })
    }
}

impl Drop for Fcitx {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// An app with a text field.
struct Editor {
    c: RawClient,
    field: u32,
    /// How often it has told of its field.
    said: u32,
    text: String,
    /// What is not written yet.
    draft: String,
}

impl Editor {
    fn open(desk: &HeadlessCompositor, title: &str) -> Self {
        let mut c = RawClient::connect(&desk.wayland_socket);
        let seat = c.global("wl_seat");
        c.call(seat, "get_keyboard", vec![]);
        let manager = c.global("zwp_text_input_manager_v3");
        let field = c.call(manager, "get_text_input", vec![A::O(seat)]);
        c.window(title);
        Self {
            c,
            field,
            said: 0,
            text: String::new(),
            draft: String::new(),
        }
    }

    fn says(&mut self, request: &str) {
        self.c.call(self.field, request, vec![]);
        let place = vec![A::I(100), A::I(50), A::I(2), A::I(20)];
        self.c.call(self.field, "set_cursor_rectangle", place);
        self.c.call(self.field, "commit", vec![]);
        self.said += 1;
    }

    /// Take what came. A toolkit turns its field on when it hears that an input method is there.
    fn read(&mut self) {
        self.c.roundtrip();
        let (mut draft, mut text) = (String::new(), String::new());
        for e in std::mem::take(&mut self.c.events) {
            if e.object != self.field {
                continue;
            }
            match &*e.name {
                "enter" => self.says("enable"),
                "leave" => {
                    self.says("disable");
                    self.draft.clear();
                }
                "preedit_string" => draft = e.text(0),
                "commit_string" => text = e.text(0),
                "done" => {
                    // 0: for what the field was before. The text counts all the same.
                    assert!([0, self.said].contains(&e.word(0)), "{e:?}");
                    self.text += &std::mem::take(&mut text);
                    self.draft = std::mem::take(&mut draft);
                }
                other => panic!("{other}"),
            }
        }
    }

    #[track_caller]
    fn waits(&mut self, what: &str, mut done: impl FnMut(&Self) -> bool) {
        wait_for(what, || {
            self.read();
            done(self)
        });
    }

    /// Until the input method is there, and has read its dictionaries.
    fn waits_for_drafts(&mut self, desk: &HeadlessCompositor) {
        self.waits("a draft", |e| {
            if e.draft.is_empty() {
                types(desk, &[N]);
            }
            !e.draft.is_empty()
        });
        self.clears(desk);
    }

    fn clears(&mut self, desk: &HeadlessCompositor) {
        self.waits("no draft", |e| {
            if !e.draft.is_empty() {
                types(desk, &[BACKSPACE]);
            }
            e.draft.is_empty()
        });
        self.text.clear();
    }
}

const TWO: u32 = 3;
const BACKSPACE: u32 = 14;
const I: u32 = 23;
const O: u32 = 24;
const ENTER: u32 = 28;
const KEY_A: u32 = 30;
const H: u32 = 35;
const N: u32 = 49;
const SPACE: u32 = 57;

fn types(desk: &HeadlessCompositor, keys: &[u32]) {
    for key in keys {
        run(desk, &format!("poise_key {key} 1"));
        run(desk, &format!("poise_key {key} 0"));
    }
}

fn desk() -> HeadlessCompositor {
    HeadlessCompositor::start_with_config(1000, 800, still_config())
}

#[test]
fn it_writes_japanese() {
    let desk = desk();
    let Some(_fcitx) = Fcitx::start(&desk, "anthy") else {
        return;
    };
    let mut mail = Editor::open(&desk, "mail");
    mail.waits_for_drafts(&desk);
    types(&desk, &[N, I, H, O, N]);
    mail.waits("kana", |e| e.draft == "にほn");
    types(&desk, &[SPACE]);
    mail.waits("kanji", |e| e.draft == "日本");
    assert_eq!(mail.text, "");
    types(&desk, &[ENTER]);
    mail.waits("the word", |e| e.text == "日本" && e.draft.is_empty());
}

#[test]
fn it_writes_chinese_and_goes_along_to_another_window() {
    let desk = desk();
    let Some(_fcitx) = Fcitx::start(&desk, "rime") else {
        return;
    };
    let mut mail = Editor::open(&desk, "mail");
    mail.waits_for_drafts(&desk);
    types(&desk, &[N, I, H, KEY_A, O]);
    mail.waits("pinyin", |e| e.draft == "ni hao");
    types(&desk, &[SPACE]);
    mail.waits("the word", |e| e.text == "你好" && e.draft.is_empty());

    // Another one than the first that it offers.
    types(&desk, &[N, I, TWO]);
    mail.waits("a second word", |e| {
        e.text.chars().count() == 3 && e.draft.is_empty()
    });
    assert!(!mail.text.ends_with('你'), "{}", mail.text);

    // In the middle of a word.
    types(&desk, &[N, I]);
    mail.waits("a word begins", |e| e.draft == "ni");
    let before = mail.text.clone();
    let mut chat = Editor::open(&desk, "chat");
    chat.waits_for_drafts(&desk);
    mail.waits("it is over", |e| e.draft.is_empty());
    assert!(mail.text.starts_with(&before), "{}", mail.text);
    let before = mail.text.clone();
    types(&desk, &[N, I, H, KEY_A, O, SPACE]);
    chat.waits("the word", |e| e.text == "你好" && e.draft.is_empty());
    for _ in 0..20 {
        run(&desk, "focus left");
        run(&desk, "focus right");
    }
    chat.waits_for_drafts(&desk);
    types(&desk, &[N, I, H, KEY_A, O, SPACE]);
    chat.waits("the word again", |e| e.text == "你好");
    mail.read();
    assert_eq!(mail.text, before, "it went to the window in front alone");
}
