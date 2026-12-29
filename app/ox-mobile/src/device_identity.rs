use ox_host_web::devices::{ClientIdentity, pairing_label, platform};

/// The installed app's version and build, as the store or the package names
/// them. Empty when the phone does not say.
pub(crate) fn installed() -> &'static str {
    static INSTALLED: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    INSTALLED.get_or_init(|| {
        let read = || {
            let (_, version) = native_details();
            crate::settings_ui::installed_version(&version, &native_build())
        };
        // Settings asks while it draws, and GPUI draws on a stack segment from
        // the heap. Android's runtime refuses to enter Java from a stack that
        // is not the thread's own, so ask from a thread that has one.
        #[cfg(target_os = "android")]
        let read = || std::thread::spawn(read).join().unwrap_or_default();
        read()
    })
}

pub(crate) fn local() -> (String, ClientIdentity) {
    let (name, version) = native_details();
    (
        pairing_label(&name, "Phone"),
        ClientIdentity::new(Some(platform()), Some(&version)),
    )
}

#[cfg(target_os = "ios")]
fn native_build() -> String {
    unsafe extern "C" {
        fn ox_ios_app_build(buffer: *mut u8, capacity: usize) -> usize;
    }
    let mut bytes = [0; 64];
    let length = unsafe { ox_ios_app_build(bytes.as_mut_ptr(), bytes.len()) };
    String::from_utf8_lossy(&bytes[..length]).into_owned()
}

#[cfg(target_os = "android")]
fn native_build() -> String {
    crate::native_pairing::app_build().unwrap_or_default()
}

#[cfg(target_os = "ios")]
fn native_details() -> (String, String) {
    unsafe extern "C" {
        fn ox_ios_device_identity(version: bool, buffer: *mut u8, capacity: usize) -> usize;
    }

    fn read(version: bool) -> String {
        let mut bytes = [0; 1024];
        let length = unsafe { ox_ios_device_identity(version, bytes.as_mut_ptr(), bytes.len()) };
        String::from_utf8_lossy(&bytes[..length]).into_owned()
    }

    (read(false), read(true))
}

#[cfg(target_os = "android")]
fn native_details() -> (String, String) {
    crate::native_pairing::device_identity().unwrap_or_default()
}
