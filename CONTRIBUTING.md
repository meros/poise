# Contributing to Poise

[Issues](https://github.com/meros/poise/issues) and pull requests are welcome. Replies are not
guaranteed, so for anything large, open an issue or a small draft first. Forks are always fine. Check the
[roadmap](docs/ROADMAP.md#out-of-scope) for what is out of scope.

## Build and try it

```sh
git clone https://github.com/meros/poise && cd poise
nix develop          # the compiler, graphics libraries and tools
just nested          # Poise in a window
```

## Before a pull request

```sh
just check           # format, crate rules, clippy
just pr              # the same, and the tests of the crates you changed
```

GitHub runs all Rust tests on a pull request that changes code. The package and the tests in virtual
machines run after the merge. [Testing](docs/internals/TESTING.md) covers the test
levels, running without a screen, and what only a real screen can show.

- Find your way with [Which file to open](docs/internals/ARCHITECTURE.md#which-file-to-open).
- A new setting, command or default goes into [SETTINGS.md](docs/SETTINGS.md). A test compares that
  page with the parser.
- A driver, a screen or an app does something odd: [Quirks](docs/internals/QUIRKS.md#adding-one) says how Poise
  takes that in. `just check` fails on a driver's or an app's name in other code.
- What sway has a name for behaves as in sway. What only Poise has starts with `poise_`.
- [`fussy`](docs/internals/FUSSY.md) acts as the apps that few people have: a game that holds the pointer, a
  notification with buttons. Try a change to a protocol with it.
- Say what you tested by hand, and on which hardware. Results from AMD and NVIDIA are especially useful.
- Documentation describes Poise as it is; see [the writing rules](docs/README.md#writing-these-pages).

## Report a problem

`poisectl report` collects logs, crash reports and system facts in one file on your computer. It holds
window titles and app names, so read it before you share any of it.
[Troubleshooting](docs/TROUBLESHOOTING.md) may already have the answer. If not,
[open an issue](https://github.com/meros/poise/issues/new) with what you did, what you saw, and your graphics card. Security problems go through
[SECURITY.md](SECURITY.md).
