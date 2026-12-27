//! Generic UTF-8 text helpers used for bounded display and sanitization.

pub mod sanitize;
pub mod truncate;

pub use sanitize::sanitize_control_characters;
pub use truncate::{
    truncate_utf8_bytes, utf16_len, utf16_prefix_byte_len, utf16_prefix_lossy,
};
