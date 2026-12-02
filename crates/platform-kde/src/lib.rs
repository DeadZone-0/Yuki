#![cfg(target_os = "linux")]

mod kwin;
mod x11;

pub use kwin::run as run_wayland;
pub use x11::run as run_x11;
