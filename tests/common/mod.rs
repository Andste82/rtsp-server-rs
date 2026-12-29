//! A small RTSP client and sources for tests.
#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::thread;
use std::time::{Duration, Instant};

use rtsp_server::{AudioFormat, AudioInput, RtspServer, ServerConfig, ServerHandle, Stream};

pub const FORMAT: AudioFormat = AudioFormat {
    sample_rate: 48_000,
    channels: 1,
};
/// Samples per packet with the default settings.
pub const SAMPLES: usize = 480;
pub const PACKET: usize = 12 + SAMPLES * 2;

pub fn config() -> ServerConfig {
    ServerConfig {
        address: "127.0.0.1:0".parse().unwrap(),
        // Test builds are not optimized and need more stack.
        stack_size: 64 * 1024,
        ..Default::default()
    }
}

/// A server with one stream at `/mic0`.
pub fn server(config: ServerConfig) -> (ServerHandle, AudioInput) {
    let (stream, input) = Stream::new().audio_input(FORMAT);
    let mut server = RtspServer::new(config);
    server.add("/mic0", stream).unwrap();
    (server.start().unwrap(), input)
}

fn md5(text: &str) -> String {
    use md5::Digest;
    md5::Md5::digest(text)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Waits up to five seconds for a condition.
#[track_caller]
pub fn eventually(what: &str, mut condition: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !condition() {
        assert!(Instant::now() < end, "timed out: {what}");
        thread::sleep(Duration::from_millis(2));
    }
}

pub struct Client {
    pub socket: TcpStream,
    udp: Option<(UdpSocket, UdpSocket)>,
    path: String,
    /// `user` and `password`, if the path was `user:password@/path`.
    login: Option<(String, String)>,
    nonce: String,
    session: String,
    cseq: u32,
    /// Latest RTCP packet that arrived on the RTSP connection.
    last_report: Option<Vec<u8>>,
}

/// The parts of an RTP packet that tests look at.
#[derive(Debug, PartialEq)]
pub struct Packet {
    pub sequence: u16,
    pub timestamp: u32,
    pub ssrc: u32,
    pub samples: Vec<i16>,
}

impl Packet {
    pub fn parse(data: &[u8]) -> Self {
        assert_eq!(data[0], 0x80);
        assert_eq!(data[1], 96);
        Self {
            sequence: u16::from_be_bytes([data[2], data[3]]),
            timestamp: u32::from_be_bytes(data[4..8].try_into().unwrap()),
            ssrc: u32::from_be_bytes(data[8..12].try_into().unwrap()),
            samples: data[12..]
                .chunks_exact(2)
                .map(|b| i16::from_be_bytes([b[0], b[1]]))
                .collect(),
        }
    }
}

impl Client {
    pub fn connect(address: SocketAddr, path: &str) -> Self {
        let socket = TcpStream::connect(address).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let (login, path) = match path.split_once('@') {
            Some((login, path)) => (login.split_once(':'), path),
            None => (None, path),
        };
        Self {
            socket,
            udp: None,
            path: path.into(),
            login: login.map(|(user, password)| (user.into(), password.into())),
            nonce: String::new(),
            session: String::new(),
            cseq: 0,
            last_report: None,
        }
    }

    pub fn play_tcp(address: SocketAddr, path: &str) -> Self {
        let mut client = Self::connect(address, path);
        client.start_tcp();
        client
    }

    pub fn start_tcp(&mut self) {
        self.session.clear();
        self.setup("RTP/AVP/TCP;unicast;interleaved=0-1");
        assert!(self.request("PLAY", "").starts_with("RTSP/1.0 200"));
    }

    pub fn play_udp(address: SocketAddr, path: &str) -> Self {
        let mut client = Self::connect(address, path);
        let ip = client.socket.local_addr().unwrap().ip();
        let bind = || {
            let socket = UdpSocket::bind((ip, 0)).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            socket
        };
        let (rtp, rtcp) = (bind(), bind());
        let port = |socket: &UdpSocket| socket.local_addr().unwrap().port();
        let transport = format!("RTP/AVP;unicast;client_port={}-{}", port(&rtp), port(&rtcp));
        let response = client.setup(&transport);
        let ports = response.split("server_port=").nth(1).unwrap();
        let (_, server_rtcp) = ports.lines().next().unwrap().split_once('-').unwrap();
        rtcp.connect((address.ip(), server_rtcp.parse().unwrap()))
            .unwrap();
        client.udp = Some((rtp, rtcp));
        assert!(client.request("PLAY", "").starts_with("RTSP/1.0 200"));
        client
    }

    fn setup(&mut self, transport: &str) -> String {
        let response = self.request("SETUP", &format!("Transport: {transport}\r\n"));
        assert!(response.starts_with("RTSP/1.0 200"), "{response}");
        let session = response.split("Session: ").nth(1).unwrap();
        self.session = session.split(';').next().unwrap().into();
        response
    }

    pub fn send(&mut self, method: &str, headers: &str) {
        self.cseq += 1;
        let mut text = format!(
            "{method} rtsp://test{} RTSP/1.0\r\nCSeq: {}\r\n{headers}",
            self.path, self.cseq
        );
        if !self.session.is_empty() {
            text += &format!("Session: {}\r\n", self.session);
        }
        if let Some((user, password)) = self.login.as_ref().filter(|_| !self.nonce.is_empty()) {
            let secret = md5(&format!("{user}:RTSP server:{password}"));
            let request = md5(&format!("{method}:rtsp://test{}", self.path));
            let response = md5(&format!("{secret}:{}:{request}", self.nonce));
            text += &format!(
                "Authorization: Digest username=\"{user}\", realm=\"RTSP server\", \
                 nonce=\"{}\", uri=\"rtsp://test{}\", response=\"{response}\"\r\n",
                self.nonce, self.path
            );
        }
        self.socket.write_all((text + "\r\n").as_bytes()).unwrap();
    }

    /// Sends a request and returns the response without its body. Audio that
    /// arrives before the response is skipped.
    pub fn request(&mut self, method: &str, headers: &str) -> String {
        self.send(method, headers);
        let response = self.response();
        assert!(
            response.contains(&format!("\r\nCSeq: {}\r\n", self.cseq)),
            "{response}"
        );
        if let Some((_, nonce)) = response.split_once("nonce=\"") {
            let nonce = nonce.split('"').next().unwrap();
            if self.login.is_some() && nonce != self.nonce {
                self.nonce = nonce.into();
                return self.request(method, headers);
            }
        }
        response
    }

    pub fn response(&mut self) -> String {
        let mut text = Vec::new();
        while !text.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            self.socket.read_exact(&mut byte).unwrap();
            if text.is_empty() && byte == *b"$" {
                self.interleaved_after_dollar();
            } else {
                text.push(byte[0]);
            }
        }
        String::from_utf8(text).unwrap()
    }

    fn interleaved_after_dollar(&mut self) -> (u8, Vec<u8>) {
        let mut head = [0; 3];
        self.socket.read_exact(&mut head).unwrap();
        let mut data = vec![0; u16::from_be_bytes([head[1], head[2]]).into()];
        self.socket.read_exact(&mut data).unwrap();
        (head[0], data)
    }

    pub fn interleaved(&mut self) -> (u8, Vec<u8>) {
        let mut dollar = [0];
        self.socket.read_exact(&mut dollar).unwrap();
        assert_eq!(dollar, *b"$");
        self.interleaved_after_dollar()
    }

    /// The next RTP packet.
    pub fn packet(&mut self) -> Packet {
        if let Some((rtp, _)) = &self.udp {
            let mut data = [0; 2048];
            let len = rtp.recv(&mut data).unwrap();
            return Packet::parse(&data[..len]);
        }
        loop {
            let (channel, data) = self.interleaved();
            if channel == 0 {
                return Packet::parse(&data);
            }
            self.last_report = Some(data);
        }
    }

    /// The next RTCP packet, or over TCP the last one before an audio packet.
    pub fn report(&mut self) -> Vec<u8> {
        if let Some((_, rtcp)) = &self.udp {
            let mut data = vec![0; 2048];
            let len = rtcp.recv(&mut data).unwrap();
            data.truncate(len);
            return data;
        }
        self.last_report.take().expect("no report so far")
    }

    /// An empty receiver report, the usual sign of life.
    pub fn send_rtcp(&mut self) {
        let report = [0x80, 201, 0, 1, 0, 0, 0, 1];
        match &self.udp {
            Some((_, rtcp)) => {
                rtcp.send(&report).unwrap();
            }
            None => {
                self.socket.write_all(b"$\x01\x00\x08").unwrap();
                self.socket.write_all(&report).unwrap();
            }
        }
    }

    /// Whether the server closes the connection within five seconds.
    pub fn is_closed(&mut self) -> bool {
        let mut data = [0; 4096];
        loop {
            match self.socket.read(&mut data) {
                Ok(0) => return true,
                Ok(_) => {}
                Err(error) => {
                    return error.kind() == std::io::ErrorKind::ConnectionReset
                        || error.kind() == std::io::ErrorKind::ConnectionAborted
                }
            }
        }
    }
}
