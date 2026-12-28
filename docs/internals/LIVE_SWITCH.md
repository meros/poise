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
