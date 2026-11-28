//! Small Win32 helpers the desktop shares: strings as Windows takes them, and reading the
//! current user's registry.

use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD, RegGetValueW};

/// `s` as a nul-terminated UTF-16 string.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Copies `s` into one of the shell's fixed buffers, nul-terminated and cut to fit.
pub fn fill(buf: &mut [u16], s: &str) {
    let room = buf.len() - 1;
    let mut n = 0;
    for (slot, unit) in buf.iter_mut().zip(s.encode_utf16().take(room)) {
        *slot = unit;
        n += 1;
    }
    buf[n] = 0;
}

/// A binary value under `HKEY_CURRENT_USER\key`, up to 64 bytes.
pub fn registry_binary(key: &str, value: &str) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; 64];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` takes up to `len` bytes, and the names are nul-terminated and outlive the call.
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(key).as_ptr(),
            wide(value).as_ptr(),
            RRF_RT_REG_BINARY,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut len,
        )
    };
    (ok == 0).then(|| {
        buf.truncate(len as usize);
        buf
    })
}

/// A DWORD value under `HKEY_CURRENT_USER\key`.
pub fn registry_dword(key: &str, value: &str) -> Option<u32> {
    let (mut v, mut len) = (0u32, size_of::<u32>() as u32);
    // SAFETY: `v` takes the DWORD, of the size `len` says; the names outlive the call.
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(key).as_ptr(),
            wide(value).as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut v).cast(),
            &mut len,
        )
    };
    (ok == 0).then_some(v)
}
