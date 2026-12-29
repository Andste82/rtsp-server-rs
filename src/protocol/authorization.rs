use crate::Password;

/// The parts of an `Authorization` header that matter for a Digest login.
#[derive(Debug, PartialEq, Eq)]
struct Login<'a> {
    nonce: &'a str,
    uri: &'a str,
    response: [u8; 16],
}

/// Result of checking a login.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Accepted,
    /// The password is right, but the login was made for another nonce. The
    /// client can repeat it without asking the user.
    Stale,
    Refused,
}

/// Checks the raw value of an `Authorization` header.
///
/// The URI is taken from the header, because some clients use the one of the
/// stream there for every request. The nonce belongs to one connection, so a
/// login cannot be reused by somebody else.
pub(super) fn check(header: &str, password: &Password, nonce: &str, method: &str) -> Outcome {
    let Some(login) = Login::parse(header) else {
        return Outcome::Refused;
    };
    let expected = password.response(login.nonce, method, login.uri);
    // Always compares everything, so that the time reveals nothing.
    let difference = expected
        .iter()
        .zip(login.response)
        .fold(0, |sum, (a, b)| sum | (a ^ b));
    if difference != 0 {
        Outcome::Refused
    } else if login.nonce != nonce {
        Outcome::Stale
    } else {
        Outcome::Accepted
    }
}

impl<'a> Login<'a> {
    fn parse(header: &'a str) -> Option<Self> {
        let (scheme, mut rest) = header.split_once(' ')?;
        if !scheme.eq_ignore_ascii_case("Digest") {
            return None;
        }
        let (mut nonce, mut uri, mut response) = (None, None, None);
        loop {
            rest = rest.trim_start_matches([' ', '\t', ',']);
            if rest.is_empty() {
                break;
            }
            let (name, after) = rest.split_once('=')?;
            let after = after.trim_start();
            let value = if let Some(quoted) = after.strip_prefix('"') {
                let end = end_of_quoted(quoted)?;
                rest = &quoted[end + 1..];
                &quoted[..end]
            } else {
                let end = after.find(',').unwrap_or(after.len());
                rest = &after[end..];
                after[..end].trim_end()
            };
            let slot = match name.trim_end() {
                name if name.eq_ignore_ascii_case("nonce") => &mut nonce,
                name if name.eq_ignore_ascii_case("uri") => &mut uri,
                name if name.eq_ignore_ascii_case("response") => &mut response,
                _ => continue,
            };
            *slot = Some(value);
        }
        Some(Self {
            nonce: nonce?,
            uri: uri?,
            response: parse_hash(response?)?,
        })
    }
}

/// Position of the closing quote. A backslash protects the next character.
fn end_of_quoted(text: &str) -> Option<usize> {
    let mut escaped = false;
    text.bytes().position(|byte| {
        let end = byte == b'"' && !escaped;
        escaped = byte == b'\\' && !escaped;
        end
    })
}

fn parse_hash(text: &str) -> Option<[u8; 16]> {
    if text.len() != 32 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u128::from_str_radix(text, 16).ok().map(u128::to_be_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_quoted_and_plain_values() {
        let header = "digest username=\"a\\\"b, nonce=x\", realm=\"r\",\tnonce=\"n\" , \
                      algorithm=MD5, URI=\"rtsp://h/a,b=c\",response=\
                      \"000102030405060708090a0b0c0d0eFF\"";
        let login = Login::parse(header).unwrap();
        assert_eq!((login.nonce, login.uri), ("n", "rtsp://h/a,b=c"));
        assert_eq!(login.response[..2], [0, 1]);
        assert_eq!(login.response[15], 255);
    }

    #[test]
    fn refuses_incomplete_logins() {
        let hash = "00000000000000000000000000000000";
        for header in [
            "",
            "Digest",
            "Basic dXNlcjpzZWNyZXQ=",
            "Digest nonce=\"n\", uri=\"u\"",
            "Digest nonce=\"n\", uri=\"u\", response=\"0\"",
            &format!("Digest nonce=\"n, uri=u, response={hash}"),
            &format!("Digest uri=u, response={hash}"),
            &format!("Basic nonce=n, uri=u, response={hash}"),
        ] {
            assert_eq!(Login::parse(header), None, "{header}");
        }
        let valid = format!("Digest nonce=n, uri=u, response={hash}");
        assert!(Login::parse(&valid).is_some());
    }
}
