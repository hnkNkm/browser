//! OS cryptographically-secure random bytes backed by a cached descriptor.

#[cfg(unix)]
use std::fs::File;
#[cfg(unix)]
use std::io::Read;
#[cfg(unix)]
use std::sync::{LazyLock, Mutex};

#[cfg(unix)]
static URANDOM: LazyLock<Result<Mutex<File>, String>> = LazyLock::new(|| {
    File::open("/dev/urandom")
        .map(Mutex::new)
        .map_err(|error| error.to_string())
});

/// Fill `buf` with cryptographically-secure random bytes from the OS.
///
/// On Unix platforms, reuses a single cached `/dev/urandom` file descriptor
/// across calls instead of opening and closing the device each time.
pub fn fill_random_bytes(buf: &mut [u8]) -> std::io::Result<()> {
    if buf.is_empty() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        match &*URANDOM {
            Ok(mutex) => {
                let mut file = mutex.lock().unwrap_or_else(|poison| poison.into_inner());
                file.read_exact(buf)
            }
            Err(_) => {
                let mut file = File::open("/dev/urandom")?;
                file.read_exact(buf)
            }
        }
    }
    #[cfg(not(unix))]
    {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "fill_random_bytes is not yet implemented on this platform",
        ))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn fills_random_buffer_and_empty_slice() {
        let mut empty = [];
        fill_random_bytes(&mut empty).unwrap();
        let mut a = [0u8; 32];
        let mut b = [0u8; 32];
        fill_random_bytes(&mut a).unwrap();
        fill_random_bytes(&mut b).unwrap();
        assert_ne!(a, [0u8; 32]);
        assert_ne!(a, b);
    }
}
