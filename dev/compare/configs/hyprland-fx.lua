-- dev/compare: Hyprland, effects on (its own defaults: rounded corners, blur, shadows, animations). Kept equal to sway.conf, poise.conf and niri.kdl
-- (docs/COMPARE.md). Hyprland 0.57 reads Lua. @...@ are filled in by dev/compare/session.sh.
local effects = true -- hyprland.lua: false

hl.monitor({
    output   = "@OUTPUT@",
    mode     = "@W@x@H@@@HZ@",
    position = "0x0",
    scale    = @SCALE@,
    vrr      = 0,
})

hl.config({
    general = {
        gaps_in     = 4, -- per side: 8 between windows, as sway's `gaps inner 8`
        gaps_out    = 8,
        border_size = 0,
    },
    decoration = {
        rounding = effects and 10 or 0,
        shadow   = { enabled = effects },
        blur     = { enabled = effects },
    },
    animations = { enabled = effects },
    misc = {
        disable_hyprland_logo    = true,
        disable_splash_rendering = true,
        force_default_wallpaper  = 0,
        background_color         = "rgb(303030)",
        vrr                      = 0,
    },
    input     = { follow_mouse = 0 },
    xwayland  = { enabled = false },
    ecosystem = { no_update_news = true, no_donation_nag = true },
})

hl.bind("SUPER + mouse:272", hl.dsp.window.drag(), { mouse = true })

hl.window_rule({
    name  = "poise-compare-float",
    match = { class = "^poise-compare-float$" },
    float = true,
})
