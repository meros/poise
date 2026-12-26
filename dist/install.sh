#!/bin/sh
# Installs Poise: the one list of what belongs on a system. `just install` and the Nix package
# (flake.nix) both run it, and so can any other package.
#
#   dist/install.sh PREFIX [BINARIES]     BINARIES: the folder with the built programs,
#                                         target/release by default
#
# With DESTDIR set, the files go below it, and still name each other by PREFIX.
set -eu

prefix="${1:?usage: dist/install.sh PREFIX [BINARIES]}"
here="$(dirname "$0")"
binaries="${2:-$here/../target/release}"
to="${DESTDIR:-}$prefix"

for program in poise poise-host poisectl; do
    install -Dm755 "$binaries/$program" "$to/bin/$program"
done

# The login session starts the programs of its own prefix, whatever PATH a login screen has.
install -Dm755 "$here/poise-session" "$to/bin/poise-session"
for program in poise poise-host; do
    grep -q ":-$program}" "$to/bin/poise-session"
    sed -i "s|:-$program}|:-$prefix/bin/$program}|" "$to/bin/poise-session"
done

install -Dm644 "$here/poise.desktop" "$to/share/wayland-sessions/poise.desktop"
install -Dm644 "$here/poise-portals.conf" "$to/share/xdg-desktop-portal/poise-portals.conf"
install -Dm644 "$here/poise-session.target" "$to/lib/systemd/user/poise-session.target"
install -Dm644 "$here/../LICENSE" "$to/share/licenses/poise/LICENSE"
