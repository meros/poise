# Contributing to Poise

Pull requests are the way to reach the project; there is no issue tracker. Replies are not guaranteed,
so for anything large, open a small draft first. Forks are always fine. Check the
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
- What sway has a name for behaves as in sway. What only Poise has starts with `poise_`.
- Say what you tested by hand, and on which hardware. Results from AMD and NVIDIA are especially useful.
- Documentation describes Poise as it is; see [the writing rules](docs/README.md#writing-these-pages).

## Report a problem

`poisectl report` collects logs, crash reports and system facts in one file on your computer. It holds
window titles and app names, so read it before you share any of it.
[Troubleshooting](docs/TROUBLESHOOTING.md) may already have the answer. To tell the project about a
problem, open a draft pull request, with a fix, a failing test or only a description. Security problems go through
[SECURITY.md](SECURITY.md).
