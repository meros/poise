//! What the scanner writes from the protocols in `protocols/`, which no crate has.

macro_rules! protocol {
    ($name:ident, $file:literal) => {
        pub mod $name {
            #![allow(dead_code, non_camel_case_types, unused_unsafe, unused_variables)]
            #![allow(non_upper_case_globals, non_snake_case, unused_imports)]
            #![allow(missing_docs, clippy::all, clippy::pedantic, clippy::nursery)]

            use wayland_server;
            use wayland_server::protocol::*;

            pub mod __interfaces {
                use wayland_server::backend as wayland_backend;
                use wayland_server::protocol::__interfaces::*;
                wayland_scanner::generate_interfaces!($file);
            }
            use self::__interfaces::*;

            wayland_scanner::generate_server_code!($file);
        }
    };
}

protocol!(window_view, "protocols/poise-window-view-v1.xml");
protocol!(global_shortcuts, "protocols/poise-global-shortcuts-v1.xml");
protocol!(
    effect_shape,
    "protocols/wlrfx-background-effect-shape-v1.xml"
);
