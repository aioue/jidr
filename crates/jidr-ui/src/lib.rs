//! Jidr Slint GUI (GPL-3.0-only, D18). A thin client: every action is a
//! protocol call through `jidr-client`; only view state lives here.

/// Code generated from `ui/*.slint` (it uses `unwrap` internally).
#[allow(
    clippy::all,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented
)]
mod ui {
    slint::include_modules!();
}
pub use ui::*;

pub mod app;
pub mod bridge;
pub mod desktop;
pub mod device_form;
pub mod fixtures;
pub mod goldens;
pub mod i18n;
pub mod launcher;
pub mod licenses;
pub mod model;
pub mod offscreen;
pub mod palette;
pub mod phones;
pub mod player;
pub mod preview;
pub mod recording;
pub mod root;
pub mod screen;
pub mod settings;
pub mod simulators;
pub mod snapshots;
pub mod startup;
pub mod widgets;
pub mod wizard;

pub use app::run;
