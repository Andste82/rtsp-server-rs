use std::fmt;

use md5::{Digest, Md5};

/// A user name and a password for the server.
///
/// Only the hash that the login needs is kept, not the password itself.
///
/// ```
/// use rtsp_server::Password;
///
/// let password = Password::new("listener", "correct horse");
/// // An application can store the hash instead of the password.
/// let restored = Password::from_hash(password.hash());
/// assert_eq!(password, restored);
/// ```
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Password([u8; 16]);

impl Password {
    /// The name of the protected area (the Digest realm). It is part of the
    /// hash and players may show it.
    pub const REALM: &'static str = "RTSP server";

    /// Uses this user name and password.
    pub fn new(user: &str, password: &str) -> Self {
        Self(md5(&[user, ":", Self::REALM, ":", password]))
    }

    /// Uses a hash from [`hash`](Self::hash).
    ///
    /// It is the MD5 hash of `user:RTSP server:password`, so other programs can
    /// compute it too.
    pub fn from_hash(hash: [u8; 16]) -> Self {
        Self(hash)
    }

    /// The hash that replaces user name and password. Whoever knows it can log
    /// in, so it has to be protected like a password.
    pub fn hash(&self) -> [u8; 16] {
        self.0
    }

    /// The response of a Digest login (RFC 2617, without `qop`).
    pub(crate) fn response(&self, nonce: &str, method: &str, uri: &str) -> [u8; 16] {
        let mut request = [0; 32];
        let mut secret = [0; 32];
        let request = hex(&md5(&[method, ":", uri]), &mut request);
        md5(&[hex(&self.0, &mut secret), ":", nonce, ":", request])
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Password(..)")
    }
}

fn md5(parts: &[&str]) -> [u8; 16] {
    let mut hash = Md5::new();
    for part in parts {
        hash.update(part.as_bytes());
    }
    hash.finalize().into()
}

fn hex<'a>(bytes: &[u8; 16], out: &'a mut [u8; 32]) -> &'a str {
    for (pair, byte) in out.chunks_exact_mut(2).zip(bytes) {
        pair.copy_from_slice(&[digit(byte >> 4), digit(byte & 15)]);
    }
    std::str::from_utf8(out).unwrap_or_default()
}

fn digit(value: u8) -> u8 {
    b"0123456789abcdef"[usize::from(value)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_match_the_standard() {
        // Computed with md5sum.
        let password = Password::new("user", "secret");
        let mut text = [0; 32];
        assert_eq!(
            hex(&password.hash(), &mut text),
            "dbae51cb7a9062ce4cbe20d7d57b4b35"
        );
        let response = password.response("0123456789abcdef", "DESCRIBE", "rtsp://h/mic0");
        assert_eq!(
            hex(&response, &mut text),
            "4bb892db6403cb77dcb95f0fd70d3ff6"
        );
    }

    #[test]
    fn debug_output_hides_the_hash() {
        let text = format!("{:?}", Password::new("user", "secret"));
        assert_eq!(text, "Password(..)");
    }
}
