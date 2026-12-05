use ox_host_web::devices::{ClientIdentity, pairing_label, platform};

pub(crate) fn local() -> (String, ClientIdentity) {
    let (name, version) = native_details();
    (
        pairing_label(&name, "Phone"),
        ClientIdentity::new(Some(platform()), Some(&version)),
    )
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
