# The real programs for dev/try-exchange.py.
let
  poise = builtins.getFlake (toString ../..);
  pkgs = import poise.inputs.nixpkgs { system = builtins.currentSystem; };
in
pkgs.mkShell {
  packages = [
    (pkgs.python3.withPackages (p: [ p.pygobject3 p.pyqt6 ]))
    pkgs.gtk4
    pkgs.gobject-introspection
    pkgs.qt6.qtwayland
    pkgs.firefox
    pkgs.chromium
    pkgs.dbus
    pkgs.xwayland
    poise.packages.${builtins.currentSystem}.xwayland-satellite
  ];
  QT_PLUGIN_PATH = "${pkgs.qt6.qtbase}/lib/qt-6/plugins:${pkgs.qt6.qtwayland}/lib/qt-6/plugins";
}
