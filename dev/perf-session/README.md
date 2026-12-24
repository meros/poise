# The performance round's real-screen sitting

What the benchmarks cannot measure: a laptop with a second screen (eDP-1 at 120 Hz, DP at 60 Hz) under
the session's own Poise. One sitting of about 45 minutes, plus a passive part. Each step is one
Fyr Run card; the agent posts them in this order and reads the results itself. Every script
restores what it touches (PSR, VRR) when it stops. Part A leaves the focus on the last screen.

Before: main installed and switched to (`nix profile upgrade poise && poise-host ctl switch`),
unlocked, on mains power for A and D, on battery for B. Build present-watch once:
`cargo build --release -p poise-harness --bin present-watch`.

| Part | Script | Time | Root | What the owner does |
|---|---|---|---|---|
| A. Frames, drag, unlock | `session-frames.sh` | 20 min | no | Follows the notifications: idle, typing, a video, dragging windows on both screens (3 min each), lock and unlock three times |
| B. PSR on eDP-1 | `psr-runs.sh` | 4 min | yes | Nothing; the laptop untouched |
| D1. Poise at rest | `compositor-idle.sh poise` | 4 min | no | Nothing; the laptop untouched |
| D2. sway at rest | `compositor-idle.sh sway` | 4 min + log-out | no | Logs out of Poise, into sway (same apps), presses the card, then logs back in |
| C. Freezes over time | `xe-oncpu.sh`, `xe-lock-trace.sh` | 16 + 10 min | yes | One press; ordinary use meanwhile |

Results go to `/tmp/poise-perf/<part>-<date>` (`POISE_PERF_OUT` moves them); each script
prints a summary at the end.

- **A** saves every output's frame counters (`poisectl debug dump`) before and after each
  stage, the journal's slow-frame and unlock lines, and a present-watch run per output. Its
  summary is a line per stage and output: frames, vblanks, missed vblanks, late flips, timeouts.
- **B** runs present-watch on eDP-1 with PSR at its default and off (D O O D D O O D, 15 s each),
  then two default runs with the PSR state sampled, to line skipped refreshes up with PSR.
- **C** samples where Poise's render thread spends long ioctls (on the CPU: `xe-oncpu`; asleep,
  and who woke it: `xe-lock-trace`), with memory pressure every 10 s. bpftrace, read-only.
- **D** gives the same numbers for Poise and for sway: CPU per idle second, wakeups, PSS and
  GPU memory of the compositor, and a present-watch run.

`lib.sh` finds the session's Poise (the poise binary under poise-host with the IPC socket),
the owner's tools by path (a Run card runs as root through pkexec) and present-watch.
