#!/bin/sh
# Installs Poise: the one list of what belongs on a system. `just install` and the Nix package
# (flake.nix) both run it, and so can any other package.
#
#   dist/install.sh PREFIX [BINARIES [LICENCES]]     BINARIES: the folder with the built programs,
#   target/release by default. LICENCES: what dist/licences.py wrote
#
# With DESTDIR set, the files go below it, and still name each other by PREFIX.
set -eu

prefix="${1:?usage: dist/install.sh PREFIX [BINARIES [LICENCES]]}"
here="$(dirname "$0")"
binaries="${2:-$here/../target/release}"
to="${DESTDIR:-}$prefix"

for program in poise poise-host poisectl; do
    install -Dm755 "$binaries/$program" "$to/bin/$program"
done
# Not for a shell: D-Bus starts it.
install -Dm755 "$binaries/poise-portal" "$to/libexec/poise-portal"

# The login session starts the programs of its own prefix, whatever PATH a login screen has.
install -Dm755 "$here/poise-session" "$to/bin/poise-session"
for program in poise poise-host; do
    grep -q ":-$program}" "$to/bin/poise-session"
    sed -i "s|:-$program}|:-$prefix/bin/$program}|" "$to/bin/poise-session"
done

install -Dm644 "$here/poise.desktop" "$to/share/wayland-sessions/poise.desktop"
# GDM leaves out a session whose program is not on its own PATH, which on NixOS is nearly empty. Exec
# stays a name: the login finds it on the user's PATH, where a newer Poise in a profile comes first.
grep -q "^TryExec=poise$" "$to/share/wayland-sessions/poise.desktop"
sed -i "s|^TryExec=.*|TryExec=$prefix/bin/poise|" "$to/share/wayland-sessions/poise.desktop"
icons="$to/share/icons/hicolor"
install -Dm644 "$here/icons/poise.svg" "$icons/scalable/apps/poise.svg"
install -Dm644 "$here/icons/poise-symbolic.svg" "$icons/symbolic/apps/poise-symbolic.svg"
install -Dm644 "$here/poise-portals.conf" "$to/share/xdg-desktop-portal/poise-portals.conf"
install -Dm644 "$here/poise.portal" "$to/share/xdg-desktop-portal/portals/poise.portal"
service=share/dbus-1/services/org.freedesktop.impl.portal.desktop.poise.service
install -Dm644 "$here/org.freedesktop.impl.portal.desktop.poise.service" "$to/$service"
grep -q "@prefix@" "$to/$service"
sed -i "s|@prefix@|$prefix|" "$to/$service"
install -Dm644 "$here/poise-session.target" "$to/lib/systemd/user/poise-session.target"
install -Dm644 "$here/../LICENSE" "$to/share/licenses/poise/LICENSE"
# The font in the programs, and the packages they are built from.
install -Dm644 "$here/../crates/poise-render/assets/fonts/Inter-LICENSE" \
    "$to/share/licenses/poise/Inter-LICENSE"
if [ -n "${3:-}" ]; then
    install -Dm644 "$3" "$to/share/licenses/poise/THIRD_PARTY_LICENCES.txt"
fi
