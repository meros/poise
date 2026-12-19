# Sourced by the Nix package's `poise` wrapper (flake.nix), after LD_LIBRARY_PATH is set.
#
# On NixOS, use the system Mesa under /run/opengl-driver like sway does: libgbm always loads the
# system's dri_gbm backend, and a different Mesa in the same process segfaulted in GBM/EGL init
# (shakedown of 2026-12-18). dev/run-tty.sh does the same for cargo-built binaries.
if [ -d /run/opengl-driver/lib ]; then
    export LD_LIBRARY_PATH="/run/opengl-driver/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
    if [ -e /run/opengl-driver/share/glvnd/egl_vendor.d/50_mesa.json ]; then
        export __EGL_VENDOR_LIBRARY_FILENAMES=/run/opengl-driver/share/glvnd/egl_vendor.d/50_mesa.json
    fi
    if [ -d /run/opengl-driver/lib/gbm ]; then
        export GBM_BACKENDS_PATH=/run/opengl-driver/lib/gbm
    fi
    if [ -d /run/opengl-driver/lib/dri ]; then
        export LIBGL_DRIVERS_PATH=/run/opengl-driver/lib/dri
    fi
fi
