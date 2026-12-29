use core::fmt::{self, Write};
use std::net::IpAddr;

use super::authorization::{self, Outcome};
use super::request::{Method, ParseError, Request};
use super::response::{Buffer, Counter, Status};
use super::transport::{Accepted, Transport};
use super::{sdp, MAX_URI_LEN};
use crate::{AudioFormat, Password};

/// Wrong passwords after which the connection is closed.
const MAX_WRONG_LOGINS: u8 = 5;

const METHODS: &str = "OPTIONS, DESCRIBE, SETUP, PLAY, TEARDOWN, GET_PARAMETER";

/// What the protocol needs to know about a stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamInfo {
    /// Path with a leading and without a trailing slash, for example `/mic0`.
    pub path: Box<str>,
    /// Format of the samples.
    pub format: AudioFormat,
    /// RTP payload type, 96 to 127.
    pub payload_type: u8,
    /// Audio per packet in milliseconds, 0 if it is less than one.
    pub packet_ms: u8,
}

/// The surroundings of a request.
#[derive(Clone, Copy, Debug)]
pub struct Context<'a> {
    /// All streams of the server.
    pub streams: &'a [StreamInfo],
    /// Address on which the client reached the server.
    pub server: IpAddr,
    /// UDP ports for RTP and RTCP, or `None` if only TCP is available.
    pub udp_ports: Option<(u16, u16)>,
    /// Seconds without a sign of life after which a session ends.
    pub timeout_secs: u32,
    /// Required for everything except OPTIONS, or `None` for an open server.
    pub password: Option<&'a Password>,
}

/// What the network part has to do after sending a response.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// Nothing.
    None,
    /// Start sending this stream.
    Play {
        /// Index into [`Context::streams`].
        stream: usize,
        /// Where to send it.
        transport: Transport,
    },
    /// Stop sending.
    Stop,
    /// Close the connection.
    Close,
}

/// A response in the send buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub struct Reply {
    /// Length of the response.
    pub len: usize,
    /// What to do afterwards.
    pub event: Event,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Idle,
    Ready { stream: usize, transport: Transport },
    Playing,
}

/// The RTSP state of one client connection, which has at most one session.
#[derive(Debug)]
pub struct Connection {
    session: u64,
    nonce: Nonce,
    logged_in: bool,
    wrong_logins: u8,
    state: State,
}

impl Connection {
    /// Creates the state for a new client.
    ///
    /// Both values must be random. Knowing `session` is enough to control the
    /// session of an open server, and an old `nonce` could be used to log in
    /// with a recorded request.
    pub fn new(session: u64, nonce: u64) -> Self {
        Self {
            session,
            nonce: Nonce::new(nonce),
            logged_in: false,
            wrong_logins: 0,
            state: State::Idle,
        }
    }

    /// Whether the client has proved that it knows the password.
    pub fn is_logged_in(&self) -> bool {
        self.logged_in
    }

    /// Answers a request. The response is written to `out`.
    pub fn handle(&mut self, request: &Request, context: &Context, out: &mut [u8]) -> Reply {
        let mut out = Buffer::new(out);
        let before = self.state;
        let event = match self.answer(request, context, &mut out) {
            Ok(Ok(event)) => event,
            Ok(Err(status)) => {
                out.clear();
                return refuse(status, Some(request), Event::None, &mut out);
            }
            Err(fmt::Error) => {
                // The client did not get its answer, so nothing has happened.
                self.state = before;
                out.clear();
                return refuse(Status::InternalError, Some(request), Event::None, &mut out);
            }
        };
        Reply {
            len: out.len(),
            event,
        }
    }

    /// Answers a client that the server has no room for.
    pub fn busy(out: &mut [u8]) -> Reply {
        refuse(
            Status::Unavailable,
            None,
            Event::Close,
            &mut Buffer::new(out),
        )
    }

    /// Answers input that could not be parsed. The connection must be closed.
    pub fn reject(error: ParseError, out: &mut [u8]) -> Reply {
        let status = match error {
            ParseError::Malformed => Status::BadRequest,
            ParseError::TooLarge => Status::RequestTooLarge,
        };
        refuse(status, None, Event::Close, &mut Buffer::new(out))
    }

    /// The outer error means that `out` is full, the inner one is an answer.
    fn answer(
        &mut self,
        request: &Request,
        context: &Context,
        out: &mut Buffer,
    ) -> Result<Result<Event, Status>, fmt::Error> {
        if let Err(status) = self.check(request) {
            return Ok(Err(status));
        }
        if let Some(outcome) = self.refused_login(request, context) {
            out.start(Status::Unauthorized, Some(request.cseq))?;
            write!(
                out,
                "WWW-Authenticate: Digest realm=\"{}\", nonce=\"{}\"",
                Password::REALM,
                self.nonce.text()
            )?;
            if outcome == Outcome::Stale {
                out.write_str(", stale=true")?;
            }
            out.write_str("\r\n")?;
            out.end()?;
            // Slows down programs that try many passwords.
            let give_up = self.wrong_logins >= MAX_WRONG_LOGINS;
            return Ok(Ok(if give_up { Event::Close } else { Event::None }));
        }
        // Only now, so that nobody can look for sessions without a login.
        if let Err(status) = self.check_session(request) {
            return Ok(Err(status));
        }
        let mut event = Event::None;
        match request.method {
            Method::Options => {
                out.start(Status::Ok, Some(request.cseq))?;
                write!(out, "Public: {METHODS}\r\n")?;
                out.end()?;
            }
            Method::Describe => {
                let Some((_, stream)) = find(context.streams, path(request.uri)) else {
                    return Ok(Err(Status::NotFound));
                };
                let mut length = Counter(0);
                sdp::write(&mut length, stream, context.server)?;
                let base = without_query(request.uri).trim_end_matches('/');
                out.start(Status::Ok, Some(request.cseq))?;
                write!(
                    out,
                    "Content-Base: {base}/\r\n\
                     Content-Type: application/sdp\r\n\
                     Content-Length: {}\r\n\r\n",
                    length.0
                )?;
                sdp::write(out, stream, context.server)?;
            }
            Method::Setup => {
                let path = path(request.uri);
                let path = path
                    .strip_suffix(sdp::TRACK)
                    .filter(|rest| rest.ends_with('/'))
                    .unwrap_or(path);
                let Some((stream, _)) = find(context.streams, path) else {
                    return Ok(Err(Status::NotFound));
                };
                // A session has one stream. A client may still change its
                // transport before PLAY.
                let allowed = match self.state {
                    State::Idle => true,
                    State::Ready { stream: chosen, .. } => chosen == stream,
                    State::Playing => false,
                };
                if !allowed {
                    return Ok(Err(Status::InvalidState));
                }
                let udp = context.udp_ports.is_some();
                let Some(transport) = request
                    .transport
                    .and_then(|header| Transport::choose(header, udp))
                else {
                    return Ok(Err(Status::UnsupportedTransport));
                };
                self.state = State::Ready { stream, transport };
                let accepted = Accepted {
                    transport,
                    server_ports: context.udp_ports,
                };
                out.start(Status::Ok, Some(request.cseq))?;
                write!(out, "Transport: {accepted}\r\n")?;
                self.write_session(context, out)?;
                out.end()?;
            }
            Method::Play => {
                if let State::Ready { stream, transport } = self.state {
                    self.state = State::Playing;
                    event = Event::Play { stream, transport };
                }
                out.start(Status::Ok, Some(request.cseq))?;
                self.write_session(context, out)?;
                out.end()?;
            }
            Method::Teardown => {
                if self.state == State::Playing {
                    event = Event::Stop;
                }
                self.state = State::Idle;
                out.start(Status::Ok, Some(request.cseq))?;
                out.end()?;
            }
            Method::GetParameter => {
                out.start(Status::Ok, Some(request.cseq))?;
                if self.state != State::Idle {
                    self.write_session(context, out)?;
                }
                out.end()?;
            }
            Method::Other => return Ok(Err(Status::NotImplemented)),
        }
        Ok(Ok(event))
    }

    /// Checks everything that does not depend on the method.
    fn check(&self, request: &Request) -> Result<(), Status> {
        if !request.version_supported {
            return Err(Status::VersionNotSupported);
        }
        if request.uri.len() > MAX_URI_LEN {
            return Err(Status::UriTooLong);
        }
        if request.require.is_some() {
            return Err(Status::OptionNotSupported);
        }
        Ok(())
    }

    /// Why a request needs a login, or `None` if it may continue.
    fn refused_login(&mut self, request: &Request, context: &Context) -> Option<Outcome> {
        // Clients ask for the methods first, often without a login.
        let password = context
            .password
            .filter(|_| request.method != Method::Options)?;
        let outcome = request.authorization.map_or(Outcome::Refused, |header| {
            authorization::check(header, password, self.nonce.text(), request.method_name)
        });
        match outcome {
            Outcome::Accepted => {
                self.logged_in = true;
                self.wrong_logins = 0;
                return None;
            }
            Outcome::Refused if request.authorization.is_some() => {
                self.wrong_logins = self.wrong_logins.saturating_add(1);
            }
            _ => {}
        }
        Some(outcome)
    }

    fn check_session(&self, request: &Request) -> Result<(), Status> {
        let needs_session = matches!(request.method, Method::Play | Method::Teardown);
        match request.session {
            Some(id) if !self.owns(id) => Err(Status::SessionNotFound),
            None if needs_session => Err(Status::SessionNotFound),
            _ => Ok(()),
        }
    }

    fn owns(&self, id: &str) -> bool {
        // `from_str_radix` would also accept other spellings of the number.
        self.state != State::Idle
            && id.len() == 16
            && id.bytes().all(|b| b.is_ascii_hexdigit())
            && u64::from_str_radix(id, 16) == Ok(self.session)
    }

    fn write_session(&self, context: &Context, out: &mut Buffer) -> fmt::Result {
        write!(
            out,
            "Session: {:016x};timeout={}\r\n",
            self.session, context.timeout_secs
        )
    }
}

/// A number that belongs to one connection, as 16 hexadecimal digits.
#[derive(Debug)]
struct Nonce([u8; 16]);

impl Nonce {
    fn new(value: u64) -> Self {
        let digit = |n: usize| b"0123456789abcdef"[(value >> (60 - 4 * n)) as usize & 15];
        Self(core::array::from_fn(digit))
    }

    fn text(&self) -> &str {
        core::str::from_utf8(&self.0).unwrap_or_default()
    }
}

fn refuse(status: Status, request: Option<&Request>, event: Event, out: &mut Buffer) -> Reply {
    let written = out
        .start(status, request.map(|request| request.cseq))
        .and_then(
            |()| match (status, request.and_then(|request| request.require)) {
                (Status::NotImplemented, _) => write!(out, "Public: {METHODS}\r\n"),
                // RFC 2326 asks to repeat the option. Oversized ones are left out.
                (Status::OptionNotSupported, Some(option)) if option.len() <= MAX_URI_LEN => {
                    write!(out, "Unsupported: {option}\r\n")
                }
                _ => Ok(()),
            },
        );
    if written.and_then(|()| out.end()).is_err() {
        // Not even an error fits. Sending half a response would be worse.
        return Reply {
            len: 0,
            event: Event::Close,
        };
    }
    Reply {
        len: out.len(),
        event,
    }
}

fn find<'a>(streams: &'a [StreamInfo], path: &str) -> Option<(usize, &'a StreamInfo)> {
    let path = path.trim_end_matches('/');
    streams
        .iter()
        .enumerate()
        .find(|(_, stream)| &*stream.path == path)
}

fn without_query(uri: &str) -> &str {
    uri.split('?').next().unwrap_or(uri)
}

/// The path of an absolute URI, or the text itself if it has no host.
fn path(uri: &str) -> &str {
    let uri = without_query(uri);
    match uri.split_once("://") {
        Some((_, rest)) => rest.find('/').map_or("/", |start| &rest[start..]),
        None => uri,
    }
}
