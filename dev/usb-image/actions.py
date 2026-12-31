"""`live-do ACTION`: what the buttons of the checklist, the bar and the keys do.

What changes a screen goes back by itself, since nobody may see a button by then.
"""

import json
import os
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path

SHARE = os.environ.get("LIVE_SHARE", "")
STATE = Path(os.environ.get("XDG_STATE_HOME") or Path.home() / ".local/state") / "poise-live"
WINDOW = "poise-live-window"
# What the report has of each screen, from `poisectl debug dump`.
KEPT = ("name", "mode", "stats", "motion", "last_async_flip", "scanout_refused", "kernel")


def poise(*words):
    """What `poisectl` answers, or None."""
    try:
        done = subprocess.run(["poisectl", *words], capture_output=True, text=True, timeout=10)
        return json.loads(done.stdout)
    except (OSError, ValueError, subprocess.TimeoutExpired):
        return None


def refusal(answer):
    """Why a command did not work, from what `poisectl` answers. None if it did."""
    for result in answer or []:
        if not result.get("success"):
            return result.get("error") or "no reason given"
    return None if answer else "no answer from Poise"


def command(text):
    if why := refusal(poise(*text.split())):
        did_not_work(text, why)


def did_not_work(what, why):
    """Says so on the screen and in the report: a button that seems to do nothing helps nobody."""
    keep({"action": what, "did not work": why})
    message = ["notify-send", "--app-name=Checklist", "This did not work here", f"{why}\nIt is in the report."]
    subprocess.run(message, check=False)


def outputs():
    return [o for o in poise("-t", "get_outputs", "-r") or [] if o.get("active")]


def mode_name(mode):
    return f"{mode['width']}x{mode['height']}@{mode['refresh'] / 1000:.3f}Hz"


def other_mode(output):
    """Another mode of `output`: first another rate at this size, else the largest smaller size."""
    now = output["current_mode"]
    same = [m for m in output.get("modes", []) if (m["width"], m["height"]) == (now["width"], now["height"])]
    rates = [m for m in same if abs(m["refresh"] - now["refresh"]) > 1000]
    if rates:
        return max(rates, key=lambda m: m["refresh"])
    area = now["width"] * now["height"]
    smaller = [m for m in output.get("modes", []) if m["width"] * m["height"] < area]
    return max(smaller, key=lambda m: (m["width"] * m["height"], m["refresh"]), default=None)


def running():
    """Which build the host runs: "try", "main", or None."""
    try:
        done = subprocess.run(["poise-host", "ctl", "status"], capture_output=True, text=True, timeout=10)
        program = json.loads(done.stdout)["command"][0]
    except (OSError, ValueError, KeyError, IndexError, subprocess.TimeoutExpired):
        return None
    for build in ("try", "main"):
        if os.path.realpath(program) == os.path.realpath(f"{SHARE}/{build}/bin/poise"):
            return build
    return None


def keep(what):
    STATE.mkdir(parents=True, exist_ok=True)
    with open(STATE / "seen.jsonl", "a") as file:
        file.write(json.dumps({"time": time.strftime("%H:%M:%S"), **what}) + "\n")


def note_what_poise_saw(action):
    """Keeps, for the report, how the screens did while something was tried."""
    dump = poise("debug", "dump") or {}
    seen = []
    for gpu in dump.get("backend", {}).get("gpus") or []:
        for output in gpu.get("outputs", []):
            seen.append({key: output.get(key) for key in KEPT})
    keep({"action": action, "screens": seen})


def for_a_while(action, seconds, *program, then=lambda _pid: None):
    """Runs `program` for `seconds`, or until it is closed. `then` gets its pid after a moment."""
    said = tempfile.TemporaryFile("w+", errors="replace")
    child = subprocess.Popen(program, stdout=said, stderr=subprocess.STDOUT)
    ended = 0
    try:
        ended = child.wait(timeout=2)
    except subprocess.TimeoutExpired:
        then(child.pid)
        try:
            ended = child.wait(timeout=3)
        except subprocess.TimeoutExpired:
            note_what_poise_saw(action)
            try:
                ended = child.wait(timeout=seconds - 5)
            except subprocess.TimeoutExpired:
                child.terminate()
                child.wait()
    said.seek(0)
    last = " ".join(said.read()[-600:].split())
    # Told to stop, mpv ends with 4.
    if ended and ended != -signal.SIGTERM and (program[0], ended) != ("mpv", 4):
        did_not_work(action, f"{program[0]} ended with {ended}: {last}")
    elif "not support gamma" in last:
        # It goes on, and does nothing.
        did_not_work(action, "The graphics card does not offer night light.")


def windows():
    for text in ("Drag me", "Me too", "And me"):
        subprocess.Popen(["foot", "--override=pad=24x24", "--app-id", WINDOW, "sh", "-c", f"echo '{text}'; exec sleep 1000"])


def close():
    # That there is none is no fault.
    poise(f'[app_id="{WINDOW}"]', "kill")


def video(*more):
    # With OpenGL, as most programs do, or without a graphics card.
    draw = ["--vo=gpu,wlshm", "--gpu-context=wayland"]
    for_a_while("video", 60, "mpv", "--loop", "--no-audio", "--osc=no", *draw, *more, f"{SHARE}/test.mp4")


def night():
    # Until it is stopped, and then it gives the colours back.
    for_a_while("night", 10, "gammastep", "-m", "wayland", "-P", "-O", "3000")


def tearing():
    # Present mode 0: at once, without a wait for the screen.
    cube = ["vkcube", "--wsi", "wayland", "--present_mode", "0"]
    for_a_while("tearing", 30, *cube, then=fullscreen)


def fullscreen(pid):
    """Makes the window of `pid` fullscreen, once it has one."""
    for _ in range(20):
        if not refusal(poise(f"[pid={pid}]", "fullscreen", "enable")):
            return
        time.sleep(0.5)
    did_not_work("fullscreen", "The window did not come within 10 seconds.")


def mode():
    changed = [(o, other_mode(o)) for o in outputs()]
    try:
        for output, other in changed:
            if other:
                command(f"output {output['name']} mode {mode_name(other)}")
        time.sleep(5)
        note_what_poise_saw("mode")
        time.sleep(5)
    finally:
        for output, other in changed:
            if other:
                command(f"output {output['name']} mode {mode_name(output['current_mode'])}")


def turn():
    try:
        for transform in ("90", "flipped"):
            command(f"output * transform {transform}")
            time.sleep(5)
            # Poise says yes to the command also when the card then refuses.
            if any(o.get("transform") != transform for o in outputs()):
                did_not_work("turn", f"The graphics card does not turn the picture ({transform}).")
            note_what_poise_saw(f"transform {transform}")
    finally:
        command("output * transform normal")


def off():
    try:
        command("output * power off")
        time.sleep(5)
    finally:
        command("output * power on")
    time.sleep(3)
    note_what_poise_saw("screens off and on")


def sleep():
    subprocess.run(["systemctl", "suspend"], check=False)
    # This stands still with the computer, and goes on when it is awake.
    time.sleep(15)
    note_what_poise_saw("sleep")


def fussy():
    """The test client of the repository, which acts as awkward apps do. For the report."""
    done = subprocess.run(["fussy", "run", "all", "--json"], capture_output=True, text=True, timeout=300, check=False)
    STATE.mkdir(parents=True, exist_ok=True)
    (STATE / "fussy.json").write_text(done.stdout or done.stderr)


def change_to(build):
    program = f"{SHARE}/{build}/bin/poise"
    subprocess.run(["poise-host", "ctl", "switch", "--", program, "--drm"], check=False, timeout=120)
    note_what_poise_saw(f"switch to {build}")


ACTIONS = {
    "windows": windows,
    "close": close,
    "video": video,
    "video-full": lambda: video("--fs"),
    "night": night,
    "tearing": tearing,
    "mode": mode,
    "turn": turn,
    "off": off,
    "fussy": fussy,
    "sleep": sleep,
    "try": lambda: change_to("try"),
    "main": lambda: change_to("main"),
    "other": lambda: change_to("try" if running() == "main" else "main"),
    "keyboard": lambda: command("input type:keyboard xkb_switch_layout next"),
    "card": lambda: subprocess.run(["live-checklist", "--card"], check=False),
}


def main():
    if len(sys.argv) != 2 or sys.argv[1] not in ACTIONS:
        sys.exit(f"usage: live-do {'|'.join(ACTIONS)}")
    ACTIONS[sys.argv[1]]()


if __name__ == "__main__":
    main()
