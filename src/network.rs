use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime};

use crate::memory::{buffer, list};
use crate::password::Password;
use crate::protocol::{
    parse, Connection, Context, Event, Message, Transport, MAX_REQUEST_LEN, MAX_RESPONSE_LEN,
};
use crate::random::random;
use crate::rtp::HEADER_LEN;
use crate::server::{ServerConfig, Shared};
use crate::signal::lock;
use crate::{rtcp, Error};

/// How often the sockets are checked while there is no audio to send.
const POLL_INTERVAL: Duration = Duration::from_millis(20);
/// The same while no client is connected.
const IDLE_INTERVAL: Duration = Duration::from_millis(100);
/// How long a client may stay connected without a login, if one is needed.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a client gets to read the last data before the server closes the
/// connection.
const LINGER: Duration = Duration::from_secs(1);
/// Channel number and length that precede packets on the RTSP connection.
const INTERLEAVED_LEN: usize = 4;
/// UDP packets handled per round, so that a flood cannot stop the audio.
const MAX_UDP_PER_ROUND: usize = 16;

/// All sockets of the server. Everything in here belongs to one thread.
///
/// The sockets never block. The thread waits for the next audio packet and
/// checks all sockets whenever it wakes up. That needs no function that is
/// specific to an operating system, and the audio sets the pace anyway.
pub(crate) struct Network {
    listener: TcpListener,
    rtp: UdpSocket,
    rtcp: UdpSocket,
    udp_ports: (u16, u16),
    timeout: Duration,
    /// The password all current clients know.
    password: Option<Password>,
    slots: Box<[Slot]>,
    /// A client that found no free slot. It is refused only after one more
    /// round, because it may be the successor of one that has just left.
    waiting: Option<(TcpStream, SocketAddr)>,
    /// The latest client that was turned away because all slots are in use.
    refused: Option<(TcpStream, Instant)>,
    /// For UDP packets and for clients without a slot.
    scratch: Box<[u8]>,
}

/// Memory for one client, reserved at startup.
struct Slot {
    receive: Box<[u8]>,
    send: Box<[u8]>,
    client: Option<Client>,
}

struct Client {
    socket: TcpStream,
    /// The server only ever sends to this address.
    peer: SocketAddr,
    /// Address on which this client reached the server.
    server: IpAddr,
    connection: Connection,
    /// Bytes in the receive buffer.
    received: usize,
    /// Bytes of the input to ignore.
    skip: usize,
    /// The part of the send buffer that still has to be sent. Nothing new is
    /// written before it is empty, so packets and responses never mix.
    unsent: std::ops::Range<usize>,
    playing: Option<Playing>,
    last_sign_of_life: Instant,
    /// Whether the server is open or the client has logged in. Others cannot
    /// extend their time, so they cannot occupy all slots.
    trusted: bool,
    /// Set when the server ends the connection. Only what is in the send buffer
    /// still gets sent.
    closing: Option<Instant>,
}

struct Playing {
    stream: usize,
    transport: Transport,
    /// Number of the next packet for this client. `None` while the client waits
    /// for a stream that is just ending to become available again.
    position: Option<u64>,
    /// Set when the stream has ended, but not all packets are sent yet: the
    /// position and the time when it was reached.
    ending: Option<(u64, Instant)>,
    packets: u32,
    bytes: u32,
    next_report: Instant,
}

/// Why a client is disconnected.
type Reason = &'static str;

impl Network {
    pub(crate) fn bind(config: &ServerConfig, largest_payload: usize) -> Result<Self, Error> {
        if config.max_clients == 0 {
            return Err(Error::InvalidConfig("max_clients"));
        }
        let seconds = config.session_timeout.as_secs();
        if seconds == 0 || u32::try_from(seconds).is_err() {
            return Err(Error::InvalidConfig("session_timeout"));
        }
        let packet_len = HEADER_LEN + largest_payload;
        let send_len = MAX_RESPONSE_LEN.max(INTERLEAVED_LEN + packet_len);
        let mut slots = list(config.max_clients)?;
        for _ in 0..config.max_clients {
            slots.push(Slot {
                receive: buffer(MAX_REQUEST_LEN)?,
                send: buffer(send_len)?,
                client: None,
            });
        }

        let listener = TcpListener::bind(config.address)?;
        listener.set_nonblocking(true)?;
        let (rtp, rtcp) = udp_pair(config.address, config.udp_port)?;
        rtp.set_nonblocking(true)?;
        rtcp.set_nonblocking(true)?;
        Ok(Self {
            udp_ports: (rtp.local_addr()?.port(), rtcp.local_addr()?.port()),
            listener,
            rtp,
            rtcp,
            timeout: config.session_timeout,
            password: config.password,
            slots: slots.into_boxed_slice(),
            waiting: None,
            refused: None,
            scratch: buffer(send_len)?,
        })
    }

    pub(crate) fn address(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Serves clients until the server is stopped.
    pub(crate) fn run(&mut self, shared: &Shared) {
        while !shared.stopping.load(Ordering::Acquire) {
            let now = Instant::now();
            self.receive_udp(now);
            self.update_password(shared);

            let mut round = Round {
                rtp: &self.rtp,
                rtcp: &self.rtcp,
                udp_ports: self.udp_ports,
                timeout: self.timeout,
                password: self.password.as_ref(),
                scratch: &mut self.scratch,
                shared,
                now,
            };
            let (mut busy, mut connected) = (false, false);
            for slot in &mut self.slots {
                busy |= slot.serve(&mut round);
                connected |= slot.client.is_some();
            }
            busy |= self.accept(now);
            for channel in &shared.channels {
                if channel.has_ended() && channel.clients() == 0 {
                    channel.reopen();
                }
            }
            if !busy {
                shared.signal.wait_timeout(if connected {
                    POLL_INTERVAL
                } else {
                    IDLE_INTERVAL
                });
            }
        }
    }

    /// Applies a changed password. Whoever listens has to log in again.
    fn update_password(&mut self, shared: &Shared) {
        let password = *lock(&shared.password);
        if self.password != password {
            self.password = password;
            for slot in &mut self.slots {
                slot.disconnect(shared, "the password has changed");
            }
        }
    }

    /// Disconnects all clients and closes the ports.
    pub(crate) fn close(mut self, shared: &Shared) {
        for slot in &mut self.slots {
            slot.disconnect(shared, "the server stops");
        }
    }

    /// Accepts at most one client and returns whether there was one.
    fn accept(&mut self, now: Instant) -> bool {
        if let Some((socket, since)) = &mut self.refused {
            if has_left(socket, &mut self.scratch, *since, now) {
                self.refused = None;
            }
        }
        // Errors are temporary, for example a client that is already gone.
        let waited = self.waiting.is_some();
        let next = self.waiting.take();
        let Some((socket, peer)) = next.or_else(|| self.listener.accept().ok()) else {
            return false;
        };
        let Some(slot) = self.slots.iter_mut().find(|slot| slot.client.is_none()) else {
            if !waited {
                self.waiting = Some((socket, peer));
                return true;
            }
            log::info!("{peer} refused, all {} slots are in use", self.slots.len());
            let reply = Connection::busy(&mut self.scratch);
            // A new connection has an empty send buffer, so this fits.
            let _ = socket.set_nonblocking(true);
            let _ = (&socket).write(&self.scratch[..reply.len]);
            let _ = socket.shutdown(Shutdown::Write);
            self.refused = Some((socket, now));
            return true;
        };
        match Client::new(socket, peer, self.password.is_none(), now) {
            Ok(client) => {
                log::info!("{peer} connected");
                slot.client = Some(client);
            }
            Err(error) => log::info!("{peer} lost: {error}"),
        }
        true
    }

    /// Reads RTCP. The content does not matter, it only shows that the client
    /// is still there. Clients also send empty packets to the RTP port to open
    /// a firewall.
    fn receive_udp(&mut self, now: Instant) {
        for socket in [&self.rtp, &self.rtcp] {
            for _ in 0..MAX_UDP_PER_ROUND {
                match socket.recv_from(&mut self.scratch) {
                    Ok((_, from)) => {
                        for client in self.slots.iter_mut().filter_map(|s| s.client.as_mut()) {
                            if client.receives_udp_at(from) {
                                client.last_sign_of_life = now;
                            }
                        }
                    }
                    Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                    // Windows reports here that an earlier packet could not be
                    // delivered. That says nothing about the next one.
                    Err(_) => {}
                }
            }
        }
    }
}

/// Binds two neighboring ports, the first one even, as RFC 3550 recommends.
fn udp_pair(address: SocketAddr, port: u16) -> Result<(UdpSocket, UdpSocket), Error> {
    let bind_one = |port| {
        let mut address = address;
        address.set_port(port);
        UdpSocket::bind(address)
    };
    let bind = |first: u16| -> io::Result<_> { Ok((bind_one(first)?, bind_one(first + 1)?)) };
    if port == u16::MAX {
        return Err(Error::InvalidConfig("udp_port"));
    }
    if port != 0 {
        return Ok(bind(port)?);
    }
    let mut attempts = 0;
    loop {
        let free = bind_one(0)?.local_addr()?.port();
        match bind(free & !1) {
            Ok(pair) => return Ok(pair),
            // Another program may use the neighboring port.
            Err(_) if attempts < 50 => attempts += 1,
            Err(error) => return Err(error.into()),
        }
    }
}

/// What all clients need while they are served.
struct Round<'a> {
    rtp: &'a UdpSocket,
    rtcp: &'a UdpSocket,
    udp_ports: (u16, u16),
    timeout: Duration,
    password: Option<&'a Password>,
    scratch: &'a mut [u8],
    shared: &'a Shared,
    now: Instant,
}

impl Slot {
    /// Does everything that is possible without waiting. Returns whether the
    /// client sent something, so that there may be more to do.
    fn serve(&mut self, round: &mut Round) -> bool {
        let Some(client) = &mut self.client else {
            return false;
        };
        match client.serve(&mut self.receive, &mut self.send, round) {
            Ok(busy) => busy,
            Err(reason) => {
                self.disconnect(round.shared, reason);
                true
            }
        }
    }

    fn disconnect(&mut self, shared: &Shared, reason: Reason) {
        if let Some(mut client) = self.client.take() {
            client.stop_playing(shared);
            log::info!("{} disconnected: {reason}", client.peer);
        }
    }
}

impl Client {
    fn new(socket: TcpStream, peer: SocketAddr, trusted: bool, now: Instant) -> io::Result<Self> {
        socket.set_nonblocking(true)?;
        // Audio packets must not wait for each other. Without this option they
        // may, but still arrive.
        let _ = socket.set_nodelay(true);
        Ok(Self {
            server: socket.local_addr()?.ip().to_canonical(),
            socket,
            peer,
            connection: Connection::new(random(), random()),
            received: 0,
            skip: 0,
            unsent: 0..0,
            playing: None,
            last_sign_of_life: now,
            trusted,
            closing: None,
        })
    }

    fn receives_udp_at(&self, address: SocketAddr) -> bool {
        matches!(
            self.playing,
            Some(Playing { transport: Transport::Udp { rtp, rtcp }, .. })
                if address.ip() == self.peer.ip() && [rtp, rtcp].contains(&address.port())
        )
    }

    fn serve(
        &mut self,
        receive: &mut [u8],
        send: &mut [u8],
        round: &mut Round,
    ) -> Result<bool, Reason> {
        let timeout = if self.trusted {
            round.timeout
        } else {
            round.timeout.min(LOGIN_TIMEOUT)
        };
        if round.now.duration_since(self.last_sign_of_life) >= timeout {
            return Err("no sign of life");
        }
        self.flush(send, round.now)?;
        if let Some(since) = self.closing {
            return self.finish(receive, since, round.now);
        }
        // Requests come first. Otherwise a client whose connection is too slow
        // for the audio could never stop it.
        let busy = self.receive(receive, send, round)?;
        if self.closing.is_none() {
            self.send_audio(send, round)?;
            self.check_end(round);
        }
        Ok(busy)
    }

    fn renew(&mut self, now: Instant) {
        if self.trusted {
            self.last_sign_of_life = now;
        }
    }

    /// Closes the connection after the last packet of a stream that has ended.
    fn check_end(&mut self, round: &Round) {
        let Some(playing) = &mut self.playing else {
            return;
        };
        let channel = &round.shared.channels[playing.stream];
        let Some(position) = playing.position.filter(|_| channel.has_ended()) else {
            return;
        };
        let since = match playing.ending {
            Some((before, since)) if before == position => since,
            _ => round.now,
        };
        playing.ending = Some((position, since));
        let missing = channel.head().saturating_sub(position);
        if missing == 0 || round.now.duration_since(since) >= LINGER {
            channel.count_dropped(missing);
            log::info!("{}: the stream has ended", self.peer);
            self.stop_playing(round.shared);
            self.closing = Some(round.now);
        }
    }

    /// Sends what is left in the send buffer, as far as possible.
    fn flush(&mut self, send: &[u8], now: Instant) -> Result<(), Reason> {
        while !self.unsent.is_empty() {
            match self.socket.write(&send[self.unsent.clone()]) {
                Ok(0) => return Err("connection closed"),
                Ok(count) => {
                    self.unsent.start += count;
                    // The client makes room, so it still reads.
                    self.renew(now);
                }
                Err(error) if is_temporary(&error) => break,
                Err(_) => return Err("connection lost"),
            }
        }
        Ok(())
    }

    fn finish(&mut self, receive: &mut [u8], since: Instant, now: Instant) -> Result<bool, Reason> {
        if self.unsent.is_empty() {
            let _ = self.socket.shutdown(Shutdown::Write);
        }
        if has_left(&mut self.socket, receive, since, now) {
            return Err("closed by the server");
        }
        Ok(false)
    }

    /// Reads once and answers all complete requests.
    fn receive(
        &mut self,
        receive: &mut [u8],
        send: &mut [u8],
        round: &mut Round,
    ) -> Result<bool, Reason> {
        let mut busy = false;
        if self.unsent.is_empty() && self.received < receive.len() {
            match self.socket.read(&mut receive[self.received..]) {
                Ok(0) => return Err("connection closed"),
                Ok(count) => {
                    self.received += count;
                    busy = true;
                }
                Err(error) if is_temporary(&error) => {}
                Err(_) => return Err("connection lost"),
            }
        }

        let mut start = 0;
        while self.unsent.is_empty() && self.closing.is_none() {
            let skipped = self.skip.min(self.received - start);
            start += skipped;
            self.skip -= skipped;
            if start == self.received {
                break;
            }
            let reply = match parse(&receive[start..self.received]) {
                Ok(None) => break,
                Ok(Some(parsed)) => {
                    start += parsed.consumed;
                    self.skip = parsed.skip;
                    self.renew(round.now);
                    match parsed.message {
                        Message::Interleaved { .. } => continue,
                        Message::Request(request) => {
                            let context = Context {
                                streams: &round.shared.streams,
                                server: self.server,
                                udp_ports: Some(round.udp_ports),
                                timeout_secs: round.timeout.as_secs() as u32,
                                password: round.password,
                            };
                            let reply = self.connection.handle(&request, &context, send);
                            if self.connection.is_logged_in() && !self.trusted {
                                self.trusted = true;
                                self.renew(round.now);
                            }
                            reply
                        }
                    }
                }
                Err(error) => Connection::reject(error, send),
            };
            self.unsent = 0..reply.len;
            match reply.event {
                Event::None => {}
                Event::Play { stream, transport } => {
                    self.start_playing(stream, transport, round);
                }
                Event::Stop => self.stop_playing(round.shared),
                Event::Close => {
                    self.stop_playing(round.shared);
                    self.closing = Some(round.now);
                }
            }
            self.flush(send, round.now)?;
        }
        receive.copy_within(start..self.received, 0);
        self.received -= start;
        Ok(busy)
    }

    fn start_playing(&mut self, stream: usize, transport: Transport, round: &Round) {
        self.stop_playing(round.shared);
        log::info!("{} plays {}", self.peer, round.shared.streams[stream].path);
        self.playing = Some(Playing {
            stream,
            transport,
            position: None,
            ending: None,
            packets: 0,
            bytes: 0,
            next_report: round.now,
        });
        self.join(round);
    }

    /// Registers a new listener. If the stream is ending for its last listeners,
    /// the new one waits until they are gone and the source can start again.
    fn join(&mut self, round: &Round) {
        if let Some(playing @ Playing { position: None, .. }) = &mut self.playing {
            let channel = &round.shared.channels[playing.stream];
            if !channel.has_ended() || channel.clients() == 0 {
                playing.position = Some(channel.join());
            }
        }
    }

    fn stop_playing(&mut self, shared: &Shared) {
        if let Some(playing) = self.playing.take() {
            if playing.position.is_some() {
                shared.channels[playing.stream].leave();
            }
        }
    }

    /// Sends all packets that are ready and the client can take.
    fn send_audio(&mut self, send: &mut [u8], round: &mut Round) -> Result<(), Reason> {
        self.join(round);
        let Some(mut playing) = self.playing.take() else {
            return Ok(());
        };
        let result = self.send_packets(&mut playing, send, round);
        self.playing = Some(playing);
        result
    }

    fn send_packets(
        &mut self,
        playing: &mut Playing,
        send: &mut [u8],
        round: &mut Round,
    ) -> Result<(), Reason> {
        let channel = &round.shared.channels[playing.stream];
        let Some(position) = &mut playing.position else {
            return Ok(());
        };
        if !self.unsent.is_empty() {
            channel.skip_lost(position);
            return Ok(());
        }
        // Packets that arrive from now on have to wait for the next round. A
        // source that never pauses could otherwise keep the thread here.
        let end = channel.head();
        let mut sent = false;
        while self.unsent.is_empty() && *position < end {
            let len = match playing.transport {
                Transport::Udp { rtp, .. } => {
                    let Some(len) = channel.read(position, round.scratch) else {
                        break;
                    };
                    match round.rtp.send_to(&round.scratch[..len], self.at_port(rtp)) {
                        Ok(_) => len,
                        Err(error) if is_temporary(&error) || is_out_of_buffers(&error) => {
                            // Try the same packet again in the next round.
                            *position -= 1;
                            break;
                        }
                        Err(_) => {
                            channel.count_dropped(1);
                            continue;
                        }
                    }
                }
                Transport::Tcp { rtp, .. } => {
                    let packet = &mut send[INTERLEAVED_LEN..];
                    let Some(len) = channel.read(position, packet) else {
                        break;
                    };
                    self.send_interleaved(rtp, len, send, round.now)?;
                    len
                }
            };
            sent = true;
            playing.packets = playing.packets.wrapping_add(1);
            playing.bytes = playing.bytes.wrapping_add((len - HEADER_LEN) as u32);
        }

        // Right after a packet the media time matches the clock best.
        if sent && self.unsent.is_empty() && round.now >= playing.next_report {
            playing.next_report = round.now + rtcp::INTERVAL;
            let (clock, now) = (channel.clock(), SystemTime::now());
            match playing.transport {
                Transport::Udp { rtcp: port, .. } => {
                    rtcp::write(round.scratch, clock, now, playing.packets, playing.bytes);
                    // The next report replaces a lost one.
                    let _ = round
                        .rtcp
                        .send_to(&round.scratch[..rtcp::REPORT_LEN], self.at_port(port));
                }
                Transport::Tcp { rtcp: channel, .. } => {
                    let report = &mut send[INTERLEAVED_LEN..];
                    rtcp::write(report, clock, now, playing.packets, playing.bytes);
                    self.send_interleaved(channel, rtcp::REPORT_LEN, send, round.now)?;
                }
            }
        }
        Ok(())
    }

    /// Sends the packet that starts after the first four bytes of `send`.
    fn send_interleaved(
        &mut self,
        channel: u8,
        len: usize,
        send: &mut [u8],
        now: Instant,
    ) -> Result<(), Reason> {
        let [high, low] = (len as u16).to_be_bytes();
        send[..INTERLEAVED_LEN].copy_from_slice(&[b'$', channel, high, low]);
        self.unsent = 0..INTERLEAVED_LEN + len;
        self.flush(send, now)
    }

    fn at_port(&self, port: u16) -> SocketAddr {
        let mut address = self.peer;
        address.set_port(port);
        address
    }
}

/// Waits until a refused client has read the reason. Closing the connection
/// while there is unread input could make the response disappear.
fn has_left(socket: &mut TcpStream, scratch: &mut [u8], since: Instant, now: Instant) -> bool {
    if now.duration_since(since) >= LINGER {
        return true;
    }
    match socket.read(scratch) {
        Ok(count) => count == 0,
        Err(error) => !is_temporary(&error),
    }
}

fn is_temporary(error: &io::Error) -> bool {
    matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted)
}

/// ESP-IDF reports this for UDP while all Wi-Fi buffers are in use, for example
/// because the radio channel is busy for a moment.
fn is_out_of_buffers(error: &io::Error) -> bool {
    error.kind() == ErrorKind::OutOfMemory
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn full_wifi_buffers_are_recognized() {
        const ENOMEM: i32 = 12;
        const EHOSTUNREACH: i32 = 113;
        assert!(is_out_of_buffers(&io::Error::from_raw_os_error(ENOMEM)));
        assert!(!is_out_of_buffers(&io::Error::from_raw_os_error(
            EHOSTUNREACH
        )));
    }
}
