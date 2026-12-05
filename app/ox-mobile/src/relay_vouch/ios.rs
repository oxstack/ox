//! `DCAppAttestService` through the Objective-C bridge in `AppAttest.m`.

use super::{AppAttest, AttestError};

unsafe extern "C" {
    fn ox_ios_app_attest_supported() -> bool;
    fn ox_ios_app_attest_generate_key(
        out: *mut *mut u8,
        out_length: *mut usize,
        error_code: *mut i64,
    ) -> bool;
    fn ox_ios_app_attest_attest_key(
        key_id: *const u8,
        key_id_length: usize,
        hash: *const u8,
        hash_length: usize,
        out: *mut *mut u8,
        out_length: *mut usize,
        error_code: *mut i64,
    ) -> bool;
    fn ox_ios_app_attest_generate_assertion(
        key_id: *const u8,
        key_id_length: usize,
        hash: *const u8,
        hash_length: usize,
        out: *mut *mut u8,
        out_length: *mut usize,
        error_code: *mut i64,
    ) -> bool;
    fn ox_ios_app_attest_free(bytes: *mut u8);
}

/// Call a bridge function and copy out the bytes it returns.
fn bytes(
    call: impl FnOnce(*mut *mut u8, *mut usize, *mut i64) -> bool,
) -> Result<Vec<u8>, AttestError> {
    let mut out = std::ptr::null_mut();
    let mut length = 0usize;
    let mut code = -1i64;
    if !call(&raw mut out, &raw mut length, &raw mut code) {
        return Err(AttestError::from_code(code));
    }
    let copy = if out.is_null() {
        Vec::new()
    } else {
        // SAFETY: on success the bridge returns a malloc'd buffer of `length`
        // bytes that stays valid until it is freed below.
        unsafe { std::slice::from_raw_parts(out, length) }.to_vec()
    };
    // SAFETY: `out` is NULL or the bridge's malloc'd buffer, freed once.
    unsafe { ox_ios_app_attest_free(out) };
    Ok(copy)
}

pub(crate) struct Device;

impl AppAttest for Device {
    fn supported(&self) -> bool {
        // SAFETY: reads a property of the shared service; no arguments.
        unsafe { ox_ios_app_attest_supported() }
    }

    fn generate_key(&self) -> Result<String, AttestError> {
        // SAFETY: the out-pointers are valid locals owned by `bytes`.
        let key_id = bytes(|out, length, code| unsafe {
            ox_ios_app_attest_generate_key(out, length, code)
        })?;
        String::from_utf8(key_id).map_err(|_| AttestError::Other)
    }

    fn attest_key(&self, key_id: &str, hash: &[u8; 32]) -> Result<Vec<u8>, AttestError> {
        // SAFETY: the key id and hash outlive the blocking call, which copies
        // them; the out-pointers are valid locals owned by `bytes`.
        bytes(|out, length, code| unsafe {
            ox_ios_app_attest_attest_key(
                key_id.as_ptr(),
                key_id.len(),
                hash.as_ptr(),
                hash.len(),
                out,
                length,
                code,
            )
        })
    }

    fn assertion(&self, key_id: &str, hash: &[u8; 32]) -> Result<Vec<u8>, AttestError> {
        // SAFETY: as for `attest_key`.
        bytes(|out, length, code| unsafe {
            ox_ios_app_attest_generate_assertion(
                key_id.as_ptr(),
                key_id.len(),
                hash.as_ptr(),
                hash.len(),
                out,
                length,
                code,
            )
        })
    }
}
