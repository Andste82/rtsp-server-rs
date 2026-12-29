//! RTSP 1.0 (RFC 2326) without any network code.
//!
//! This module is internal and may change at any time. It is only public so
//! that the tests in `tests/` can reach it.
//!
//! Nothing in here allocates memory. Requests are borrowed from the receive
//! buffer and responses are written straight into the send buffer.

mod connection;
mod request;
mod response;
mod sdp;
mod transport;

pub use connection::{Connection, Context, Event, Reply, StreamInfo};
pub use request::{parse, Message, Method, ParseError, Parsed, Request};
pub use transport::Transport;

/// Largest request head a client may send, and the size of its receive buffer.
pub const MAX_REQUEST_LEN: usize = 1024;
/// Size of the send buffer that every response fits into.
pub const MAX_RESPONSE_LEN: usize = 1024;
/// Longest accepted request URI.
pub const MAX_URI_LEN: usize = 256;
/// Largest accepted request body. Bodies are skipped, not stored.
pub const MAX_BODY_LEN: usize = 4096;
/// Seconds without a sign of life after which a session ends.
pub const SESSION_TIMEOUT_SECS: u32 = 60;
