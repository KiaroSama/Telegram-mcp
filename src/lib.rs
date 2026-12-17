//! Numera Telegram mcp native implementation. Telegram transport is mockable so tests
//! exercise local behavior without credentials or network side effects.
pub mod account_manager;
pub mod args;
pub mod backend;
pub mod documents;
pub mod emoji;
pub mod export;
pub mod logging;
pub mod permalinks;
pub mod proxy;
pub mod safeguard;
pub mod sanitize;
pub mod secret;
pub mod server;
pub mod session;
pub mod state;
pub mod supervisor;
pub mod text_fidelity;
pub mod time;
pub mod tl;
pub mod tools;
pub mod transfer;

pub const EMBEDDED_LOGO_PNG: &[u8] = include_bytes!("../docs/assets/logo.png");

pub(crate) fn lowercase_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut hex = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        hex.push(DIGITS[(byte >> 4) as usize] as char);
        hex.push(DIGITS[(byte & 15) as usize] as char);
    }
    hex
}

#[cfg(test)]
mod logo_tests {
    #[test]
    fn embedded_logo_is_valid_png() {
        assert!(crate::EMBEDDED_LOGO_PNG.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(crate::EMBEDDED_LOGO_PNG.len() > 1024);
    }
}
