use super::{MAX_BODY_LEN, MAX_REQUEST_LEN};

/// The request methods of RFC 2326 that matter to a playback server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// Asks which methods the server supports.
    Options,
    /// Asks for the stream description.
    Describe,
    /// Chooses the transport for a track.
    Setup,
    /// Starts sending.
    Play,
    /// Ends the session.
    Teardown,
    /// Used by clients as a sign of life.
    GetParameter,
    /// Everything else.
    Other,
}

impl Method {
    fn from_token(token: &str) -> Self {
        match token {
            "OPTIONS" => Self::Options,
            "DESCRIBE" => Self::Describe,
            "SETUP" => Self::Setup,
            "PLAY" => Self::Play,
            "TEARDOWN" => Self::Teardown,
            "GET_PARAMETER" => Self::GetParameter,
            _ => Self::Other,
        }
    }

    /// The name as sent, or nothing for unknown methods.
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Options => "OPTIONS",
            Self::Describe => "DESCRIBE",
            Self::Setup => "SETUP",
            Self::Play => "PLAY",
            Self::Teardown => "TEARDOWN",
            Self::GetParameter => "GET_PARAMETER",
            Self::Other => "",
        }
    }
}

/// The parts of a request that the server uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request<'a> {
    /// The method.
    pub method: Method,
    /// The URI exactly as sent.
    pub uri: &'a str,
    /// Whether the client speaks RTSP 1.x.
    pub version_supported: bool,
    /// Sequence number that the response repeats.
    pub cseq: u32,
    /// Session id without parameters.
    pub session: Option<&'a str>,
    /// Raw `Transport` header.
    pub transport: Option<&'a str>,
    /// Raw `Require` header.
    pub require: Option<&'a str>,
    /// Raw `Authorization` header.
    pub authorization: Option<&'a str>,
}

/// One item at the start of the receive buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Message<'a> {
    /// A request.
    Request(Request<'a>),
    /// The start of a binary packet that a client sent over the RTSP
    /// connection, normally RTCP.
    Interleaved {
        /// Channel number.
        channel: u8,
    },
}

/// Reasons to refuse the input. The connection cannot continue afterwards.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseError {
    /// The input is not a valid request.
    Malformed,
    /// The request exceeds the limits of this server.
    TooLarge,
}

/// A message together with the number of bytes it occupies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Parsed<'a> {
    /// The message.
    pub message: Message<'a>,
    /// Bytes to remove from the start of the buffer.
    pub consumed: usize,
    /// Bytes that follow and must be skipped: a request body or packet data.
    pub skip: usize,
}

/// Reads the message at the start of `buffer`.
///
/// Returns `None` if more bytes are needed. The caller may retry with the same
/// bytes plus new ones as often as it likes.
pub fn parse(buffer: &[u8]) -> Result<Option<Parsed<'_>>, ParseError> {
    // Some clients send empty lines between messages.
    let start = buffer
        .iter()
        .position(|b| !matches!(b, b'\r' | b'\n'))
        .unwrap_or(buffer.len());
    if buffer.get(start) == Some(&b'$') {
        return Ok(match buffer[start..] {
            [_, channel, high, low, ..] => Some(Parsed {
                message: Message::Interleaved { channel },
                consumed: start + 4,
                skip: usize::from(u16::from_be_bytes([high, low])),
            }),
            _ => None,
        });
    }

    let head = &buffer[..buffer.len().min(MAX_REQUEST_LEN)];
    let mut lines = Lines {
        head,
        position: start.min(head.len()),
    };
    match parse_head(&mut lines)? {
        Some((request, skip)) => Ok(Some(Parsed {
            message: Message::Request(request),
            consumed: lines.position,
            skip,
        })),
        None if buffer.len() >= MAX_REQUEST_LEN => Err(ParseError::TooLarge),
        None => Ok(None),
    }
}

fn parse_head<'a>(lines: &mut Lines<'a>) -> Result<Option<(Request<'a>, usize)>, ParseError> {
    let Some(request_line) = lines.next()? else {
        return Ok(None);
    };
    let mut words = request_line.split(' ').filter(|word| !word.is_empty());
    let (Some(method), Some(uri), Some(version), None) =
        (words.next(), words.next(), words.next(), words.next())
    else {
        return Err(ParseError::Malformed);
    };
    let version = version.strip_prefix("RTSP/").ok_or(ParseError::Malformed)?;

    let mut request = Request {
        method: Method::from_token(method),
        uri,
        version_supported: version.starts_with("1."),
        cseq: 0,
        session: None,
        transport: None,
        require: None,
        authorization: None,
    };
    let mut cseq = None;
    let mut body = None;
    loop {
        let Some(line) = lines.next()? else {
            return Ok(None);
        };
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':').ok_or(ParseError::Malformed)?;
        let (name, value) = (name.trim_end(), value.trim());
        if name.eq_ignore_ascii_case("CSeq") {
            set_once(&mut cseq, number(value)?)?;
        } else if name.eq_ignore_ascii_case("Content-Length") {
            set_once(&mut body, number(value)?)?;
        } else if name.eq_ignore_ascii_case("Session") {
            let id = value.split(';').next().unwrap_or("").trim_end();
            set_once(&mut request.session, id)?;
        } else if name.eq_ignore_ascii_case("Transport") {
            set_once(&mut request.transport, value)?;
        } else if name.eq_ignore_ascii_case("Authorization") {
            set_once(&mut request.authorization, value)?;
        } else if name.eq_ignore_ascii_case("Require") {
            request.require = Some(value);
        }
    }
    request.cseq = cseq.ok_or(ParseError::Malformed)?;
    let body = body.unwrap_or(0) as usize;
    if body > MAX_BODY_LEN {
        return Err(ParseError::TooLarge);
    }
    Ok(Some((request, body)))
}

/// Refuses repeated headers, because it is unclear which one counts.
fn set_once<T>(slot: &mut Option<T>, value: T) -> Result<(), ParseError> {
    match slot.replace(value) {
        None => Ok(()),
        Some(_) => Err(ParseError::Malformed),
    }
}

/// Like `str::parse`, but without a leading plus sign.
fn number(text: &str) -> Result<u32, ParseError> {
    if !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ParseError::Malformed);
    }
    text.parse().map_err(|_| ParseError::Malformed)
}

struct Lines<'a> {
    head: &'a [u8],
    position: usize,
}

impl<'a> Lines<'a> {
    /// The next complete line without its line break.
    fn next(&mut self) -> Result<Option<&'a str>, ParseError> {
        let rest = &self.head[self.position..];
        let Some(end) = rest.iter().position(|&b| b == b'\n') else {
            return Ok(None);
        };
        self.position += end + 1;
        let line = &rest[..end];
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        // Control characters could smuggle extra lines into a response.
        if line.iter().any(|&b| b.is_ascii_control() && b != b'\t') {
            return Err(ParseError::Malformed);
        }
        std::str::from_utf8(line)
            .map(Some)
            .map_err(|_| ParseError::Malformed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(input: &str) -> Request<'_> {
        match parse(input.as_bytes()).unwrap().unwrap().message {
            Message::Request(request) => request,
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn reads_a_complete_request() {
        let input = "SETUP rtsp://host:8554/mic0/trackID=0 RTSP/1.0\r\n\
                     CSeq: 3\r\nUser-Agent: test\r\nsession: 1f;timeout=60\r\n\
                     Transport: RTP/AVP;unicast;client_port=5000-5001\r\n\r\nnext";
        let parsed = parse(input.as_bytes()).unwrap().unwrap();
        assert_eq!(&input[parsed.consumed..], "next");
        assert_eq!(parsed.skip, 0);
        assert_eq!(
            request(input),
            Request {
                method: Method::Setup,
                uri: "rtsp://host:8554/mic0/trackID=0",
                version_supported: true,
                cseq: 3,
                session: Some("1f"),
                transport: Some("RTP/AVP;unicast;client_port=5000-5001"),
                require: None,
                authorization: None,
            }
        );
    }

    #[test]
    fn waits_for_the_rest_at_every_byte() {
        let input = b"\r\nOPTIONS * RTSP/1.0\r\nCSeq: 1\r\n\r\n";
        for len in 0..input.len() {
            assert_eq!(parse(&input[..len]), Ok(None), "after {len} bytes");
        }
        assert_eq!(parse(input).unwrap().unwrap().consumed, input.len());
    }

    #[test]
    fn accepts_bare_line_feeds() {
        assert_eq!(request("PLAY / RTSP/1.0\nCSeq: 9\n\n").cseq, 9);
    }

    #[test]
    fn reports_the_body_to_skip() {
        let input = b"GET_PARAMETER / RTSP/1.0\r\nCSeq: 1\r\nContent-Length: 12\r\n\r\n";
        assert_eq!(parse(input).unwrap().unwrap().skip, 12);
    }

    #[test]
    fn recognizes_interleaved_packets() {
        assert_eq!(parse(b"$\x01\x01"), Ok(None));
        assert_eq!(
            parse(b"$\x01\x01\x02data"),
            Ok(Some(Parsed {
                message: Message::Interleaved { channel: 1 },
                consumed: 4,
                skip: 258,
            }))
        );
    }

    #[test]
    fn skips_empty_lines_before_interleaved_packets() {
        let parsed = parse(b"\r\n\n$\x01\x00\x34").unwrap().unwrap();
        assert_eq!(parsed.message, Message::Interleaved { channel: 1 });
        assert_eq!((parsed.consumed, parsed.skip), (7, 0x34));
        assert_eq!(parse(b"\r\n$\x01"), Ok(None));
    }

    #[test]
    fn refuses_malformed_requests() {
        for input in [
            "OPTIONS\r\n\r\n",
            "OPTIONS *\r\n\r\n",
            "OPTIONS * HTTP/1.1\r\nCSeq: 1\r\n\r\n",
            "OPTIONS * RTSP/1.0 extra\r\nCSeq: 1\r\n\r\n",
            "OPTIONS * RTSP/1.0\r\n\r\n",
            "OPTIONS * RTSP/1.0\r\nCSeq:\r\n\r\n",
            "OPTIONS * RTSP/1.0\r\nCSeq: x\r\n\r\n",
            "OPTIONS * RTSP/1.0\r\nCSeq: +1\r\n\r\n",
            "OPTIONS * RTSP/1.0\r\nCSeq: 4294967296\r\n\r\n",
            "OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nCSeq: 2\r\n\r\n",
            "OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nno colon\r\n\r\n",
            "OPTIONS a\rb RTSP/1.0\r\nCSeq: 1\r\n\r\n",
        ] {
            assert_eq!(
                parse(input.as_bytes()),
                Err(ParseError::Malformed),
                "{input:?}"
            );
        }
        assert_eq!(
            parse(b"OPTIONS \xff RTSP/1.0\r\n"),
            Err(ParseError::Malformed)
        );
    }

    #[test]
    fn enforces_the_limits() {
        let endless = [b'A'; MAX_REQUEST_LEN];
        assert_eq!(parse(&endless[1..]), Ok(None));
        assert_eq!(parse(&endless), Err(ParseError::TooLarge));

        let body = b"PLAY / RTSP/1.0\r\nCSeq: 1\r\nContent-Length: 4097\r\n\r\n";
        assert_eq!(parse(body), Err(ParseError::TooLarge));
    }
}
