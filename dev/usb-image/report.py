"""`live-report`: one text file with the answers, the computer's graphics and the logs.

It shows the text and asks before it saves it. It sends nothing. The checklist uses the same functions.
"""

import io
import json
import os
import re
import subprocess
import sys
import tarfile
import time
from pathlib import Path

from actions import STATE, running
from steps import STEPS

# The partition of the stick that Windows can read.
STICK = Path("/report")

ANSWERS = {"fine": "fine", "wrong": "SOMETHING IS WRONG", "skipped": "not tried"}

# What identifies a computer, a screen or a network.
HIDDEN = [
    (re.compile(r"\b[0-9a-f]{2}([:-][0-9a-f]{2}){5}\b", re.I), "<hardware address>"),
    (re.compile(r"\b[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}\b", re.I), "<id>"),
    (re.compile(r"(?<![\d.])(?!127\.|0\.0\.0\.0)(\d{1,3}\.){3}\d{1,3}(?![\d.])"), "<address>"),
    (re.compile(r"(?<![\w:])(fe80|f[cd][0-9a-f]{2}|2[0-9a-f]{3}):[0-9a-f:]*[0-9a-f]", re.I), "<address>"),
    (re.compile(r"""(\b(?:id_)?serial(?:_?number|_short)?"?\s*[:=]\s*)("(?:[^"\\]|\\.)*"|[^\s,}"]+)""", re.I), r"\1<hidden>"),
    (re.compile(r"""(\b(?:title|e?ssid)"?\s*[:=]\s*)("(?:[^"\\]|\\.)*"|[^\s,}"]+)""", re.I), r"\1<hidden>"),
]


def scrub(text, names=()):
    """`text` without serial numbers, addresses, titles of windows, and any of `names`."""
    for name in sorted(set(names), key=len, reverse=True):
        # One of one or two letters would be found in half of the words.
        if len(name) > 2:
            text = re.sub(rf"(?<!\w){re.escape(name)}(?!\w)", "<hidden>", text)
    for pattern, instead in HIDDEN:
        text = pattern.sub(instead, text)
    return text


def edid_serials(edid):
    """The serial numbers in what a screen says about itself, as the kernel and Poise may write them."""
    if len(edid) < 128:
        return set()
    found = set()
    number = int.from_bytes(edid[12:16], "little")
    if number:
        found |= {str(number), f"0x{number:X}", f"0x{number:x}", f"0x{number:08X}", f"0x{number:08x}"}
    for start in range(54, 126, 18):
        if edid[start : start + 5] == b"\0\0\0\xff\0":
            found.add(edid[start + 5 : start + 18].split(b"\n")[0].decode("ascii", "replace").strip())
    return {serial for serial in found if serial}


def output_of(*program, seconds=60):
    try:
        done = subprocess.run(program, capture_output=True, text=True, errors="replace", timeout=seconds)
        return done.stdout + done.stderr
    except (OSError, subprocess.TimeoutExpired) as error:
        return f"{program[0]}: {error}\n"


def names_to_hide():
    names = set()
    for edid in Path("/sys/class/drm").glob("card*-*/edid"):
        try:
            names |= edid_serials(edid.read_bytes())
        except OSError:
            pass
    networks = output_of("nmcli", "-t", "-e", "no", "-f", "NAME", "connection", seconds=5)
    networks += output_of("nmcli", "-t", "-e", "no", "-f", "SSID", "device", "wifi", "list", "--rescan", "no", seconds=5)
    # What NetworkManager and the kernel call their own connections says nothing about anybody.
    return names | {line.strip() for line in networks.splitlines()} - {"", "lo", "Wired connection 1"}


def shorten(text, first=300, last=2500):
    lines = [line if len(line) < 2000 else line[:2000] + " ..." for line in text.splitlines()]
    if len(lines) > first + last:
        left_out = len(lines) - first - last
        lines = [*lines[:first], f"... {left_out} lines left out ...", *lines[-last:]]
    return "\n".join(lines) + "\n"


def poise_report():
    """The parts of `poisectl report` for this start of the computer, by name."""
    made = output_of("poisectl", "report", "1 day ago", seconds=180)
    file = next((Path(line) for line in made.splitlines() if line.endswith(".tar.gz") and line.startswith("/")), None)
    if file is None or not file.exists():
        return {"poisectl report": made}
    parts = {}
    with tarfile.open(fileobj=io.BytesIO(file.read_bytes())) as tar:
        for member in sorted(tar.getmembers(), key=lambda m: m.name):
            if member.isfile() and not member.name.endswith("ABOUT.txt"):
                parts[Path(member.name).name] = tar.extractfile(member).read().decode("utf-8", "replace")
    file.unlink()
    return parts


def load_answers():
    try:
        return json.loads((STATE / "answers.json").read_text())
    except (OSError, ValueError):
        return {}


def answers_text(answers):
    lines = []
    for number, step in enumerate(STEPS, 1):
        given = answers.get(step["id"], {})
        lines.append(f"{number:2}. {step['title']}: {ANSWERS.get(given.get('answer'), 'no answer')}")
        lines += [f"      {line}" for line in given.get("note", "").splitlines() if line.strip()]
    if answers.get("more", {}).get("note", "").strip():
        lines += ["", "More:", answers["more"]["note"].strip()]
    return "\n".join(lines) + "\n"


def read(path):
    try:
        return Path(path).read_text(errors="replace")
    except OSError:
        return ""


def computer():
    cards = output_of("lspci", "-nnk", "-d", "::0300") + output_of("lspci", "-nnk", "-d", "::0302")
    cards += output_of("lspci", "-nnk", "-d", "::0380")
    model = " ".join(read(f"/sys/class/dmi/id/{name}").strip() for name in ("sys_vendor", "product_name"))
    processor = re.search(r"model name\s*: (.*)", read("/proc/cpuinfo"))
    memory = re.search(r"MemTotal:\s*(.*)", read("/proc/meminfo"))
    return (
        f"computer: {model}\nprocessor: {processor[1] if processor else '?'}\n"
        f"memory: {memory[1] if memory else '?'}\nkernel: {read('/proc/version')}"
        f"started with: {read('/proc/cmdline')}\n{cards}\n{read('/proc/driver/nvidia/version')}"
    )


def worth_a_look(warnings):
    """Without what every NixOS says at each start, which would push out the rest."""
    noise = ("dbus-broker-launch[", "RTKit", "RealtimeKit")
    return "".join(line for line in warnings.splitlines(keepends=True) if not any(n in line for n in noise))


def make():
    """The whole report, as it would be saved."""
    build = running() or f"none (this start: {os.environ.get('LIVE_BUILD', '?')})"
    parts = {
        "ANSWERS": answers_text(load_answers()),
        "COMPUTER": computer(),
        "WHAT POISE SAW DURING EACH TRY": read(STATE / "seen.jsonl"),
        "AWKWARD APPS (fussy)": read(STATE / "fussy.json") or "not run\n",
        "WARNINGS OF THE SYSTEM": worth_a_look(
            output_of("journalctl", "-b", "-p", "warning", "--no-pager", "-o", "short-precise")
        ),
        **poise_report(),
    }
    text = (
        "A report from a USB stick with Poise. It was sent to nobody.\n"
        "Serial numbers, addresses, names of networks and titles of windows are taken out.\n\n"
        f"to try: {os.environ.get('LIVE_TRY_NAME')}\nto go back to: {os.environ.get('LIVE_MAIN_NAME')}\n"
        f"running now: {build}\n"
    )
    for name, part in parts.items():
        text += f"\n======== {name} ========\n{shorten(part)}"
    return scrub(text, names_to_hide())


def save(text, folder=STICK):
    """Writes the report to the stick and returns the file. OSError if there is no such place."""
    start = f"poise-report-{time.strftime('%Y%m%d-%H%M%S')}"
    if not os.path.ismount(folder) and folder == STICK:
        # The automount answers to a look. Without a partition there is nothing to look at.
        os.listdir(folder)
    file = Path(folder) / f"{start}.txt"
    with open(file, "x", encoding="utf-8", newline="\r\n") as out:
        out.write(text)
        out.flush()
        os.fsync(out.fileno())
    os.sync()
    return file


def main():
    print("Collecting. This can take a minute.")
    text = make()
    kept = STATE / "report.txt"
    STATE.mkdir(parents=True, exist_ok=True)
    kept.write_text(text)
    input("Press Enter to look at the report. The arrow keys move, Q goes on. ")
    subprocess.run(["less", str(kept)], check=False)
    if input("Save it on the stick? Enter: yes. N and Enter: no. ").strip().lower().startswith("n"):
        print("Not saved.")
        return
    try:
        print(f"Saved on the stick, partition POISEREPORT: {save(text).name}")
    except OSError as error:
        print(f"It could not be saved on the stick ({error}). It is in {kept} until the computer is off.")


if __name__ == "__main__":
    try:
        main()
    except (KeyboardInterrupt, EOFError):
        sys.exit(1)
