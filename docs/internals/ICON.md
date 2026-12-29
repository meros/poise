# The icon

A tile that has tipped over by 15°. What it holds stays level, as your windows stay when Poise crashes or is
replaced. The empty part is glass.

[Posture](https://github.com/meros/posture) has the same tile, leaning the other way: in it stands a column that stays upright. Side by side the two lean towards each
other, and each works alone.

| File | For |
|---|---|
| `dist/icons/poise.svg` | The icon in colour, installed as `poise` in `hicolor/scalable/apps` |
| `dist/icons/poise-symbolic.svg` | One colour, which follows the text, installed as `poise-symbolic` in `hicolor/symbolic/apps` |
| `docs/assets/icon-dark.svg` | A lighter tile, for a dark page such as the README in dark mode |
| `docs/assets/social-preview.png` | 1280 × 640, for GitHub's settings page: General, Social preview |

A login screen that shows icons reads it from `dist/poise.desktop`. A `.portal` file has no key for an icon.

## Drawing it

All on a grid of 64, where 16 px on screen is a quarter of it.

- **Tile:** 54 wide, corners of 14, turned 15° to the left around its centre. It reaches 2.3 from the edge.
- **Rim:** 6 wide. The glass inside has corners of 14 − 6 = 8, so that they are concentric with the tile's.
  Its other corners have a radius of 2.
- **Level:** at 32, the middle, so it falls between two pixels at every size that is a multiple of 16.
- **Light** comes from above, whatever the tile does.

| Colour | Top | Bottom |
|---|---|---|
| Tile | `#5b9ea1` | `#2f6669` |
| Tile, dark page | `#74b6b8` | `#3f8588` |
| Glass | `#fbf7ea` | `#e4e6dc` |

The symbolic file is the same drawing at a quarter of the size, on a grid of 16.

## Using it

Leave 8 of the 64 free on each side, an eighth of the width. Do not turn it, since the lean is the
point, and below 16 px use the name instead. On a background close to the tile's colour, use the symbolic
one.

The icon was drawn for this project and has the repository's [MIT licence](../../LICENSE).
