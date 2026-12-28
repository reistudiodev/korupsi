//! Connect a phone: the Rust twin of the macOS app's `Phone/` folder. The
//! computer listens on the local network (port 8787); a phone pairs with a
//! six-digit code shown on screen (or a token from a QR code) and then
//! drives Claude Code (`claude -p` in stream-json mode), shell commands and
//! the folder browser over a WebSocket.

pub mod bridge;
pub mod codec;
pub mod desktop;
pub mod devices;
pub mod history;
pub mod net;
pub mod pairing;
pub mod pr;
pub mod relay;
mod session;
pub mod widgets;

pub use bridge::{Bridge, DeviceInfo, Status};
pub use devices::Scope;
pub use desktop::{DesktopCommand, DesktopLiveChat, DesktopWorkspaceSnapshot};
pub use pairing::PairingCode;
