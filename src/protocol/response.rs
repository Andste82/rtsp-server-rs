use core::fmt::{self, Write};

/// The status codes this server uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Status {
    Ok,
    BadRequest,
    Unauthorized,
    NotFound,
    RequestTooLarge,
    UriTooLong,
    SessionNotFound,
    InvalidState,
    UnsupportedTransport,
    InternalError,
    NotImplemented,
    Unavailable,
    VersionNotSupported,
    OptionNotSupported,
}

impl Status {
    fn line(self) -> &'static str {
        match self {
            Self::Ok => "200 OK",
            Self::BadRequest => "400 Bad Request",
            Self::Unauthorized => "401 Unauthorized",
            Self::NotFound => "404 Not Found",
            Self::RequestTooLarge => "413 Request Entity Too Large",
            Self::UriTooLong => "414 Request-URI Too Large",
            Self::SessionNotFound => "454 Session Not Found",
            Self::InvalidState => "455 Method Not Valid in This State",
            Self::UnsupportedTransport => "461 Unsupported Transport",
            Self::InternalError => "500 Internal Server Error",
            Self::NotImplemented => "501 Not Implemented",
            Self::Unavailable => "503 Service Unavailable",
            Self::VersionNotSupported => "505 RTSP Version Not Supported",
            Self::OptionNotSupported => "551 Option Not Supported",
        }
    }
}

/// Writes text into a fixed buffer and fails when it is full.
pub(super) struct Buffer<'a> {
    bytes: &'a mut [u8],
    len: usize,
}

impl<'a> Buffer<'a> {
    pub(super) fn new(bytes: &'a mut [u8]) -> Self {
        Self { bytes, len: 0 }
    }

    pub(super) fn len(&self) -> usize {
        self.len
    }

    pub(super) fn clear(&mut self) {
        self.len = 0;
    }

    /// Writes the status line and the headers that every response has.
    pub(super) fn start(&mut self, status: Status, cseq: Option<u32>) -> fmt::Result {
        write!(self, "RTSP/1.0 {}\r\n", status.line())?;
        if let Some(cseq) = cseq {
            write!(self, "CSeq: {cseq}\r\n")?;
        }
        self.write_str("Server: rtsp-server-rs\r\n")
    }

    /// Ends the headers of a response without a body.
    pub(super) fn end(&mut self) -> fmt::Result {
        self.write_str("\r\n")
    }
}

impl fmt::Write for Buffer<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let end = self.len + text.len();
        let target = self.bytes.get_mut(self.len..end).ok_or(fmt::Error)?;
        target.copy_from_slice(text.as_bytes());
        self.len = end;
        Ok(())
    }
}

/// Measures text without storing it, for the `Content-Length` header.
pub(super) struct Counter(pub(super) usize);

impl fmt::Write for Counter {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.0 += text.len();
        Ok(())
    }
}
