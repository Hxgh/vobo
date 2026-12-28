//! Read-only access to legacy OS keychain entries so pre-existing VOBO\x01
//! encrypted stores can migrate once to plain 0600 JSON without creating new
//! keychain dependencies.

type KeyResult = Result<Option<[u8; 32]>, Box<dyn std::error::Error>>;

#[cfg(target_os = "macos")]
pub fn read_existing_key(service: &str) -> KeyResult {
    use security_framework::passwords::get_generic_password;
    match get_generic_password(service, "store") {
        Ok(bytes) => Ok(Some(
            bytes
                .try_into()
                .map_err(|_| "Invalid Vobo Keychain entry")?,
        )),
        Err(e) if e.code() == -25300 => Ok(None),
        Err(e) => Err(format!("Cannot read Vobo Keychain entry: {e}").into()),
    }
}

#[cfg(windows)]
pub fn read_existing_key(service: &str) -> KeyResult {
    use windows_sys::Win32::{Foundation::ERROR_NOT_FOUND, Security::Credentials::*};
    let mut name: Vec<u16> = format!("{service}/store\0").encode_utf16().collect();
    let mut entry = std::ptr::null_mut();
    // CredRead owns the returned allocation until CredFree. Only copy a complete key.
    unsafe {
        if CredReadW(name.as_ptr(), CRED_TYPE_GENERIC, 0, &mut entry) != 0 {
            let mut key = [0; 32];
            let valid = (*entry).CredentialBlobSize == 32 && !(*entry).CredentialBlob.is_null();
            if valid {
                std::ptr::copy_nonoverlapping((*entry).CredentialBlob, key.as_mut_ptr(), 32);
            }
            CredFree(entry.cast());
            return if valid {
                Ok(Some(key))
            } else {
                Err("Invalid Vobo credential".into())
            };
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_NOT_FOUND as i32) {
            return Ok(None);
        }
        Err(err.into())
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn read_existing_key(_service: &str) -> KeyResult {
    Ok(None)
}
