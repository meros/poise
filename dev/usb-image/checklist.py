"""`live-checklist`: the guide that opens when the image has started. One thing to try at a time.

`--card` shows only the test picture for the colours.
"""

import json
import os
import shutil
import subprocess
import sys
import threading

import gi

gi.require_version("Gtk", "4.0")
from gi.repository import Gio, GLib, Gtk  # noqa: E402

import report  # noqa: E402
from actions import STATE, mode_name, outputs, running  # noqa: E402
from steps import STEPS  # noqa: E402

APP = "io.github.meros.poise.checklist"
BUILDS = {"try": "LIVE_TRY_NAME", "main": "LIVE_MAIN_NAME"}

WELCOME = """This is Poise, from the USB stick. Nothing on this computer's disks changes.

There are ten things to try, and each asks if it was fine. It takes about 15 minutes. At the end you \
see a report and can save it on the stick. Nothing is sent.

If something goes wrong:
•  The screen stays black: wait two minutes, then press Ctrl+Alt+F2. The menu there starts the \
other Poise on the stick, or saves the report.
•  Nothing answers: hold the power button until the computer is off. Start again and choose \
the second line in the first menu.
•  You have had enough: turn the computer off and pull the stick out. The computer is as before.

Which keyboard do you have? Try it in the field."""


def label(text, *classes, **more):
    widget = Gtk.Label(label=text, wrap=True, xalign=0, **more)
    for name in classes:
        widget.add_css_class(name)
    return widget


def do(action):
    # Apart from this window: some of these outlive it, and all of them take a while.
    subprocess.Popen(["live-do", action], start_new_session=True)


class Checklist(Gtk.ApplicationWindow):
    def __init__(self, app):
        super().__init__(application=app, title="Try Poise", default_width=620, default_height=700)
        self.answers = report.load_answers()
        self.page = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=14)
        for side in ("top", "bottom", "start", "end"):
            getattr(self.page, f"set_margin_{side}")(22)
        # A low screen has no room for all of it.
        self.set_child(Gtk.ScrolledWindow(child=self.page, hscrollbar_policy=Gtk.PolicyType.NEVER))
        # Where somebody was before this window was closed.
        todo = [n for n, step in enumerate(STEPS) if step["id"] not in self.answers]
        if self.answers and todo:
            self.show_step(todo[0])
        elif self.answers:
            self.show_end()
        else:
            self.show_welcome()

    def clear(self):
        while child := self.page.get_first_child():
            self.page.remove(child)

    def button(self, text, action, *classes):
        # An underscore: with Alt, the letter after it presses the button.
        button = Gtk.Button(label=text, use_underline=True)
        button.connect("clicked", lambda _: action())
        for name in classes:
            button.add_css_class(name)
        return button

    def row(self, *children, homogeneous=False):
        row = Gtk.Box(spacing=10, homogeneous=homogeneous)
        for child in children:
            row.append(child)
        return row

    def keep(self):
        STATE.mkdir(parents=True, exist_ok=True)
        new = STATE / "answers.json.new"
        new.write_text(json.dumps(self.answers))
        new.replace(STATE / "answers.json")

    def show_welcome(self):
        self.clear()
        self.page.append(label("Try Poise", "title-1"))
        self.page.append(label(WELCOME, vexpand=True, valign=Gtk.Align.START))
        self.page.append(
            self.row(
                Gtk.Entry(placeholder_text="Type here", hexpand=True),
                self.button("English / Swedish", lambda: do("keyboard")),
            )
        )
        start = self.button("_Start", lambda: self.show_step(0), "suggested-action")
        self.page.append(start)
        start.grab_focus()

    def show_step(self, number):
        if number >= len(STEPS):
            self.show_end()
            return
        step = STEPS[number]
        given = self.answers.get(step["id"], {})
        self.clear()
        self.page.append(label(f"{number + 1} of {len(STEPS)}", "dim-label"))
        self.page.append(label(step["title"], "title-2"))
        build = os.environ.get(BUILDS.get(running(), ""), "unknown") if "{running}" in step["text"] else ""
        self.page.append(label(step["text"].replace("{running}", build)))
        if step.get("screens"):
            for output in outputs():
                name = f"{output['make']} {output['model']} ({output['name']})"
                self.page.append(label(f"{name}: {mode_name(output['current_mode'])}, scale {output['scale']}"))
        fussy = shutil.which("fussy")
        if fussy and "fussy" in step:
            self.page.append(label(step["fussy"]))
        actions = [(text, action) for text, action in step["do"] if fussy or action != "fussy"]
        if actions:
            buttons = [self.button(text, lambda action=action: do(action)) for text, action in actions]
            self.page.append(self.row(*buttons, homogeneous=True))

        self.page.append(label("A note, if you like", "dim-label", margin_top=10))
        note = Gtk.TextView(wrap_mode=Gtk.WrapMode.WORD_CHAR, accepts_tab=False, top_margin=8, left_margin=8)
        note.get_buffer().set_text(given.get("note", ""))
        frame = Gtk.ScrolledWindow(child=note, vexpand=True, has_frame=True, min_content_height=90)
        self.page.append(frame)

        def written():
            buffer = note.get_buffer()
            return buffer.get_text(buffer.get_start_iter(), buffer.get_end_iter(), False)

        def answer(which):
            self.answers[step["id"]] = {"answer": which, "note": written()}
            self.keep()
            self.show_step(number + 1)

        def leave(go):
            if written() != given.get("note", ""):
                self.answers[step["id"]] = {**given, "note": written()}
                self.keep()
            go()

        self.page.append(
            self.row(
                self.button("_Fine", lambda: answer("fine"), "suggested-action"),
                self.button("_Something is wrong", lambda: answer("wrong"), "destructive-action"),
                self.button("_Not tried", lambda: answer("skipped")),
                homogeneous=True,
            )
        )
        back = (lambda: self.show_step(number - 1)) if number else self.show_welcome
        self.page.append(
            self.row(
                self.button("Back", lambda: leave(back)),
                self.button("See and save the _report now", lambda: leave(self.show_report)),
            )
        )

    def show_end(self):
        self.clear()
        wrong = sum(a.get("answer") == "wrong" for a in self.answers.values())
        self.page.append(label("That was all", "title-2"))
        self.page.append(
            label(
                f"Something was wrong in {wrong} of {len(STEPS)}. " if wrong else "Thank you. "
                "Look at the report next, and save it on the stick."
            )
        )
        self.page.append(label(report.answers_text(self.answers), vexpand=True, valign=Gtk.Align.START))
        self.page.append(self.button("See the _report", self.show_report, "suggested-action"))
        self.page.append(self.button("Back to the last one", lambda: self.show_step(len(STEPS) - 1)))

    def show_report(self):
        self.clear()
        self.page.append(label("The report", "title-2"))
        said = label("Collecting. This can take a minute.")
        self.page.append(said)
        spinner = Gtk.Spinner(spinning=True, vexpand=True)
        self.page.append(spinner)

        def made(text):
            self.page.remove(spinner)
            said.set_label(
                "This is all of it. Nothing is saved yet, and nothing is sent. Serial numbers, "
                "addresses, names of networks and titles of windows are taken out."
            )
            view = Gtk.TextView(editable=False, monospace=True)
            view.get_buffer().set_text(text)
            self.page.append(Gtk.ScrolledWindow(child=view, vexpand=True, has_frame=True))
            save = self.button("_Save it on the stick", lambda: self.save(text, said, save), "suggested-action")
            self.page.append(save)
            self.page.append(self.button("Back to the list", lambda: self.show_step(0)))
            self.page.append(
                self.button("Turn the computer off", lambda: subprocess.Popen(["systemctl", "poweroff"]))
            )

        def work():
            try:
                text = report.make()
            except Exception as error:  # noqa: BLE001 - a report that fails is one more thing to report
                text = f"The report could not be made: {error!r}\n\n{report.answers_text(self.answers)}"
            GLib.idle_add(made, text)

        threading.Thread(target=work, daemon=True).start()

    def save(self, text, said, button):
        """A slow stick takes its time, so the window goes on meanwhile."""
        button.set_sensitive(False)
        said.set_label("Saving. Leave the stick in.")

        def saved(name):
            said.set_label(
                f"Saved as {name}. Turn the computer off and pull the stick out. In Windows the report is on the "
                "drive POISEREPORT."
            )

        def failed(why):
            button.set_sensitive(True)
            said.set_label(
                f"It could not be saved on the stick ({why}). It is in {STATE}/report.txt until the "
                "computer is off. With a network you can send it from the browser."
            )

        def work():
            try:
                file = report.save(text)
            except OSError as error:
                (STATE / "report.txt").write_text(text)
                GLib.idle_add(failed, error.strerror)
            else:
                GLib.idle_add(saved, file.name)

        threading.Thread(target=work, daemon=True).start()


class Card(Gtk.ApplicationWindow):
    """Bars from black to white over the whole screen, with the darkest and the brightest close-up."""

    def __init__(self, app):
        super().__init__(application=app, title="Test picture")
        area = Gtk.DrawingArea()
        area.set_draw_func(self.draw)
        self.set_child(area)
        keys = Gtk.EventControllerKey()
        keys.connect("key-pressed", lambda *_: self.close() or True)
        self.add_controller(keys)
        click = Gtk.GestureClick()
        click.connect("pressed", lambda *_: self.close())
        self.add_controller(click)
        self.fullscreen()
        GLib.timeout_add_seconds(60, self.close)

    def draw(self, _area, context, width, height):
        rows = [
            [(n, n, n) for n in range(0, 256, 17)],
            [(n, n, n) for n in range(0, 32, 2)],
            [(n, n, n) for n in range(225, 256, 2)],
            [(255, 0, 0), (255, 255, 0), (0, 255, 0), (0, 255, 255), (0, 0, 255), (255, 0, 255)],
        ]
        for row, bars in enumerate(rows):
            for column, bar in enumerate(bars):
                context.set_source_rgb(*(part / 255 for part in bar))
                left, right = width * column // len(bars), width * (column + 1) // len(bars)
                top, bottom = height * row // len(rows), height * (row + 1) // len(rows)
                context.rectangle(left, top, right - left, bottom - top)
                context.fill()
        context.set_source_rgb(0.5, 0.5, 0.5)
        context.set_font_size(22)
        context.move_to(24, height / 4 - 24)
        context.show_text("Press any key to go back")


def main():
    card = "--card" in sys.argv
    # Of the checklist there is one: its button in the bar brings it forward.
    flags = Gio.ApplicationFlags.NON_UNIQUE if card else Gio.ApplicationFlags.DEFAULT_FLAGS
    app = Gtk.Application(application_id=f"{APP}.card" if card else APP, flags=flags)

    def activate(app):
        Gtk.Settings.get_default().set_property("gtk-application-prefer-dark-theme", True)
        window = app.get_active_window() or (Card(app) if card else Checklist(app))
        window.present()

    app.connect("activate", activate)
    app.run([])


if __name__ == "__main__":
    # Drawn by the processor, so that it shows where the graphics card's OpenGL does not work.
    os.environ.setdefault("GSK_RENDERER", "cairo")
    main()
