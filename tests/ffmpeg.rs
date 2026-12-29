//! Plays the server with ffmpeg, which must be installed:
//! `cargo test --test ffmpeg -- --ignored`

mod common;

use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use common::*;
use rtsp_server::{Password, ServerConfig};

const SECONDS: usize = 3;
/// Every sample is higher than the previous one by this amount, so lost,
/// repeated or damaged audio is visible in every single sample.
const STEP: i16 = 7;

fn protected() -> ServerConfig {
    ServerConfig {
        password: Some(Password::new("me", "p@ss word")),
        ..config()
    }
}

fn play(transport: &str, config: ServerConfig) {
    let login = config.password.map_or("", |_| "me:p%40ss%20word@");
    let (handle, input) = server(config);
    let url = format!("rtsp://{login}{}/mic0", handle.address());
    let done = AtomicBool::new(false);
    let output = thread::scope(|scope| {
        scope.spawn(|| {
            let (mut value, mut next) = (0i16, Instant::now());
            while !done.load(Ordering::Relaxed) {
                let pcm: [i16; SAMPLES] = std::array::from_fn(|_| {
                    value = value.wrapping_add(STEP);
                    value
                });
                input.write(&pcm);
                next += Duration::from_millis(10);
                thread::sleep(next.saturating_duration_since(Instant::now()));
            }
        });
        let output = Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-loglevel",
                "warning",
                "-rtsp_transport",
                transport,
            ])
            .args(["-timeout", "10000000", "-i", &url])
            .args(["-t", &SECONDS.to_string(), "-f", "s16le", "-"])
            .output();
        done.store(true, Ordering::Relaxed);
        output.expect("ffmpeg must be installed")
    });
    handle.stop();

    let log = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{log}");
    let samples: Vec<i16> = output
        .stdout
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]))
        .collect();
    let expected = SECONDS * FORMAT.sample_rate as usize;
    assert!(
        samples.len().abs_diff(expected) <= SAMPLES,
        "{} samples\n{log}",
        samples.len()
    );
    let jumps = samples
        .windows(2)
        .filter(|pair| pair[1] != pair[0].wrapping_add(STEP))
        .count();
    assert_eq!(jumps, 0, "gaps in the audio\n{log}");
}

#[test]
#[ignore = "needs ffmpeg"]
fn ffmpeg_plays_over_udp() {
    play("udp", config());
}

#[test]
#[ignore = "needs ffmpeg"]
fn ffmpeg_plays_over_tcp() {
    play("tcp", config());
}

#[test]
#[ignore = "needs ffmpeg"]
fn ffmpeg_logs_in_over_udp() {
    play("udp", protected());
}

#[test]
#[ignore = "needs ffmpeg"]
fn ffmpeg_logs_in_over_tcp() {
    play("tcp", protected());
}

#[test]
#[ignore = "needs ffmpeg"]
fn ffmpeg_is_refused_without_the_password() {
    let (handle, _input) = server(protected());
    for login in ["", "me:wrong@"] {
        let output = Command::new("ffmpeg")
            .args(["-nostdin", "-loglevel", "error", "-i"])
            .arg(format!("rtsp://{login}{}/mic0", handle.address()))
            .args(["-t", "1", "-f", "null", "-"])
            .output()
            .expect("ffmpeg must be installed");
        let log = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success() && log.contains("401"), "{log}");
    }
    handle.stop();
}
