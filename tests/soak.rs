//! Endurance test. It sends 24 hours of audio as fast as the clients can take
//! it, while other clients come, go and misbehave:
//! `SOAK_HOURS=24 cargo test --release --test soak`
//!
//! With `SOAK_REAL_TIME=1` the audio is sent at its normal speed, so that 24
//! hours really take 24 hours. Without `SOAK_HOURS` nothing happens.
//!
//! This is a plain program without the test framework, because that uses heap
//! while the test runs.

mod common;
#[path = "common/heap.rs"]
mod heap;

use std::io::Write;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use common::*;
use heap::{uncounted, BYTES, COUNT};
use rtsp_server::ServerConfig;

const PACKETS_PER_HOUR: f64 = 360_000.0;

/// Checks that packets arrive complete and in order.
struct Checked {
    client: Client,
    next: Option<(u16, u32)>,
}

impl Checked {
    fn new(client: Client) -> Self {
        Self { client, next: None }
    }

    fn check(&mut self, expected: i16) {
        let packet = self.client.packet();
        let (sequence, timestamp) = *self.next.get_or_insert((packet.sequence, packet.timestamp));
        assert_eq!((packet.sequence, packet.timestamp), (sequence, timestamp));
        assert!(packet.samples.iter().all(|&sample| sample == expected));
        self.next = Some((
            sequence.wrapping_add(1),
            timestamp.wrapping_add(SAMPLES as u32),
        ));
    }
}

/// Other clients: some play for a moment, some send garbage, some just leave.
fn disturb(address: SocketAddr, done: &AtomicBool, visits: &AtomicU32) {
    while !done.load(Ordering::Relaxed) {
        let visit = visits.fetch_add(1, Ordering::Relaxed);
        match visit % 4 {
            0 => drop(Client::play_udp(address, "/mic0")),
            1 => drop(Client::play_tcp(address, "/mic0")),
            2 => {
                let mut client = Client::connect(address, "/mic0");
                let _ = client.socket.write_all(&[0x81; 2000]);
            }
            _ => {
                let mut client = Client::play_tcp(address, "/mic0");
                client.request("TEARDOWN", "");
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// Ends `disturb` even if a check fails.
struct SetOnDrop<'a>(&'a AtomicBool);

impl Drop for SetOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Memory of the process in KB, if the system tells.
fn resident() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|line| line.starts_with("VmRSS:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

fn main() {
    let Ok(hours) = std::env::var("SOAK_HOURS") else {
        println!("skipped, SOAK_HOURS is not set");
        return;
    };
    let hours: f64 = hours.parse().unwrap();
    let real_time = std::env::var("SOAK_REAL_TIME").is_ok_and(|value| value == "1");
    let packets = (hours * PACKETS_PER_HOUR) as u64;

    let (handle, input) = server(ServerConfig {
        max_clients: 4,
        ..config()
    });
    let address = handle.address();
    let (done, visits) = (AtomicBool::new(false), AtomicU32::new(0));
    uncounted(|| {
        thread::scope(|scope| {
            let finish = SetOnDrop(&done);
            let mut udp = Checked::new(Client::play_udp(address, "/mic0"));
            let mut tcp = Checked::new(Client::play_tcp(address, "/mic0"));
            let mut before = (0, 0);
            let (start, mut last_rtcp) = (Instant::now(), Instant::now());
            let mut disturber = None;
            for n in 0..packets {
                if n == 1_000 {
                    // From here on, nothing may change any more.
                    before = (COUNT.load(Ordering::Relaxed), BYTES.load(Ordering::Relaxed));
                    println!("start: {:?} KB resident", resident());
                    disturber = Some(scope.spawn(|| {
                        uncounted(|| disturb(address, &done, &visits));
                    }));
                }
                if real_time {
                    let due = start + Duration::from_millis(10 * n);
                    thread::sleep(due.saturating_duration_since(Instant::now()));
                }
                let value = n as i16;
                input.write(&[value; SAMPLES]);
                udp.check(value);
                tcp.check(value);
                if last_rtcp.elapsed() > Duration::from_secs(5) {
                    last_rtcp = Instant::now();
                    udp.client.send_rtcp();
                    tcp.client.send_rtcp();
                }
                if n % (packets / 10).max(1) == 0 {
                    println!(
                        "{:.1} hours of audio after {:.0?}, {} visits, {:?} KB resident",
                        n as f64 / PACKETS_PER_HOUR,
                        start.elapsed(),
                        visits.load(Ordering::Relaxed),
                        resident()
                    );
                }
            }
            drop(finish);
            if let Some(disturber) = disturber {
                disturber.join().unwrap();
            }
            let after = (COUNT.load(Ordering::Relaxed), BYTES.load(Ordering::Relaxed));
            println!(
                "{packets} packets to two clients in {:.0?}, {} other visits",
                start.elapsed(),
                visits.load(Ordering::Relaxed)
            );
            assert_eq!(after.0, before.0, "heap allocations");
            // The thread of `disturb` frees a little of its own.
            assert!(after.1 <= before.1, "{} to {} bytes", before.1, after.1);
        });
    });
    handle.stop();
    println!("passed");
}
