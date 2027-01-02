# Sourced by run-tty.sh, run-vkms.sh and the package's wrapper (flake.nix) before they change the GL
# variables.
#
# Records each variable's current value in POISE_ORIG_<VAR> (empty = unset, "=v" = set to v), so
# Poise gives its children the original environment (crates/poise-host/src/child_env.rs, which
# holds the same list). A marker the dev shell already set wins.
for _var in LD_LIBRARY_PATH __EGL_VENDOR_LIBRARY_FILENAMES GBM_BACKENDS_PATH LIBGL_DRIVERS_PATH VK_DRIVER_FILES VK_ADD_DRIVER_FILES ANV_DEBUG; do
    _marker="POISE_ORIG_$_var"
    if [[ ! -v "$_marker" ]]; then
        if [[ -v "$_var" ]]; then export "$_marker==${!_var}"; else export "$_marker="; fi
    fi
done
unset _var _marker
