type KeyResult = Result<[u8; 32], Box<dyn std::error::Error>>;
fn generate() -> KeyResult {
    let mut key = [0; 32];
    getrandom::fill(&mut key).map_err(|e| e.to_string())?;
    Ok(key)
}

#[cfg(target_os = "macos")]
pub fn key(service: &str) -> KeyResult {
    use security_framework::passwords::{get_generic_password, set_generic_password};
    match get_generic_password(service, "store") {
        Ok(bytes) => bytes
            .try_into()
            .map_err(|_| "Invalid Zelu Keychain entry".into()),
        Err(e) if e.code() == -25300 => {
            let key = generate()?;
            set_generic_password(service, "store", &key)?;
            Ok(key)
        }
        Err(e) => Err(format!("Cannot read Zelu Keychain entry: {e}").into()),
    }
}

#[cfg(windows)]
pub fn key(service: &str) -> KeyResult {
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
                Ok(key)
            } else {
                Err("Invalid Zelu credential".into())
            };
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(ERROR_NOT_FOUND as i32) {
            return Err(err.into());
        }
        let mut key = generate()?;
        let cred = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: name.as_mut_ptr(),
            CredentialBlobSize: 32,
            CredentialBlob: key.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..Default::default()
        };
        if CredWriteW(&cred, 0) == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(key)
    }
}
#[cfg(not(any(windows, target_os = "macos")))]
pub fn key(_service: &str) -> KeyResult {
    Err("Secure storage not supported".into())
}
