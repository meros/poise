# A real input method for crates/poise-harness/tests/fcitx5.rs: fcitx5 with Japanese (Anthy) and Chinese
# (Rime), without what it shows settings with (`fcitx5-with-addons` brings all of Qt).
{
  lib,
  writeShellScript,
  fcitx5,
  fcitx5-anthy,
  fcitx5-rime,
}:
let
  parts = [
    fcitx5
    fcitx5-anthy
    fcitx5-rime
  ];
in
writeShellScript "fcitx5-for-tests" ''
  export FCITX_ADDON_DIRS=${lib.makeSearchPath "lib/fcitx5" parts}
  export XDG_DATA_DIRS=${lib.makeSearchPath "share" parts}
  exec ${lib.getExe' fcitx5 "fcitx5"} "$@"
''
