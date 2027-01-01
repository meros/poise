"""A GTK 4 window for dev/try-exchange.py. What it got is its title."""

import sys

import gi

gi.require_version("Gtk", "4.0")
from gi.repository import Gdk, GObject, Gtk  # noqa: E402

NAME = sys.argv[1]
WORDS = f"from {NAME}"


def opened(app):
    window = Gtk.ApplicationWindow(application=app, title=NAME)
    half = Gtk.Box(homogeneous=True)
    here, there = Gtk.Label(label="drag me"), Gtk.Label(label="drop here")
    half.append(here)
    half.append(there)
    window.set_child(half)

    both = Gdk.DragAction.COPY | Gdk.DragAction.MOVE
    source = Gtk.DragSource(actions=both)
    source.connect("prepare", lambda *_: Gdk.ContentProvider.new_for_value(WORDS))
    source.connect("drag-end", lambda _, drag, moved: print("drag ended", flush=True))
    source.connect("drag-cancel", lambda *_: print("drag cancelled", flush=True))
    here.add_controller(source)
    target = Gtk.DropTarget.new(GObject.TYPE_STRING, both)
    target.connect("drop", lambda _, got, x, y: say(f"{NAME} dropped: {got}") or True)
    there.add_controller(target)

    def say(text):
        window.set_title(text)

    def pasted(clipboard, result):
        say(f"{NAME} pasted: {clipboard.read_text_finish(result)}")

    def key(_, value, code, state):
        clipboard = window.get_clipboard()
        if not state & Gdk.ModifierType.CONTROL_MASK:
            return False
        if value == Gdk.KEY_c:
            clipboard.set(WORDS)
        elif value == Gdk.KEY_v:
            clipboard.read_text_async(None, pasted)
        return True

    keys = Gtk.EventControllerKey()
    keys.connect("key-pressed", key)
    window.add_controller(keys)
    window.present()


app = Gtk.Application(application_id=f"org.poise.Exchange.{NAME}")
app.connect("activate", opened)
app.run([])
