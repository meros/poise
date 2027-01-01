# Live switch, inside

How `poise-host` keeps apps connected while one Poise replaces another. The user's side, with what
survives and what happens when a build is bad, is in [LIVE_SWITCH.md](../LIVE_SWITCH.md).

## Replaying the Wayland connection

A Wayland app and its compositor share a set of numbered objects: surfaces, buffers, windows, input
devices. An app cannot continue with a compositor that does not know them.

So the host reads the messages between each app and Poise, and keeps a ledger of the objects that
are alive and what describes them. For a new Poise it makes them again, in order: the globals, the
objects, their content, and then live messages. The app's own requests wait in its socket meanwhile.
The app notices at most that a frame took long.

A few things need extra care:

- **Protocol tables come from Poise.** Each build sends its own when it connects, so the host does
  not have to be updated for every new protocol.
- **Serials keep rising** from one Poise to the next. Apps use them to match answers to events.
- **Unanswered messages are answered.** The host sends the frame callbacks and buffer releases that the old Poise
  owed, and answers the configures that the replay caused. Otherwise an app could wait for ever.
- **Buffers with explicit sync** are replayed for the last few frames, since the old Poise may owe
  their release. Those too small for the newest crop, as after a resize, are given back without
  being shown.

**An app that ends every Poise.** What an app asked for is sent again, also a request that Poise cannot
survive. When Poise ends while apps come back, the host moves those that were not back yet one at a
time, after all others. If Poise ends again with only one of them on its way, that app is disconnected. A
Poise that somebody killed or that hung does not count. This does not find an app whose request ends
Poise only after the move, such as in a later frame.

## The window state

The ledger makes the windows exist again, but does not say where they were. Poise sends the host a
snapshot of its window state after every change, at most every 16 ms, or every 250 ms while only the
pointer moves. The next Poise takes over the latest snapshot before the windows come back. If it
does not know the format, it ignores it: the apps stay, in a fresh layout.

## The screens

The host opens each graphics card once and keeps that file open for the whole session. A new Poise
takes the screens over without setting a mode, and the last picture stays up until its first frame.
Poise draws through a file of its own, so the kernel frees its graphics memory when it dies.

## The locked session

The host remembers that the session is locked, and every new Poise then starts locked, whether after
a switch, a crash or a fallback. If Poise dies after a lock was asked for but before it was shown,
the host first turns the picture off.

After a change of scale, mode or transform, the replayed picture of the lock screen can have the old
size. By the protocol, that is an error that disconnects the program. Poise accepts such pictures
from a lock screen until it has answered the new Poise itself.

## The host never stands still

The host relays every app and holds the devices, so while it waits, everything waits. Nothing in its
loop may wait for another program:

- **logind** can need seconds for one answer on a loaded computer, and libseat waits for it. A thread
  of its own, `host-seat`, makes those calls (`seat/worker.rs`). The loop gets the news when they are
  there, also between two calls.
- **The log** goes through a queue to a thread that writes it (`logger.rs`). If nobody reads, lines
  are dropped and counted.
- **Sockets** to Poise and the apps never block. What does not fit waits in the host.
- **Swap and other programs:** The host locks its memory, as far as the limit for that allows, and
  asks for the lowest real-time priority (`steady.rs`). If it computes for half a second without a
  pause, it gives the priority back, so a loop cannot take the computer.

A turn of the loop that takes over a second is logged with what held it.

**A console switch** does not need Poise. The host asks it to let the devices go, waits a second, and
then lets the session go anyway; the kernel takes the devices away. Poise hears of both the way out
and the way back when it gets to it. Its late answer does not count for the next switch.

**When Poise is silent**, any word from it counts as a sign of life, not only the answer to the last
question. Time in which the host itself stood still, or the computer slept, does not count. Then the
host looks where Poise's main thread is. In a call that the kernel has not finished it gets three times the
limit: waits of 14 seconds for graphics memory have been seen, killing Poise would not end them, and
the next one would wait as well. Before the host restarts Poise it logs where both stand.

What can still hold the host: starting the next Poise, until the program is loaded (there is
no Poise to relay to then), and closing a file that an app sent from a broken network or FUSE mount.

### Apps that end with their parent

An app can ask the kernel to kill it when its parent ends, and `bwrap --die-with-parent` does, which Nix
packages such as Discord and Steam use. No protocol helps there. So Poise is the parent of no app: it
starts each through a process that ends before the app runs (`poise-backend/src/launch.rs`), as sway does.

### A new host without a login

`poise-host` is replaced only at login. This is not built, but it could work like this: The host
writes its ledgers and queues to a memory file and starts its new build in the same process with
`exec`, which keeps the process id, its children and the open files: the apps' connections, the socket to
Poise, and the graphics cards. The new build reads the state and goes on; if it cannot, it starts the
old build again with the same state. Poise and the apps would notice a pause of some milliseconds.

Two parts are hard. libseat keeps its connection to logind inside, and logind takes the devices back
when it closes. Either the host talks to logind itself, or a small process that never changes holds the
seat. And the state needs a version of its own, like Poise's snapshots, with a test that goes from
the last build to the new one and back.

## Why at the protocol

What an app loses in a crash is the state of its protocol objects. In Poise that state sits in
Smithay, right beside the window manager, so a process that kept it directly would hold most of
Poise. As messages the same state can be written down without knowing any of that, and the process that does so
stays small. `poise-host` has no graphics code. It must be simple and change rarely, because a bug
in it ends the session.

Alternatives considered:

- **Starting the new build in the same process** needs the same replay, and a crash still ends the
  session.
- **Apps that reconnect by themselves** would be the clean way, but only Qt can do it.
- **Loading the window manager as a library** covers too little of Poise, and a bad one ends the
  session.

The host is the crate `crates/poise-host`. [ARCHITECTURE.md](ARCHITECTURE.md)
shows where it fits, and [TESTING.md](TESTING.md) how to run a switch in a
window or on virtual screens.
