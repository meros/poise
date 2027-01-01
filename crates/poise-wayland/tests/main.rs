//! The protocols of this crate with real apps on real sockets, and no Poise around them. An app
//! and the server share one thread, so nothing here waits for a time.

mod activation;
mod capture;
mod content_type;
mod fractional_scale;
mod gamma_control;
mod idle_inhibit;
mod idle_notify;
mod layer_shell;
mod output_management;
mod presentation;
mod screens;
mod security_context;
mod support;
mod surfaces;
mod window_list;
