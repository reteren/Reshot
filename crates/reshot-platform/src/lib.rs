//! Reshot's Windows integration outside capture and recording: the resident shell thread
//! (global hotkeys, tray icon), single instance, autostart, clipboard and window helpers.

pub mod autostart;
pub mod browser;
pub mod clipboard;
pub mod cursor_freeze;
pub mod http;
pub mod installer;
pub mod print_screen;
pub mod security;
pub mod shell;
pub mod single_instance;
pub mod win;
mod tray_menu;
