# rtsp-server-rs

A lean RTSP server library in Rust. It runs on Windows and Linux and is designed to be frugal enough for small embedded devices.

**Status:** version 0.1. The interface may still change. See the [plan](docs/plan.md) for scope, design, memory budget and milestones.

## Goals

- Standalone library that knows nothing about the application or its hardware
- `std` only, no async runtime, no heap allocation while streaming
- Audio first (uncompressed 16-bit PCM), with a design that allows for video later
- RTP over UDP and over the RTSP connection (TCP)
- Any number of streams, with a configurable client limit
- Optional password (Digest). The server is open if no password is set.

## Try it

```sh
cargo run --release --example tone              # test tone
cargo run --release --example wav -- music.wav  # 16-bit WAV file in a loop
ffplay rtsp://localhost:8554/tone               # or open the address in VLC
```

## Interface

An audio source implements one small trait:

```rust
impl AudioSource for Microphone {
    fn format(&self) -> AudioFormat {
        AudioFormat { sample_rate: 48_000, channels: 1 }
    }
    fn read(&mut self, pcm: &mut [i16]) -> Result<usize, SourceError> {
        self.driver.read_samples(pcm).map_err(|_| SourceError::Failed)
    }
}

let mut server = RtspServer::new(ServerConfig { max_clients: 3, ..Default::default() });
server.add("/mic0", Stream::new().audio(microphone))?;
let handle = server.start()?;
```

With a password, listeners have to log in at `rtsp://me:secret@<address>:8554/mic0`. It can be changed at any time with `handle.set_password(..)`.

```rust
let config = ServerConfig { password: Some(Password::new("me", "secret")), ..Default::default() };
```

If the same audio is needed elsewhere, the application can write samples into an `AudioInput` instead. Both ways are described in the [plan](docs/plan.md#interface).

## Development

```sh
cargo test                                                    # all tests
cargo test --test ffmpeg -- --ignored                         # play with ffmpeg, must be installed
cargo test --release --test footprint                         # heap and stack limits
SOAK_HOURS=24 cargo test --release --test soak                # 24 hours of audio in a few minutes
scripts/size.sh                                               # program size, Linux only
```

CI runs the tests on Windows and Linux, the heap and stack limits in 64 and 32 bit, and a check with the oldest supported Rust version (1.82).

## License

[MIT](LICENSE)
