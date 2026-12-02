//! Utility packages for common mobile operations.
//!
//! Each package is feature-gated and provides a shared API with
//! platform-specific implementations for iOS and Android.

#[cfg(feature = "url_launcher")]
pub mod url_launcher;

#[cfg(feature = "clipboard")]
pub mod clipboard;

