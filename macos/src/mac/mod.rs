//! macOS 平台层（AppKit/AX/CG）。

pub mod app;
pub mod ax;
pub mod cf;
pub mod dialog;
pub mod draw;
pub mod hotkey;
pub mod launch;
pub mod panel;
pub mod probe;
pub mod ui;

pub fn run_gui() -> i32 {
    app::run_gui()
}
