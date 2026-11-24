//! The lasting sign-in of a mail account (its refresh token) is stored encrypted with Windows DPAPI: only this
//! Windows user on this PC can decrypt it. Access tokens are kept in memory only.
use anyhow::{bail, Result};
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Cryptography::{
    BCryptGenRandom, CryptProtectData, CryptUnprotectData, BCRYPT_USE_SYSTEM_PREFERRED_RNG, CRYPTPROTECT_UI_FORBIDDEN,
    CRYPT_INTEGER_BLOB,
};

/// Extra input to DPAPI, so other programs of the same user can't decrypt the blob by just asking Windows.
const ENTROPY: &[u8] = b"wfaster email sign-in v1";

fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 }
}

fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    let v = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
    unsafe { LocalFree(out.pbData as _) };
    v
}

pub fn protect(plain: &[u8]) -> Result<Vec<u8>> {
    let (input, entropy) = (blob(plain), blob(ENTROPY));
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    let ok = unsafe {
        CryptProtectData(&input, std::ptr::null(), &entropy, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
    };
    if ok == 0 {
        bail!("Windows could not encrypt the sign-in: {}", std::io::Error::last_os_error());
    }
    Ok(take(out))
}

pub fn unprotect(sealed: &[u8]) -> Result<Vec<u8>> {
    let (input, entropy) = (blob(sealed), blob(ENTROPY));
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    let ok = unsafe {
        CryptUnprotectData(&input, std::ptr::null_mut(), &entropy, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
    };
    if ok == 0 {
        bail!("Windows could not read the saved sign-in (was it made by another Windows user?)");
    }
    Ok(take(out))
}

/// Cryptographically random bytes from Windows.
pub fn random(n: usize) -> Vec<u8> {
    let mut buf = vec![0u8; n];
    let status = unsafe { BCryptGenRandom(std::ptr::null_mut(), buf.as_mut_ptr(), n as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    assert!(status == 0, "BCryptGenRandom failed: {status:#x}");
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_is_not_plain_text() {
        let sealed = protect(b"refresh-token-123").unwrap();
        assert!(!sealed.windows(9).any(|w| w == b"refresh-t"));
        assert_eq!(unprotect(&sealed).unwrap(), b"refresh-token-123");
        assert!(unprotect(b"not a dpapi blob").is_err());
    }

    #[test]
    fn random_bytes_differ() {
        assert_eq!(random(32).len(), 32);
        assert_ne!(random(32), random(32));
    }
}
