//! Tests the whole server over real sockets.

mod common;

use std::io::Write;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use common::*;
use rtsp_server::{
    AudioFormat, AudioInput, AudioSource, Error, Password, RtspServer, ServerConfig, ServerHandle,
    SourceError, Stream,
};

/// Counts up from 1, so that every lost or repeated sample is noticed.
struct Ramp(i16);

impl Ramp {
    fn write(&mut self, input: &AudioInput) {
        input.write(&self.next());
    }

    fn next(&mut self) -> [i16; SAMPLES] {
        std::array::from_fn(|_| {
            self.0 = self.0.wrapping_add(1);
            self.0
        })
    }
}

fn dropped(handle: &ServerHandle) -> u32 {
    handle.status().next().unwrap().dropped_packets
}

fn playing(handle: &ServerHandle) -> u32 {
    handle.status().map(|stream| stream.clients).sum()
}

fn audio_arrives_unchanged(mut client: Client, input: &AudioInput) {
    let mut ramp = Ramp(0);
    let mut first = None;
    let mut expected = Ramp(0);
    for n in 0..200u16 {
        ramp.write(input);
        let packet = client.packet();
        let (sequence, timestamp, ssrc) =
            *first.get_or_insert((packet.sequence, packet.timestamp, packet.ssrc));
        assert_eq!(packet.sequence, sequence.wrapping_add(n));
        assert_eq!(
            packet.timestamp,
            timestamp.wrapping_add(u32::from(n) * SAMPLES as u32)
        );
        assert_eq!(packet.ssrc, ssrc);
        assert_eq!(packet.samples, expected.next());
    }
    let report = client.report();
    assert_eq!(report.len(), 48);
    assert_eq!(report[..4], [0x80, 200, 0, 6]);
    let word = |at: usize| u32::from_be_bytes(report[at..at + 4].try_into().unwrap());
    let (_, timestamp, ssrc) = first.unwrap();
    assert_eq!(word(4), ssrc);
    let (packets, bytes) = (word(20), word(24));
    assert!(packets >= 1);
    assert_eq!(bytes, packets * SAMPLES as u32 * 2);
    // The media time is taken right after sending. The next packets may already
    // be waiting by then.
    let sent = timestamp.wrapping_add(packets * SAMPLES as u32);
    let ahead = word(16).wrapping_sub(sent);
    assert!(
        ahead % SAMPLES as u32 == 0 && ahead <= 3 * SAMPLES as u32,
        "{ahead}"
    );
}

#[test]
fn audio_arrives_unchanged_over_udp() {
    let (handle, input) = server(config());
    audio_arrives_unchanged(Client::play_udp(handle.address(), "/mic0"), &input);
    assert_eq!(dropped(&handle), 0);
    handle.stop();
}

#[test]
fn audio_arrives_unchanged_over_tcp() {
    let (handle, input) = server(config());
    audio_arrives_unchanged(Client::play_tcp(handle.address(), "/mic0"), &input);
    assert_eq!(dropped(&handle), 0);
    handle.stop();
}

#[test]
fn large_writes_only_lose_what_does_not_fit() {
    let (handle, input) = server(config());
    let mut client = Client::play_tcp(handle.address(), "/mic0");
    // Twelve packets at once, but the buffer has room for eight.
    let pcm: Vec<i16> = (0..12).flat_map(|n| [n; SAMPLES]).collect();
    input.write(&pcm);
    let first = client.packet();
    assert_eq!(first.samples, [4; SAMPLES]);
    for n in 5..12 {
        let packet = client.packet();
        assert_eq!(packet.samples, [n; SAMPLES]);
        assert_eq!(packet.sequence, first.sequence.wrapping_add(n as u16 - 4));
    }
    assert_eq!(dropped(&handle), 4);
    handle.stop();
}

#[test]
fn ipv6_works() {
    let address: SocketAddr = "[::1]:0".parse().unwrap();
    if TcpListener::bind(address).is_err() {
        eprintln!("skipped, no IPv6 here");
        return;
    }
    let (handle, input) = server(ServerConfig {
        address,
        ..config()
    });
    audio_arrives_unchanged(Client::play_udp(handle.address(), "/mic0"), &input);
    handle.stop();
}

#[test]
fn several_clients_and_streams_work_in_parallel() {
    let mut server = RtspServer::new(ServerConfig {
        max_clients: 6,
        ..config()
    });
    let stereo = AudioFormat {
        sample_rate: 16_000,
        channels: 2,
    };
    let (a, input_a) = Stream::new().audio_input(FORMAT);
    let (b, input_b) = Stream::new().packet_ms(20).audio_input(stereo);
    server.add("/a", a).unwrap();
    server.add("/b", b).unwrap();
    let handle = server.start().unwrap();
    let address = handle.address();

    let mut on_a: Vec<_> = (0..3).map(|_| Client::play_udp(address, "/a")).collect();
    let mut on_b: Vec<_> = (0..3).map(|_| Client::play_tcp(address, "/b")).collect();
    let status: Vec<_> = handle.status().map(|s| (s.path, s.clients)).collect();
    assert_eq!(status, [("/a", 3), ("/b", 3)]);

    for n in 0..50 {
        input_a.write(&[n; SAMPLES]);
        input_b.write(&[-n; 640]);
        for client in &mut on_a {
            assert_eq!(client.packet().samples, [n; SAMPLES]);
        }
        for client in &mut on_b {
            assert_eq!(client.packet().samples, [-n; 640]);
        }
    }
    handle.stop();
}

#[test]
fn slow_clients_do_not_disturb_others() {
    let (handle, input) = server(config());
    let _slow = Client::play_tcp(handle.address(), "/mic0");
    let mut good = Client::play_udp(handle.address(), "/mic0");
    let mut longest = Duration::ZERO;

    // The slow client never reads. Its system buffers can hold tens of
    // megabytes, so this has to be fast. `good` confirms every packet.
    let mut ramp = Ramp(0);
    let mut expected = Ramp(0);
    for _ in 0..200_000 {
        let start = Instant::now();
        ramp.write(&input);
        longest = longest.max(start.elapsed());
        assert_eq!(good.packet().samples, expected.next());
        if dropped(&handle) > 100 {
            println!("longest write: {longest:?}");
            handle.stop();
            return;
        }
    }
    panic!("the slow client should have lost packets");
}

#[test]
fn teardown_and_a_new_session_work_on_one_connection() {
    let (handle, input) = server(config());
    let mut client = Client::play_tcp(handle.address(), "/mic0");
    input.write(&[1; SAMPLES]);
    assert_eq!(client.packet().samples[0], 1);
    assert!(client.request("TEARDOWN", "").starts_with("RTSP/1.0 200"));
    assert_eq!(playing(&handle), 0);
    assert!(!input.is_playing());

    // These samples must never arrive, not even the incomplete packet.
    input.write(&[2; SAMPLES + 7]);
    client.start_tcp();
    input.write(&[3; SAMPLES]);
    assert_eq!(client.packet().samples, [3; SAMPLES]);
    handle.stop();
}

#[test]
fn clients_above_the_limit_are_refused() {
    let (handle, _input) = server(ServerConfig {
        max_clients: 2,
        ..config()
    });
    let first = Client::connect(handle.address(), "/mic0");
    let mut second = Client::connect(handle.address(), "/mic0");
    second.request("OPTIONS", "");

    let mut third = Client::connect(handle.address(), "/mic0");
    third.send("OPTIONS", "");
    assert!(third.response().starts_with("RTSP/1.0 503"));
    assert!(third.is_closed());

    // A free place is available again.
    drop(first);
    let mut fourth = Client::connect(handle.address(), "/mic0");
    assert!(fourth.request("OPTIONS", "").starts_with("RTSP/1.0 200"));
    second.request("OPTIONS", "");
    handle.stop();
}

#[test]
fn silent_clients_are_disconnected() {
    let (handle, input) = server(ServerConfig {
        session_timeout: Duration::from_secs(1),
        max_clients: 5,
        ..config()
    });
    let address = handle.address();
    let mut idle = Client::connect(address, "/mic0");
    let mut incomplete = Client::connect(address, "/mic0");
    let _silent = Client::play_udp(address, "/mic0");
    let mut rtcp = Client::play_udp(address, "/mic0");
    let mut requests = Client::play_udp(address, "/mic0");
    assert_eq!(playing(&handle), 3);

    for _ in 0..12 {
        thread::sleep(Duration::from_millis(200));
        // Sending bytes without ever finishing a request does not count.
        let _ = incomplete.socket.write_all(b"X");
        rtcp.send_rtcp();
        requests.request("GET_PARAMETER", "");
    }
    assert_eq!(playing(&handle), 2);
    assert!(idle.is_closed());
    assert!(incomplete.is_closed());
    input.write(&[5; SAMPLES]);
    assert_eq!(rtcp.packet().samples[0], 5);
    assert_eq!(requests.packet().samples[0], 5);
    handle.stop();
}

#[test]
fn clients_without_the_password_cannot_occupy_the_server() {
    let (handle, input) = server(ServerConfig {
        session_timeout: Duration::from_secs(1),
        password: Some(Password::new("me", "secret")),
        ..config()
    });
    let mut stranger = Client::connect(handle.address(), "/mic0");
    let mut friend = Client::play_tcp(handle.address(), "me:secret@/mic0");
    for _ in 0..12 {
        thread::sleep(Duration::from_millis(200));
        let _ = stranger
            .socket
            .write_all(b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\n\r\n");
        friend.send_rtcp();
    }
    assert!(stranger.is_closed());
    input.write(&[1; SAMPLES]);
    assert_eq!(friend.packet().samples[0], 1);
    handle.stop();
}

#[test]
fn clients_that_vanish_make_room() {
    let (handle, input) = server(ServerConfig {
        max_clients: 1,
        ..config()
    });
    for n in 0..50 {
        // The old connection was closed just before, so its slot is free.
        let mut client = Client::play_tcp(handle.address(), "/mic0");
        input.write(&[n; SAMPLES]);
        assert_eq!(client.packet().samples[0], n);
    }
    handle.stop();
}

#[test]
fn requests_may_arrive_in_pieces_or_together() {
    let (handle, _input) = server(config());
    let mut client = Client::connect(handle.address(), "/mic0");
    client.socket.set_nodelay(true).unwrap();
    for byte in b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\n\r\n" {
        client.socket.write_all(&[*byte]).unwrap();
        thread::sleep(Duration::from_millis(1));
    }
    assert!(client.response().contains("\r\nCSeq: 1\r\n"));

    let mut many = String::new();
    for n in 0..200 {
        many += &format!("GET_PARAMETER * RTSP/1.0\r\nCSeq: {n}\r\nContent-Length: 3\r\n\r\nabc");
    }
    client.socket.write_all(many.as_bytes()).unwrap();
    for n in 0..200 {
        assert!(client.response().contains(&format!("\r\nCSeq: {n}\r\n")));
    }
    handle.stop();
}

#[test]
fn garbage_is_refused_and_does_no_harm() {
    let (handle, input) = server(config());
    let mut good = Client::play_udp(handle.address(), "/mic0");
    let mut seed = 0x5eed_u64;
    for round in 0..50 {
        let mut bad = Client::connect(handle.address(), "/mic0");
        let garbage: Vec<u8> = (0..3000)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                (seed >> 32) as u8 | 1
            })
            .collect();
        let _ = bad.socket.write_all(&garbage);
        let _ = bad.socket.write_all(b"\r\n\r\n");
        input.write(&[round; SAMPLES]);
        assert_eq!(good.packet().samples[0], round);
    }
    let mut bad = Client::connect(handle.address(), "/mic0");
    eventually("a free slot", || {
        bad = Client::connect(handle.address(), "/mic0");
        let _ = bad.socket.write_all(b"nonsense\r\n\r\n");
        bad.response().starts_with("RTSP/1.0 400")
    });
    assert!(bad.is_closed());
    handle.stop();
}

/// Reports what the server does with it.
struct Probe {
    calls: mpsc::Sender<&'static str>,
    reads: u32,
    /// Fails after so many reads. The second start works.
    fail_after: u32,
}

impl AudioSource for Probe {
    fn format(&self) -> AudioFormat {
        FORMAT
    }
    fn start(&mut self) -> Result<(), SourceError> {
        self.calls.send("start").unwrap();
        Ok(())
    }
    fn read(&mut self, pcm: &mut [i16]) -> Result<usize, SourceError> {
        self.reads += 1;
        if self.reads == self.fail_after {
            return Err(SourceError::Failed);
        }
        thread::sleep(Duration::from_millis(2));
        pcm[..100].fill(7);
        Ok(100)
    }
    fn stop(&mut self) {
        self.calls.send("stop").unwrap();
    }
}

fn next_call(calls: &mpsc::Receiver<&'static str>) -> &'static str {
    calls.recv_timeout(Duration::from_secs(5)).unwrap_or("none")
}

fn probe(fail_after: u32) -> (Stream, mpsc::Receiver<&'static str>) {
    let (sender, calls) = mpsc::channel();
    let source = Probe {
        calls: sender,
        reads: 0,
        fail_after,
    };
    let stream = Stream::new().source_stack_size(64 * 1024).audio(source);
    (stream, calls)
}

#[test]
fn sources_run_only_while_somebody_listens() {
    let (stream, calls) = probe(u32::MAX);
    let mut server = RtspServer::new(config());
    server.add("/mic0", stream).unwrap();
    let handle = server.start().unwrap();
    for _ in 0..2 {
        assert!(calls.try_recv().is_err());
        let mut first = Client::play_udp(handle.address(), "/mic0");
        let mut second = Client::play_tcp(handle.address(), "/mic0");
        assert_eq!(first.packet().samples, [7; SAMPLES]);
        assert_eq!(second.packet().samples, [7; SAMPLES]);
        assert_eq!(next_call(&calls), "start");
        drop(first);
        second.packet();
        assert!(calls.try_recv().is_err());
        drop(second);
        assert_eq!(next_call(&calls), "stop");
    }
    let _client = Client::play_udp(handle.address(), "/mic0");
    assert_eq!(next_call(&calls), "start");
    handle.stop();
    assert_eq!(calls.try_recv(), Ok("stop"), "stopped when stop() returns");
}

#[test]
fn a_failing_source_only_ends_its_own_stream() {
    let (stream, calls) = probe(20);
    let (other, input) = Stream::new().audio_input(FORMAT);
    let mut server = RtspServer::new(config());
    server.add("/bad", stream).unwrap();
    server.add("/good", other).unwrap();
    let handle = server.start().unwrap();

    let mut good = Client::play_udp(handle.address(), "/good");
    let mut bad = Client::play_tcp(handle.address(), "/bad");
    assert_eq!(bad.packet().samples, [7; SAMPLES]);
    assert!(bad.is_closed());
    assert_eq!(next_call(&calls), "start");
    assert_eq!(next_call(&calls), "stop");
    input.write(&[1; SAMPLES]);
    assert_eq!(good.packet().samples[0], 1);

    // The next client starts the source again.
    let mut again = Client::play_tcp(handle.address(), "/bad");
    assert_eq!(again.packet().samples, [7; SAMPLES]);
    assert_eq!(next_call(&calls), "start");
    handle.stop();
}

/// Delivers as fast as it is asked and ends after a few packets.
struct Hurry {
    left: u32,
    endless: bool,
}

impl AudioSource for Hurry {
    fn format(&self) -> AudioFormat {
        FORMAT
    }
    fn start(&mut self) -> Result<(), SourceError> {
        self.left = 5;
        Ok(())
    }
    fn read(&mut self, pcm: &mut [i16]) -> Result<usize, SourceError> {
        if !self.endless {
            self.left = self.left.checked_sub(1).ok_or(SourceError::Ended)?;
        }
        pcm.fill(3);
        Ok(pcm.len())
    }
}

#[test]
fn a_source_that_never_waits_does_not_stop_the_others() {
    let (other, input) = Stream::new().audio_input(FORMAT);
    let mut server = RtspServer::new(config());
    let source = Hurry {
        left: 0,
        endless: true,
    };
    let fast = Stream::new().source_stack_size(64 * 1024).audio(source);
    server.add("/fast", fast).unwrap();
    server.add("/good", other).unwrap();
    let handle = server.start().unwrap();
    let _fast = Client::play_udp(handle.address(), "/fast");
    let mut good = Client::play_udp(handle.address(), "/good");
    for n in 0..100 {
        input.write(&[n; SAMPLES]);
        assert_eq!(good.packet().samples[0], n);
    }
    assert!(good.request("GET_PARAMETER", "").contains("200 OK"));
    handle.stop();
}

#[test]
fn a_stream_that_ends_arrives_completely_and_can_be_played_again() {
    let mut server = RtspServer::new(ServerConfig {
        max_clients: 10,
        ..config()
    });
    let source = Hurry {
        left: 0,
        endless: false,
    };
    let stream = Stream::new().source_stack_size(64 * 1024).audio(source);
    server.add("/file", stream).unwrap();
    let handle = server.start().unwrap();
    // Every client starts while the previous one is just being disconnected.
    for n in 0..100 {
        let mut client = if n % 2 == 0 {
            Client::play_tcp(handle.address(), "/file")
        } else {
            Client::play_udp(handle.address(), "/file")
        };
        for _ in 0..5 {
            assert_eq!(client.packet().samples, [3; SAMPLES], "client {n}");
        }
        if n % 10 == 0 {
            assert!(client.is_closed());
        }
    }
    handle.stop();
}

#[test]
fn slow_clients_get_the_end_of_a_stream() {
    let (stream, input) = Stream::new().buffer_ms(60_000).audio_input(FORMAT);
    let mut server = RtspServer::new(config());
    server.add("/mic0", stream).unwrap();
    let handle = server.start().unwrap();
    let mut client = Client::play_tcp(handle.address(), "/mic0");
    // More than the system buffers at once, and the client reads slowly.
    for n in 0..6000 {
        input.write(&[n; SAMPLES]);
    }
    drop(input);
    for n in 0..6000 {
        if n % 100 == 0 {
            thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(client.packet().samples[0], n);
    }
    assert!(client.is_closed());
    assert_eq!(dropped(&handle), 0);
    handle.stop();
}

struct Panics;

impl AudioSource for Panics {
    fn format(&self) -> AudioFormat {
        FORMAT
    }
    fn read(&mut self, _: &mut [i16]) -> Result<usize, SourceError> {
        panic!("expected by the test");
    }
}

#[test]
fn a_panicking_source_only_ends_its_own_stream() {
    let (other, input) = Stream::new().audio_input(FORMAT);
    let mut server = RtspServer::new(config());
    let bad = Stream::new().source_stack_size(256 * 1024).audio(Panics);
    server.add("/bad", bad).unwrap();
    server.add("/good", other).unwrap();
    let handle = server.start().unwrap();
    for _ in 0..2 {
        assert!(Client::play_tcp(handle.address(), "/bad").is_closed());
    }
    let mut good = Client::play_udp(handle.address(), "/good");
    input.write(&[1; SAMPLES]);
    assert_eq!(good.packet().samples[0], 1);
    handle.stop();
}

#[test]
fn dropping_the_input_disconnects_its_clients() {
    let (handle, input) = server(config());
    let mut client = Client::play_udp(handle.address(), "/mic0");
    input.write(&[9; SAMPLES]);
    drop(input);
    assert_eq!(client.packet().samples[0], 9, "the last packet arrives");
    assert!(client.is_closed());
    handle.stop();
}

#[test]
fn the_password_can_change_at_any_time() {
    let (handle, input) = server(ServerConfig {
        password: Some(Password::new("me", "one")),
        ..config()
    });
    let address = handle.address();
    let is_refused = |path| {
        let response = Client::connect(address, path).request("DESCRIBE", "");
        assert!(response.starts_with("RTSP/1.0 401") || response.starts_with("RTSP/1.0 200"));
        response.starts_with("RTSP/1.0 401")
    };
    assert!(is_refused("/mic0"));
    assert!(is_refused("me:two@/mic0"));
    let mut client = Client::play_udp(address, "me:one@/mic0");
    input.write(&[1; SAMPLES]);
    assert_eq!(client.packet().samples[0], 1);

    // The same password again changes nothing.
    handle.set_password(Some(Password::new("me", "one")));
    assert!(client.request("GET_PARAMETER", "").contains("200 OK"));

    let stored = Password::new("me", "two").hash();
    handle.set_password(Some(Password::from_hash(stored)));
    assert!(client.is_closed(), "has to log in again");
    assert!(is_refused("me:one@/mic0"));
    let mut client = Client::play_tcp(address, "me:two@/mic0");
    input.write(&[2; SAMPLES]);
    assert_eq!(client.packet().samples[0], 2);

    handle.set_password(None);
    assert!(client.is_closed());
    assert!(!is_refused("/mic0"));
    handle.stop();
}

#[test]
fn stop_disconnects_clients_and_frees_the_port() {
    let (handle, input) = server(config());
    let mut client = Client::play_tcp(handle.address(), "/mic0");
    let address = handle.address();
    let clone = handle.clone();
    handle.stop();
    clone.stop(); // harmless
    assert!(client.is_closed());
    assert!(TcpStream::connect(address).is_err());
    assert!(!input.is_playing());
    input.write(&[0; SAMPLES]);

    let (handle, _input) = server(ServerConfig {
        address,
        ..config()
    });
    Client::play_tcp(handle.address(), "/mic0");
    handle.stop();
}

#[test]
fn run_uses_the_calling_thread() {
    let (stream, _input) = Stream::new().audio_input(FORMAT);
    let mut server = RtspServer::new(config());
    server.add("/mic0", stream).unwrap();
    let (sender, receiver) = mpsc::channel();
    let thread = thread::spawn(move || server.run(|handle| sender.send(handle).unwrap()));
    let handle = receiver.recv().unwrap();
    Client::play_tcp(handle.address(), "/mic0");
    assert!(!thread.is_finished());
    handle.stop();
    thread.join().unwrap().unwrap();
}

#[test]
fn write_can_be_called_at_any_time() {
    let (stream, input) = Stream::new().audio_input(FORMAT);
    input.write(&[1; 5]);
    let mut server = RtspServer::new(config());
    server.add("/mic0", stream).unwrap();
    input.write(&[1; 5]);
    let handle = server.start().unwrap();

    // Another thread writes while clients come and go.
    let done = Arc::new(AtomicBool::new(false));
    let writes = Arc::new(AtomicU32::new(0));
    let writer = thread::spawn({
        let (done, writes) = (Arc::clone(&done), Arc::clone(&writes));
        move || {
            while !done.load(Ordering::Relaxed) {
                input.write(&[4; 777]);
                writes.fetch_add(1, Ordering::Relaxed);
                thread::sleep(Duration::from_millis(1));
            }
        }
    });
    for _ in 0..30 {
        let mut client = Client::play_udp(handle.address(), "/mic0");
        assert_eq!(client.packet().samples, [4; SAMPLES]);
    }
    handle.stop();
    let before = writes.load(Ordering::Relaxed);
    eventually("writes continue without a server", || {
        writes.load(Ordering::Relaxed) > before + 10
    });
    done.store(true, Ordering::Relaxed);
    writer.join().unwrap();
}

#[test]
fn mistakes_are_reported() {
    let mut server = RtspServer::new(config());
    let stream = || Stream::new().audio_input(FORMAT).0;
    assert!(matches!(
        server.add("mic", stream()),
        Err(Error::InvalidPath)
    ));
    server.add("/mic", stream()).unwrap();
    assert!(matches!(
        server.add("/mic", stream()),
        Err(Error::DuplicatePath)
    ));
    assert!(matches!(
        server.add("/x", Stream::new()),
        Err(Error::NoMedia)
    ));
    assert!(matches!(
        server.add("/x", stream().packet_ms(0)),
        Err(Error::InvalidConfig("packet_ms"))
    ));
    for (sample_rate, channels) in [(0, 1), (8_000, 0)] {
        let format = AudioFormat {
            sample_rate,
            channels,
        };
        let stream = Stream::new().audio_input(format).0;
        assert!(matches!(
            server.add("/x", stream),
            Err(Error::InvalidFormat)
        ));
    }

    let start = |config| RtspServer::new(config).start().map(|_| ());
    let bad = ServerConfig {
        max_clients: 0,
        ..config()
    };
    assert!(matches!(
        start(bad),
        Err(Error::InvalidConfig("max_clients"))
    ));
    let bad = ServerConfig {
        session_timeout: Duration::from_millis(999),
        ..config()
    };
    assert!(matches!(
        start(bad),
        Err(Error::InvalidConfig("session_timeout"))
    ));
    let used = TcpListener::bind("127.0.0.1:0").unwrap();
    let bad = ServerConfig {
        address: used.local_addr().unwrap(),
        ..config()
    };
    assert!(matches!(start(bad), Err(Error::Io(_))));
}

#[test]
fn a_fixed_udp_port_is_used() {
    // Any free pair will do. It may be taken in between, so try a few times.
    for _ in 0..20 {
        let probe = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port() & !1;
        drop(probe);
        let (stream, _input) = Stream::new().audio_input(FORMAT);
        let mut server = RtspServer::new(ServerConfig {
            udp_port: port,
            ..config()
        });
        server.add("/mic0", stream).unwrap();
        let Ok(handle) = server.start() else { continue };
        let mut client = Client::connect(handle.address(), "/mic0");
        let response = client.request(
            "SETUP",
            "Transport: RTP/AVP;unicast;client_port=9000-9001\r\n",
        );
        let expected = format!("server_port={}-{}\r\n", port, port + 1);
        assert!(response.contains(&expected), "{response}");
        handle.stop();
        return;
    }
    panic!("no free ports");
}
