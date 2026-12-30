# Pictures of Poise with other shells

`shoot.sh` takes the pictures of [Noctalia](../../docs/NOCTALIA.md), [Dux Shell](../../docs/DUX_SHELL.md) and
[Waybar](../../docs/WAYBAR.md). Each scene starts an offscreen Poise in a sandbox with its own user and no network, so
nothing of your own desktop is in it. The configs, templates and themes come out of the guides themselves: a picture shows
what the guide gives.

The programs need Nix, and the pictures a graphics card. `SHOW_WORK` is a folder for everything that is not in the
repository:

```sh
export SHOW_WORK=~/showcase POISE_BIN=$PWD/target/release
mkdir -p $SHOW_WORK/assets/{books,code,music,pictures,wall}
nix build --impure -f dev/showcase/env.nix -o $SHOW_WORK/env
dev/showcase/shoot.sh noctalia-gruvbox     # pictures in $SHOW_WORK/s-noctalia-gruvbox/home/shots
```

The assets, with their sources in [SOURCES.md](../../docs/assets/SOURCES.md):

| Folder | What is in it |
| --- | --- |
| `wall` | `dawn.png`, `desert.png` and `aurora.png` from `wallpapers.py`; `wheat.jpg`, `wave.jpg` and `jungle.jpg`, the paintings cut to 16:9 |
| `pictures` | The paintings `twilight.jpg`, `wheat.jpg`, `wave.jpg` and `jungle.jpg` |
| `books` | From `books.py`, out of the EPUB files of Project Gutenberg |
| `music` | `aria-<wallpaper>.mp3`: the Aria, with a square piece of that wallpaper as its cover |
| `code` | `sdf.rs`, a copy of `crates/poise-math/src/sdf.rs` |

A scene is `scenes/<name>.conf`, the Poise config, and `scenes/<name>.sh`, which opens and places the windows with the helpers
of `lib.sh`. With `FILM=1` in the first line, `noctalia-themes` records `film.mkv` in place of its stills. Use a release
build and a computer with nothing else to do for that, or the film misses frames.
