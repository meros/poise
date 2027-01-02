//! The protocols of this crate with real apps on real sockets, and no Poise around them. An app
//! and the server share one thread, so nothing here waits for a time.

mod activation;
mod capture;
mod color_management;
mod color_representation;
mod content_type;
mod cost;
mod drag;
mod effects;
mod fractional_scale;
mod gamma_control;
mod global_shortcuts;
mod idle_inhibit;
mod idle_notify;
mod input_method;
mod layer_shell;
mod lock;
mod menus;
mod offers;
mod output_management;
mod output_power;
mod pens;
mod presentation;
mod said;
mod screens;
mod security_context;
mod selection;
mod shortcuts_inhibit;
mod support;
mod surfaces;
mod tearing_control;
mod virtual_pointer;
mod window_control;
mod window_list;
mod window_view;
mod windows;
