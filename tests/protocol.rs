//! Drives the RTSP protocol through its public surface, without a network.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use rtsp_server::protocol::{
    parse, Connection, Context, Event, Message, ParseError, StreamInfo, Transport, MAX_REQUEST_LEN,
    MAX_RESPONSE_LEN, MAX_URI_LEN,
};
use rtsp_server::{AudioFormat, Password};

const SESSION: u64 = 0x00ab_cdef_0123_4567;
const NONCE: u64 = 0x0123_4567_89ab_cdef;
const SESSION_TEXT: &str = "00abcdef01234567";
const UDP: &str = "Transport: RTP/AVP;unicast;client_port=5000-5001\r\n";

fn streams() -> Vec<StreamInfo> {
    let stream = |path: &str, sample_rate, channels| StreamInfo {
        path: path.into(),
        format: AudioFormat {
            sample_rate,
            channels,
        },
        payload_type: 96,
        packet_ms: 10,
    };
    vec![stream("/mic0", 48_000, 1), stream("/line/in", 44_100, 2)]
}

struct Client {
    streams: Vec<StreamInfo>,
    connection: Connection,
    server: IpAddr,
    udp_ports: Option<(u16, u16)>,
    password: Option<Password>,
}

impl Client {
    fn new() -> Self {
        Self {
            streams: streams(),
            connection: Connection::new(SESSION, NONCE),
            server: Ipv4Addr::new(192, 0, 2, 1).into(),
            udp_ports: Some((6970, 6971)),
            password: None,
        }
    }

    fn raw(&mut self, input: &str) -> (String, Event) {
        let mut out = [0; MAX_RESPONSE_LEN];
        let context = Context {
            streams: &self.streams,
            server: self.server,
            udp_ports: self.udp_ports,
            timeout_secs: 60,
            password: self.password.as_ref(),
        };
        let reply = match parse(input.as_bytes()) {
            Ok(Some(parsed)) => match parsed.message {
                Message::Request(request) => self.connection.handle(&request, &context, &mut out),
                other => panic!("unexpected {other:?}"),
            },
            Ok(None) => panic!("incomplete request {input:?}"),
            Err(error) => Connection::reject(error, &mut out),
        };
        let text = String::from_utf8(out[..reply.len].to_vec()).unwrap();
        (text, reply.event)
    }

    /// Sends a request with CSeq 7 and checks that the response repeats it.
    fn send(&mut self, method: &str, target: &str, headers: &str) -> (String, Event) {
        let (text, event) = self.raw(&format!(
            "{method} rtsp://192.0.2.1:8554{target} RTSP/1.0\r\nCSeq: 7\r\n{headers}\r\n"
        ));
        assert!(text.contains("\r\nCSeq: 7\r\n"), "{text}");
        (text, event)
    }

    fn in_session(&mut self, method: &str) -> (String, Event) {
        self.send(method, "/mic0", &format!("Session: {SESSION_TEXT}\r\n"))
    }

    fn playing() -> Self {
        let mut client = Self::new();
        assert_status(&client.send("SETUP", "/mic0/trackID=0", UDP).0, "200 OK");
        assert_status(&client.in_session("PLAY").0, "200 OK");
        client
    }
}

#[track_caller]
fn assert_status(response: &str, status: &str) {
    assert!(
        response.starts_with(&format!("RTSP/1.0 {status}\r\n")),
        "expected {status}, got {response}"
    );
}

#[test]
fn a_client_can_play_over_udp() {
    let mut client = Client::new();

    let (text, event) = client.raw("OPTIONS * RTSP/1.0\r\nCSeq: 1\r\n\r\n");
    assert_status(&text, "200 OK");
    assert!(
        text.contains("\r\nPublic: OPTIONS, DESCRIBE, SETUP, PLAY, TEARDOWN, GET_PARAMETER\r\n")
    );
    assert_eq!(event, Event::None);

    let (text, event) = client.send("SETUP", "/mic0/trackID=0", UDP);
    assert_status(&text, "200 OK");
    assert!(text.contains(
        "\r\nTransport: RTP/AVP;unicast;client_port=5000-5001;server_port=6970-6971\r\n"
    ));
    assert!(text.contains("\r\nSession: 00abcdef01234567;timeout=60\r\n"));
    assert_eq!(event, Event::None);

    let (text, event) = client.in_session("PLAY");
    assert_status(&text, "200 OK");
    let transport = Transport::Udp {
        rtp: 5000,
        rtcp: 5001,
    };
    assert_eq!(
        event,
        Event::Play {
            stream: 0,
            transport
        }
    );

    assert_status(&client.in_session("GET_PARAMETER").0, "200 OK");
    let (text, event) = client.in_session("TEARDOWN");
    assert_status(&text, "200 OK");
    assert_eq!(event, Event::Stop);
}

#[test]
fn a_client_can_play_over_tcp() {
    let mut client = Client::new();
    client.udp_ports = None;
    let (text, _) = client.send("SETUP", "/line/in/trackID=0", UDP);
    assert_status(&text, "461 Unsupported Transport");

    let header = "Transport: RTP/AVP/TCP;unicast;interleaved=2-3\r\n";
    let (text, _) = client.send("SETUP", "/line/in/trackID=0", header);
    assert!(text.contains("\r\nTransport: RTP/AVP/TCP;unicast;interleaved=2-3\r\n"));
    assert_eq!(
        client.in_session("PLAY").1,
        Event::Play {
            stream: 1,
            transport: Transport::Tcp { rtp: 2, rtcp: 3 }
        }
    );
}

#[test]
fn describe_returns_the_stream_description() {
    let (text, _) = Client::new().send("DESCRIBE", "/line/in/?x=1", "Accept: application/sdp\r\n");
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    assert_status(head, "200 OK");
    assert!(head.contains("\r\nContent-Base: rtsp://192.0.2.1:8554/line/in/\r\n"));
    assert!(head.contains("\r\nContent-Type: application/sdp\r\n"));
    assert!(head.ends_with(&format!("\r\nContent-Length: {}", body.len())));
    assert_eq!(
        body,
        "v=0\r\no=- 0 0 IN IP4 192.0.2.1\r\ns=Live\r\nc=IN IP4 0.0.0.0\r\nt=0 0\r\n\
         a=control:*\r\nm=audio 0 RTP/AVP 96\r\na=rtpmap:96 L16/44100/2\r\na=ptime:10\r\n\
         a=control:trackID=0\r\n"
    );
}

#[test]
fn describe_supports_ipv6() {
    let mut client = Client::new();
    client.server = Ipv6Addr::LOCALHOST.into();
    let (text, _) = client.send("DESCRIBE", "/mic0", "");
    assert!(text.contains("\r\no=- 0 0 IN IP6 ::1\r\n"));
    assert!(text.contains("\r\nc=IN IP6 ::\r\n"));
}

#[test]
fn unknown_streams_are_not_found() {
    for target in [
        "",
        "/",
        "/mic",
        "/mic00",
        "/MIC0",
        "/mic0/other",
        "/mic0trackID=0",
    ] {
        for method in ["DESCRIBE", "SETUP"] {
            let (text, _) = Client::new().send(method, target, UDP);
            assert_status(&text, "404 Not Found");
        }
    }
}

#[test]
fn the_session_id_is_required() {
    let mut client = Client::new();
    assert_status(&client.in_session("PLAY").0, "454 Session Not Found");

    let mut client = Client::playing();
    for method in ["PLAY", "TEARDOWN"] {
        assert_status(&client.send(method, "/mic0", "").0, "454 Session Not Found");
    }
    for wrong in [
        "",
        "0",
        "abcdef01234567",
        "+0abcdef01234567",
        "00abcdef01234568",
    ] {
        let header = format!("Session: {wrong}\r\n");
        let (text, event) = client.send("TEARDOWN", "/mic0", &header);
        assert_status(&text, "454 Session Not Found");
        assert_eq!(event, Event::None);
    }
    assert_eq!(client.in_session("TEARDOWN").1, Event::Stop);
}

#[test]
fn states_are_enforced() {
    let mut client = Client::playing();
    let (text, event) = client.send("SETUP", "/mic0/trackID=0", UDP);
    assert_status(&text, "455 Method Not Valid in This State");
    assert_eq!(event, Event::None);

    let (text, event) = client.in_session("PLAY");
    assert_status(&text, "200 OK");
    assert_eq!(event, Event::None, "a second PLAY must not start again");

    assert_eq!(client.in_session("TEARDOWN").1, Event::Stop);
    assert_status(&client.in_session("PLAY").0, "454 Session Not Found");
    assert_status(&client.send("SETUP", "/mic0", UDP).0, "200 OK");
    let (text, event) = client.in_session("TEARDOWN");
    assert_status(&text, "200 OK");
    assert_eq!(event, Event::None, "nothing was playing");
}

#[test]
fn setup_can_be_repeated_before_play() {
    let mut client = Client::new();
    assert_status(&client.send("SETUP", "/mic0/trackID=0", UDP).0, "200 OK");
    let header = "Transport: RTP/AVP/TCP;interleaved=0-1\r\n";
    assert_status(&client.send("SETUP", "/mic0/trackID=0", header).0, "200 OK");
    assert_eq!(
        client.in_session("PLAY").1,
        Event::Play {
            stream: 0,
            transport: Transport::Tcp { rtp: 0, rtcp: 1 }
        }
    );
}

#[test]
fn a_session_has_only_one_stream() {
    let mut client = Client::new();
    assert_status(&client.send("SETUP", "/mic0/trackID=0", UDP).0, "200 OK");
    let (text, _) = client.send("SETUP", "/line/in/trackID=0", UDP);
    assert_status(&text, "455 Method Not Valid in This State");
    assert!(matches!(
        client.in_session("PLAY").1,
        Event::Play { stream: 0, .. }
    ));
}

#[test]
fn unsupported_requests_get_the_right_status() {
    let mut client = Client::new();
    for method in ["PAUSE", "RECORD", "ANNOUNCE", "options"] {
        let (text, _) = client.send(method, "/mic0", "");
        assert_status(&text, "501 Not Implemented");
        assert!(text.contains("\r\nPublic: OPTIONS"));
    }
    let (text, _) = client.send("SETUP", "/mic0", "");
    assert_status(&text, "461 Unsupported Transport");
    let (text, _) = client.send("OPTIONS", "/mic0", "Require: something\r\n");
    assert_status(&text, "551 Option Not Supported");
    assert!(text.contains("\r\nUnsupported: something\r\n"));
    let (text, _) = client.raw("OPTIONS * RTSP/2.0\r\nCSeq: 1\r\n\r\n");
    assert_status(&text, "505 RTSP Version Not Supported");
    let (text, _) = client.send("DESCRIBE", &"/a".repeat(MAX_URI_LEN / 2), "");
    assert_status(&text, "414 Request-URI Too Large");
}

fn md5(text: &str) -> String {
    use md5::Digest;
    md5::Md5::digest(text)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Logs in like a player, with a hash computed independently of the server.
fn login(password: &str, nonce: &str, method: &str) -> String {
    let secret = md5(&format!("me:RTSP server:{password}"));
    let request = md5(&format!("{method}:rtsp://h/mic0"));
    let response = md5(&format!("{secret}:{nonce}:{request}"));
    format!(
        "Authorization: Digest username=\"me\", realm=\"RTSP server\", \
         nonce=\"{nonce}\", uri=\"rtsp://h/mic0\", response=\"{response}\"\r\n"
    )
}

#[test]
fn a_password_protects_everything_but_options() {
    const NONCE: &str = "0123456789abcdef";
    let protected = || {
        let mut client = Client::new();
        client.password = Some(Password::new("me", "secret"));
        client
    };
    let mut client = protected();
    let challenge = "\r\nWWW-Authenticate: Digest realm=\"RTSP server\", \
                     nonce=\"0123456789abcdef\"\r\n";

    assert_status(&client.send("OPTIONS", "/mic0", "").0, "200 OK");
    for method in [
        "DESCRIBE",
        "SETUP",
        "PLAY",
        "TEARDOWN",
        "GET_PARAMETER",
        "PAUSE",
    ] {
        for target in ["/mic0", "/unknown"] {
            let basic = "Authorization: Basic bWU6c2VjcmV0\r\n".to_string();
            let wrong = login("Secret", NONCE, method);
            let other_method = login("secret", NONCE, "OPTIONS");
            for headers in [String::new(), basic, wrong, other_method] {
                let (text, event) = protected().send(method, target, &headers);
                assert_status(&text, "401 Unauthorized");
                assert!(text.contains(challenge), "{text}");
                assert_eq!(event, Event::None);
            }
        }
    }

    // Right password, but a nonce from another connection.
    let old = login("secret", "ffffffffffffffff", "DESCRIBE");
    let (text, _) = client.send("DESCRIBE", "/mic0", &old);
    assert_status(&text, "401 Unauthorized");
    assert!(text.contains(", stale=true\r\n"));

    let mut request = |method, headers: &str| {
        let headers = login("secret", NONCE, method) + headers;
        client.send(method, "/mic0", &headers)
    };
    assert_status(&request("DESCRIBE", "").0, "200 OK");
    assert_status(&request("PAUSE", "").0, "501 Not Implemented");
    assert_status(&request("SETUP", UDP).0, "200 OK");
    let session = format!("Session: {SESSION_TEXT}\r\n");
    let (text, event) = request("PLAY", &session);
    assert_status(&text, "200 OK");
    assert!(matches!(event, Event::Play { stream: 0, .. }));

    // The session id alone is not enough, and a login does not replace it.
    let (text, event) = client.send("TEARDOWN", "/mic0", &session);
    assert_status(&text, "401 Unauthorized");
    assert_eq!(event, Event::None);
    let (text, _) = client.send("TEARDOWN", "/mic0", &login("secret", NONCE, "TEARDOWN"));
    assert_status(&text, "454 Session Not Found");
}

#[test]
fn guessing_passwords_closes_the_connection() {
    let mut client = Client::new();
    client.password = Some(Password::new("me", "secret"));
    let mut guess = |password| {
        let header = login(password, "0123456789abcdef", "DESCRIBE");
        let (text, event) = client.send("DESCRIBE", "/mic0", &header);
        (text.starts_with("RTSP/1.0 200"), event)
    };
    for _ in 0..4 {
        assert_eq!(guess("wrong"), (false, Event::None));
    }
    assert_eq!(guess("secret"), (true, Event::None));
    for _ in 0..4 {
        assert_eq!(guess("wrong"), (false, Event::None));
    }
    assert_eq!(guess("wrong"), (false, Event::Close));
}

#[test]
fn unreadable_input_closes_the_connection() {
    let (text, event) = Client::new().raw("nonsense\r\n\r\n");
    assert_status(&text, "400 Bad Request");
    assert_eq!(event, Event::Close);
    let (text, event) = Client::new().raw(&"x".repeat(MAX_REQUEST_LEN));
    assert_status(&text, "413 Request Entity Too Large");
    assert_eq!(event, Event::Close);
}

#[test]
fn the_largest_response_fits() {
    let mut client = Client::new();
    client.server = "2001:db8:1111:2222:3333:4444:5555:6666".parse().unwrap();
    let prefix = "rtsp://h";
    let path = format!("/{}", "p".repeat(MAX_URI_LEN - prefix.len() - 1));
    client.streams = vec![StreamInfo {
        path: path.as_str().into(),
        format: AudioFormat {
            sample_rate: u32::MAX,
            channels: u8::MAX,
        },
        payload_type: 127,
        packet_ms: u8::MAX,
    }];
    let (text, _) = client.raw(&format!(
        "DESCRIBE {prefix}{path} RTSP/1.0\r\nCSeq: {}\r\n\r\n",
        u32::MAX
    ));
    assert_status(&text, "200 OK");
}

#[test]
fn a_full_buffer_never_leaves_half_a_response() {
    let input = format!("SETUP /mic0 RTSP/1.0\r\nCSeq: 1\r\n{UDP}\r\n");
    let Message::Request(request) = parse(input.as_bytes()).unwrap().unwrap().message else {
        unreachable!()
    };
    let streams = streams();
    let context = Context {
        streams: &streams,
        server: Ipv4Addr::LOCALHOST.into(),
        udp_ports: Some((1, 2)),
        timeout_secs: 60,
        password: None,
    };
    for size in 0..MAX_RESPONSE_LEN {
        let mut connection = Connection::new(SESSION, NONCE);
        let mut out = vec![0; size];
        let reply = connection.handle(&request, &context, &mut out);
        let text = std::str::from_utf8(&out[..reply.len]).unwrap();
        assert!(text.is_empty() || text.ends_with("\r\n\r\n"));
        assert_eq!(text.is_empty(), reply.event == Event::Close);
    }
}

/// Small deterministic generator, so that a failure can be repeated.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }
}

#[test]
fn corrupted_requests_never_cause_a_panic() {
    let session = format!("Session: {SESSION_TEXT}\r\n");
    let valid = [
        "OPTIONS * RTSP/1.0\r\nCSeq: 1\r\n\r\n".to_string(),
        "DESCRIBE rtsp://h/mic0 RTSP/1.0\r\nCSeq: 2\r\n\r\n".to_string(),
        format!("SETUP rtsp://h/mic0/trackID=0 RTSP/1.0\r\nCSeq: 3\r\n{UDP}\r\n"),
        "SETUP /mic0 RTSP/1.0\r\nCSeq: 3\r\nTransport: RTP/AVP/TCP;interleaved=0-1\r\n\r\n".into(),
        format!("PLAY rtsp://h/mic0 RTSP/1.0\r\nCSeq: 4\r\n{session}\r\n"),
        format!("GET_PARAMETER / RTSP/1.0\r\nCSeq: 5\r\nContent-Length: 2\r\n{session}\r\nab"),
        format!("TEARDOWN rtsp://h/mic0 RTSP/1.0\r\nCSeq: 6\r\n{session}\r\n"),
        "$\x01\x00\x04abcd".to_string(),
        format!(
            "PLAY rtsp://h/mic0 RTSP/1.0\r\nCSeq: 4\r\n{session}{}\r\n",
            login("secret", "0123456789abcdef", "PLAY")
        ),
    ];
    let interesting = b"\r\n\0 :;,=-/$\xff9A";
    let password = Password::new("me", "secret");
    let streams = streams();
    let context = Context {
        streams: &streams,
        server: Ipv4Addr::LOCALHOST.into(),
        udp_ports: Some((1, 2)),
        timeout_secs: 60,
        password: Some(&password),
    };
    let mut random = Random(0x5eed);
    let mut connection = Connection::new(SESSION, NONCE);
    let (mut answered, mut refused) = (0, 0);

    for _ in 0..200_000 {
        let mut input = valid[random.below(valid.len())].clone().into_bytes();
        for _ in 0..random.below(5) {
            let at = random.below(input.len());
            match random.below(4) {
                0 => input[at] = interesting[random.below(interesting.len())],
                1 => input[at] ^= 1 << random.below(8),
                2 => {
                    input.remove(at);
                }
                _ => input.insert(at, interesting[random.below(interesting.len())]),
            }
        }
        let mut out = [0; MAX_RESPONSE_LEN];
        let reply = match parse(&input) {
            Ok(None) => continue,
            Ok(Some(parsed)) => {
                assert!(parsed.consumed > 0 && parsed.consumed <= input.len());
                match parsed.message {
                    Message::Interleaved { .. } => continue,
                    Message::Request(request) => {
                        answered += 1;
                        connection.handle(&request, &context, &mut out)
                    }
                }
            }
            Err(ParseError::Malformed | ParseError::TooLarge) => {
                refused += 1;
                Connection::reject(ParseError::Malformed, &mut out)
            }
        };
        let text = std::str::from_utf8(&out[..reply.len]).unwrap();
        assert!(text.starts_with("RTSP/1.0 "), "{text}");
        assert!(text.contains("\r\n\r\n"));
    }
    assert!(
        answered > 50_000 && refused > 10_000,
        "{answered}, {refused}"
    );
}
