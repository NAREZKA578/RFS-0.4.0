//! One file per [`Screen`](super::screen::Screen): the items it draws and
//! what Back means on it. The registry in `ui/registry.rs` wires them up.

pub mod failed;
pub mod loading;
pub mod main_menu;
pub mod pause;
pub mod playing;
pub mod server_browser;
pub mod settings;
