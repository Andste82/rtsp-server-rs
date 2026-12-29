# Plan: RTSP server library in Rust

We are building a lean RTSP server as a standalone Rust library. It runs on Windows and Linux and is frugal enough for small embedded devices. Audio comes first, and the design already allows for video.

## Requirements

- **Standalone:** the server knows nothing about the application or any specific hardware
- **Platforms:** Windows and Linux, `std` is allowed
- **Frugal:** suitable for embedded use, so little heap and small stacks
- **Media:** audio first, later also video and video with audio
- **Sources:** traits that follow the source-sink principle, so that one or more microphones are easy to connect
- **Streams:** as many as the application attaches
- **Clients:** the limit is configurable when the server starts
- **Password:** included in version 0.1, and the server is open if no password is set
- **Publication:** private for now, in the repository rtsp-server-rs
- **Documentation:** in English

Everything below is the proposed design that follows from these requirements.

## Scope of version 0.1

- **Methods:** OPTIONS, DESCRIBE, SETUP, PLAY, TEARDOWN, GET_PARAMETER
- **Transport:** RTP over UDP, and RTP over the RTSP connection (TCP)
- **Audio:** uncompressed 16-bit PCM (L16) with any sample rate and channel count
- **Password:** one user per server, access is open if none is set
- **Not included:** ready-made video codecs, recording (RECORD), encryption, multicast

## Interface

There are two ways to connect audio. Both end in the same buffer inside the server.

| Way | Who reads the microphone | Use it when |
| --- | --- | --- |
| `AudioSource` trait | The server, in a thread of its own | the microphone is only used for RTSP |
| `AudioInput` handle | The application, which writes samples into it | the same audio is also needed elsewhere, for example for a display |

```rust
pub trait AudioSource: Send {
    /// Sample rate and channels, used to build the stream description
    fn format(&self) -> AudioFormat;
    /// Waits for samples and fills the server's buffer
    fn read(&mut self, pcm: &mut [i16]) -> Result<usize, SourceError>;

    /// Optional: first client connected, last client gone
    fn start(&mut self) -> Result<(), SourceError> { Ok(()) }
    fn stop(&mut self) {}
}
```

**Example: a microphone and an input on one server**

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

// Way 1: the server reads the source itself
server.add("/mic0", Stream::new().audio(microphone))?;

// Way 2: the application writes samples, write() never blocks
let (stream, input) = Stream::new().audio_input(format);
server.add("/live", stream)?;

let handle = server.start()?;
input.write(&samples);
```

- **Status:** `handle.status()` lists the number of clients and dropped packets per stream.
- **At runtime:** `handle` also changes the password and stops the server. A changed password disconnects all clients, who then have to log in again.
- **Own thread:** `run()` is an alternative to `start()`. The network part then runs in a thread of the application, which sets its stack and priority. The application gets the `handle` through a callback as soon as clients can connect.
- **Restart required:** new streams or a different sample rate take effect only after the server restarts.
- **Several microphones:** each one is a separate source with its own path.

## Architecture

The library separates protocol and network, so the protocol can be tested without sockets.

| Part | Responsibility |
| --- | --- |
| Protocol | Parse and answer RTSP, sessions, stream description (SDP), password |
| Media | Turn samples into RTP packets, one module per codec |
| Distributor | Fixed ring buffer per stream that all clients read from |
| Network | One thread for all connections. It needs nothing that is specific to an operating system. |

1. A source delivers samples.
2. The media part turns them into an RTP packet once.
3. The network thread sends this packet to all clients of the stream.

**Prepared for video**

- A stream can have several tracks, for example picture and sound.
- A separate `VideoSource` trait delivers encoded frames with a timestamp and a keyframe flag.
- One frame may span many packets.
- RTCP keeps picture and sound in sync. The server already sends the necessary reports.

## Memory budget

The target is at most 32 KB of RAM for one stream with three clients, not counting operating system buffers. The figures apply to 48 kHz mono and are measured on a 64-bit PC.

| Item | Target | Measured |
| --- | --- | --- |
| Network thread, stack | 8 KB | 2.5 KB in use |
| Thread per source, stack | 4 KB | 0.5 KB in use, plus what the source needs |
| Ring buffer per stream, 80 ms of audio | 9 KB | 8.5 KB |
| Per client | 3 KB | 2.3 KB |
| Total with both stacks and three clients | 32 KB | 30 KB |

- **No heap use while running:** the server reserves everything at startup and reports immediately if memory is insufficient.
- **Configurable:** stack sizes and packet duration, plus the buffer depth in milliseconds per stream. 200 ms instead of 80 ms costs about 12 KB more.
- **Few dependencies:** `log` and `md-5`, no async runtime. Sockets come from the standard library.
- **Checked automatically:** a test fails as soon as the running server allocates heap or a client exceeds its budget.
- **Stack limits:** tests measure the peak stack use of the server threads and fail above the limits in the table.
- **32 bit:** the same tests also run as a 32-bit program, because small devices mostly use 32-bit chips.
- **Program size:** CI reports the size the library adds, so growth is noticed early.
- **Limits of these checks:** values measured on a PC are an approximation. The application has to confirm them on its target device.

## Robustness

- **Vanished clients:** a session ends after 60 seconds without a sign of life (RTSP request, RTCP, or audio that the client still takes over TCP).
- **Strangers:** if a password is set, clients that do not log in are disconnected after 30 seconds and after five wrong attempts.
- **Slow clients:** they lose their own packets but never slow down the source or other clients.
- **Malformed requests:** they never cause a crash, and lines and headers have fixed maximum lengths.
- **Failure of a source:** the other streams keep running.

## Password

- **Method:** Digest, so the password never crosses the network in plain text.
- **Hash:** MD5 by default because practically every player supports it. SHA-256 can be added later, and [ffmpeg](https://github.com/FFmpeg/FFmpeg/blob/master/libavformat/httpauth.c) already supports it.
- **Limit:** the audio itself stays unencrypted. This is not meant for access over the internet, where a VPN is the better choice.
- **Storage:** the server also accepts a precomputed Digest hash, so the application does not have to store the password in plain text. The hash still needs protection, because it is enough to log in to the stream.

## Milestones

| Step | Result | Done when |
| --- | --- | --- |
| 1. Skeleton | Project with automated tests | build and tests pass on Windows and Linux |
| 2. Protocol | RTSP and SDP without a network | all methods and malformed requests are tested |
| 3. First sound | One stream over UDP with a test tone as source | ffmpeg and VLC play it |
| 4. Several clients and streams | TCP, distributor, timeouts, `AudioInput` | a slow client does not disturb the others |
| 5. Password and runtime control | Digest, status, stop | wrong passwords are rejected and ffmpeg and VLC can log in |
| 6. Memory and endurance | RAM budget verified, version 0.1 | 24 hours of audio arrive complete without growing memory use |
| 7. Video, later | `VideoSource`, first MJPEG, then H.264 | picture and sound stay in sync |

## Tests

- **Without a network:** protocol, packet building and randomly corrupted requests
- **CI:** GitHub Actions builds and tests every change on Windows and Linux.
- **With a network:** ffmpeg against the server, over UDP and TCP, on Windows and Linux
- **Endurance:** 24 hours of audio at full speed while other clients come, go and misbehave. CI runs one hour of it.
- **By hand:** VLC before each release
- **Examples in the project:** test tone and WAV file as sources

## Reuse

From the existing server, RTP packet building and SDP are a sound basis, and the RTSP parser is usable after rework. Connections, threads and audio distribution will be rewritten, because today there are two threads per client, no timeout and only one listener per source.
