# rtsp-server-rs

A lean RTSP server library in Rust. It runs on Windows and Linux and is designed to be frugal enough for small embedded devices.

**Status:** planning. There is no code yet. See the [plan](docs/plan.md) for scope, interface, memory budget and milestones.

## Goals

- Standalone library that knows nothing about the application or its hardware
- `std` only, no async runtime, no heap allocation while streaming
- Audio first (uncompressed 16-bit PCM), with a design that allows for video later
- RTP over UDP and over the RTSP connection (TCP)
- Any number of streams, with a configurable client limit
- Optional password (Digest). The server is open if no password is set.

## Planned interface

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

If the same audio is needed elsewhere, the application can write samples into an `AudioInput` instead. Both ways are described in the [plan](docs/plan.md#interface).
