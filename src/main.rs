//! DeskTuk - native Win32 desktop Nodes. Phase 0/1 proof of concept.
//!
//! No GUI framework: plain Win32 windows, GDI painting and Shell APIs via `windows-sys`.
#![windows_subsystem = "windows"]

#[cfg(not(windows))]
compile_error!("DeskTuk is a Windows application: build with --target x86_64-pc-windows-gnu or on Windows (msvc).");

mod app;
mod autostart;
mod catalog;
mod circles;
mod config;
mod desktop_view;
mod diag;
mod dock;
mod dock_drag;
mod dock_layout;
mod find;
mod hint;
mod host;
mod i18n;
mod items;
mod node;
mod selftest;
mod settings;
mod shell;
mod shell_menu;
mod theme;
mod tray;
mod views;
mod watch;
mod win;

fn main() {
    std::process::exit(app::run());
}
