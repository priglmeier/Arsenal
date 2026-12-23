//! Random bytes from the operating system, for join codes and server keys.

use std::io;

#[cfg(unix)]
pub fn bytes(count: usize) -> io::Result<Vec<u8>> {
    use std::fs::File;
    use std::io::Read;
    let mut buf = vec![0u8; count];
    File::open("/dev/urandom")?.read_exact(&mut buf)?;
    Ok(buf)
}

#[cfg(windows)]
pub fn bytes(count: usize) -> io::Result<Vec<u8>> {
    use std::ffi::c_void;

    #[link(name = "bcrypt")]
    extern "system" {
        fn BCryptGenRandom(algorithm: *mut c_void, buffer: *mut u8, length: u32, flags: u32) -> i32;
    }
    // Use the system's preferred random number generator.
    const USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;

    let mut buf = vec![0u8; count];
    // SAFETY: the buffer is valid for `count` bytes, and no algorithm handle is needed
    // with the system-preferred flag.
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            buf.as_mut_ptr(),
            count as u32,
            USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status == 0 {
        Ok(buf)
    } else {
        Err(io::Error::new(io::ErrorKind::Other, "The system random generator failed"))
    }
}

/// A secret key: 32 random bytes as 64 hex characters.
pub fn token() -> io::Result<String> {
    Ok(bytes(32)?.iter().map(|b| format!("{b:02x}")).collect())
}

/// A join code such as `K7QM-4XNP`. Letters and digits that look alike are left out.
pub fn join_code() -> io::Result<String> {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let raw = bytes(8)?;
    let mut code = String::with_capacity(9);
    for (i, b) in raw.iter().enumerate() {
        if i == 4 {
            code.push('-');
        }
        code.push(ALPHABET[(*b & 31) as usize] as char);
    }
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_and_codes_have_the_right_shape_and_differ() {
        let a = token().unwrap();
        let b = token().unwrap();
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
        let code = join_code().unwrap();
        assert_eq!(code.len(), 9);
        assert_eq!(code.as_bytes()[4], b'-');
    }
}
