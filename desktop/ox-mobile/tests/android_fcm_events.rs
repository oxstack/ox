//! The opt-in FCM adapter compiles into the Android library only, so include
//! its typed event state directly and exercise the pure parser, dedup and
//! bounded queue on the host. No Firebase SDK, intent or permission call runs.

#[path = "../src/android_fcm.rs"]
mod android_fcm;
