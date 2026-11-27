pub mod browser;
pub mod cdp;

pub use browser::detect_chromium_browser;
pub use cdp::{BridgeCommand, BridgeEngineHandle, BridgeEvent, capture_oauth_token_via_browser};
