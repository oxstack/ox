//! The Android local opt-in record is platform-independent, so include its
//! module directly and exercise it on the host. No Android API, file store or
//! Firebase SDK is loaded. Each test uses its own directory under TMPDIR.

#[path = "../src/android_alerts.rs"]
mod android_alerts;
