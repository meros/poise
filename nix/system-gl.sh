# Sourced by the Nix package's `poise` wrapper (flake.nix), after LD_LIBRARY_PATH is set.
#
# On NixOS, use the system Mesa under /run/opengl-driver like sway does: libgbm always loads the
# system's dri_gbm backend, and a different Mesa in the same process segfaulted in GBM/EGL init
# (shakedown of 2026-12-18). dev/run-tty.sh sources this too, for cargo-built binaries.
#
# EGL gets every driver that the system lists, in the system's order: NVIDIA's comes before Mesa's
# where it is installed, and says no to a card that is not its own. nix/test-system-gl.sh checks it.
poise_gl="${POISE_SYSTEM_GL:-/run/opengl-driver}"
if [ -d "$poise_gl/lib" ]; then
    export LD_LIBRARY_PATH="$poise_gl/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
    poise_egl=
    for poise_file in "$poise_gl"/share/glvnd/egl_vendor.d/*.json; do
        [ ! -e "$poise_file" ] || poise_egl="${poise_egl:+$poise_egl:}$poise_file"
    done
    if [ -n "$poise_egl" ]; then
        export __EGL_VENDOR_LIBRARY_FILENAMES="$poise_egl"
    fi
    if [ -d "$poise_gl/lib/gbm" ]; then
        export GBM_BACKENDS_PATH="$poise_gl/lib/gbm"
    fi
    if [ -d "$poise_gl/lib/dri" ]; then
        export LIBGL_DRIVERS_PATH="$poise_gl/lib/dri"
    fi
    # Poise goes on with Vulkan on the processor when the card's fails. A system that has none of its
    # own gets the package's.
    poise_lvp=
    for poise_file in "$poise_gl"/share/vulkan/icd.d/lvp_icd*.json; do
        [ ! -e "$poise_file" ] || poise_lvp="$poise_file"
    done
    if [ -z "$poise_lvp" ] && [ -n "${POISE_OWN_MESA:-}" ]; then
        for poise_file in "$POISE_OWN_MESA"/share/vulkan/icd.d/lvp_icd*.json; do
            [ ! -e "$poise_file" ] || export VK_ADD_DRIVER_FILES="$poise_file${VK_ADD_DRIVER_FILES:+:$VK_ADD_DRIVER_FILES}"
        done
    fi
elif [ -n "${POISE_OWN_MESA:-}" ] && [ -z "${__EGL_VENDOR_LIBRARY_FILENAMES:-}" ]; then
    # Another distribution. Its drivers are built against its own libraries, which do not go together
    # with those from Nix, so everything comes from the Mesa that the package brings. Somebody who
    # chose an EGL driver, as nixGL does, keeps it.
    export __EGL_VENDOR_LIBRARY_FILENAMES="$POISE_OWN_MESA/share/glvnd/egl_vendor.d/50_mesa.json"
    export GBM_BACKENDS_PATH="$POISE_OWN_MESA/lib/gbm"
    export LIBGL_DRIVERS_PATH="$POISE_OWN_MESA/lib/dri"
    poise_vk=
    for poise_file in "$POISE_OWN_MESA"/share/vulkan/icd.d/*.json; do
        [ ! -e "$poise_file" ] || poise_vk="${poise_vk:+$poise_vk:}$poise_file"
    done
    [ -z "$poise_vk" ] || export VK_DRIVER_FILES="$poise_vk"
fi
unset poise_gl poise_egl poise_vk poise_lvp poise_file POISE_OWN_MESA
