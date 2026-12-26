//! Another program that takes pictures, see `src/bin/picture-taker.rs`.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use poise_render::RgbaFrame;

use crate::hosted::program;

pub struct Taker {
    child: Child,
    orders: Option<ChildStdin>,
    answers: BufReader<ChildStdout>,
    pictures: tempfile::TempDir,
    /// The program under another name, to be removed.
    renamed: Option<PathBuf>,
}

impl Taker {
    /// A program that Poise knows nothing about.
    pub fn start(socket: &Path) -> Self {
        Self::run(&program("picture-taker"), None, socket)
    }

    /// The same program, called as the portals are.
    pub fn portal(socket: &Path) -> Self {
        let taker = program("picture-taker");
        // Beside it, so that it can be a hard link. A symlink would not do: the kernel names the
        // program that it leads to.
        let name = format!("xdg-desktop-portal-test-{}", std::process::id());
        let portal = taker.with_file_name(name);
        let _ = std::fs::remove_file(&portal);
        std::fs::hard_link(&taker, &portal)
            .or_else(|_| std::fs::copy(&taker, &portal).map(|_| ()))
            .expect("the program under a portal's name");
        Self::run(&portal, Some(portal.clone()), socket)
    }

    fn run(program: &Path, renamed: Option<PathBuf>, socket: &Path) -> Self {
        let mut child = Command::new(program)
            .arg(socket)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start picture-taker");
        Self {
            orders: child.stdin.take(),
            answers: BufReader::new(child.stdout.take().expect("stdout")),
            child,
            pictures: tempfile::tempdir().expect("a folder for pictures"),
            renamed,
        }
    }

    fn file(&self) -> PathBuf {
        self.pictures.path().join("picture")
    }

    fn order(&mut self, line: &str) {
        let orders = self.orders.as_mut().expect("stdin");
        writeln!(orders, "{line}").expect("order");
    }

    fn answer(&mut self) -> Result<(), String> {
        let mut line = String::new();
        self.answers.read_line(&mut line).expect("answer");
        match line.trim() {
            "ok" => Ok(()),
            why => Err(why.to_string()),
        }
    }

    /// Ask for a picture: `screen`, `change`, `session` or `window`, with the title of the window.
    pub fn ask(&mut self, what: &str, title: &str) {
        let line = format!("{what} {} {title}", self.file().display());
        self.order(&line);
    }

    /// The picture that was asked for.
    pub fn picture(&mut self) -> Result<RgbaFrame, String> {
        self.answer()?;
        let bytes = std::fs::read(self.file()).expect("the picture");
        let side = |at: usize| u32::from_ne_bytes(bytes[at..at + 4].try_into().expect("4 bytes"));
        Ok(RgbaFrame::from_rgba(side(0), side(4), bytes[8..].to_vec()).expect("a whole picture"))
    }

    pub fn take(&mut self, what: &str) -> RgbaFrame {
        self.ask(what, "");
        self.picture().expect(what)
    }

    pub fn window(&mut self, title: &str) -> Result<RgbaFrame, String> {
        self.ask("window", title);
        self.picture()
    }

    /// Open a layer surface of this program, or draw it again.
    pub fn panel(&mut self, namespace: &str, argb: u32, [x, y, w, h]: [i32; 4]) {
        self.order(&format!("panel {namespace} {argb:08x} {x} {y} {w} {h}"));
        self.answer().expect("panel");
    }

    /// Open a menu of that panel, at a place in it.
    pub fn menu(&mut self, argb: u32, [x, y, w, h]: [i32; 4]) {
        self.order(&format!("menu {argb:08x} {x} {y} {w} {h}"));
        self.answer().expect("menu");
    }
}

impl Drop for Taker {
    fn drop(&mut self) {
        self.orders = None;
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(renamed) = &self.renamed {
            let _ = std::fs::remove_file(renamed);
        }
    }
}
