use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::channel::Channel;
use crate::memory::{buffer, list};
use crate::network::Network;
use crate::password::Password;
use crate::protocol::StreamInfo;
use crate::random::random;
use crate::ring::Ring;
use crate::rtp::Headers;
use crate::signal::{lock, Signal};
use crate::source;
use crate::stream::{Audio, Settings, Stream};
use crate::{AudioFormat, Error};

/// Largest RTP payload. Together with all headers it fits into an Ethernet
/// packet, also through most tunnels.
const MAX_PAYLOAD: usize = 1400;
const MAX_PATH_LEN: usize = 128;
/// First payload type without a fixed meaning.
const PAYLOAD_TYPE: u8 = 96;

/// Settings of the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerConfig {
    /// Address for RTSP connections. By default port 8554 on all IPv4
    /// interfaces. Port 0 lets the system choose.
    ///
    /// Set the exact address on devices with several of them. Otherwise the
    /// system chooses the sender of UDP packets, and a firewall may block audio
    /// that comes from another address than the one the client connected to.
    pub address: SocketAddr,
    /// UDP port for sending audio. The next port is used for RTCP. With 0, the
    /// default, the system chooses. Set it if a firewall needs fixed ports.
    pub udp_port: u16,
    /// Number of clients that can be connected at the same time, 3 by default.
    pub max_clients: usize,
    /// Clients are disconnected after this time without a sign of life. 60
    /// seconds by default, at least one second.
    pub session_timeout: Duration,
    /// Password for all streams. Without one, the default, everybody who
    /// reaches the server can listen.
    pub password: Option<Password>,
    /// Stack of the network thread, 8 KB by default. Desktop systems round it
    /// up. Raise it if the installed logger needs more.
    pub stack_size: usize,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            address: (Ipv4Addr::UNSPECIFIED, 8554).into(),
            udp_port: 0,
            max_clients: 3,
            session_timeout: Duration::from_secs(60),
            password: None,
            stack_size: 8 * 1024,
        }
    }
}

/// An RTSP server that has not been started yet.
///
/// ```no_run
/// use rtsp_server::{AudioFormat, RtspServer, ServerConfig, Stream};
///
/// # fn main() -> Result<(), rtsp_server::Error> {
/// let format = AudioFormat { sample_rate: 48_000, channels: 1 };
/// let (stream, input) = Stream::new().audio_input(format);
///
/// let mut server = RtspServer::new(ServerConfig { max_clients: 5, ..Default::default() });
/// server.add("/mic0", stream)?;
/// let handle = server.start()?;
///
/// input.write(&[0; 480]);
/// handle.stop();
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct RtspServer {
    config: ServerConfig,
    streams: Vec<Entry>,
}

struct Entry {
    path: Box<str>,
    format: AudioFormat,
    audio: Audio,
    settings: Settings,
}

impl fmt::Debug for Entry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Entry")
            .field("path", &self.path)
            .field("format", &self.format)
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

impl RtspServer {
    /// Prepares a server. Nothing is opened yet.
    pub fn new(config: ServerConfig) -> Self {
        Self {
            config,
            streams: Vec::new(),
        }
    }

    /// Adds a stream, which clients reach at `rtsp://<address>:<port><path>`.
    pub fn add(&mut self, path: &str, stream: Stream) -> Result<(), Error> {
        if !is_valid_path(path) {
            return Err(Error::InvalidPath);
        }
        if self.streams.iter().any(|entry| &*entry.path == path) {
            return Err(Error::DuplicatePath);
        }
        let audio = stream.audio.ok_or(Error::NoMedia)?;
        let format = match &audio {
            Audio::Source(source) => source.format(),
            Audio::Input(format, _) => *format,
        };
        if format.sample_rate == 0 || format.channels == 0 {
            return Err(Error::InvalidFormat);
        }
        if stream.settings.packet_ms == 0 {
            return Err(Error::InvalidConfig("packet_ms"));
        }
        self.streams.push(Entry {
            path: path.into(),
            format,
            audio,
            settings: stream.settings,
        });
        Ok(())
    }

    /// Starts the server in a thread of its own.
    ///
    /// All memory is reserved and all sockets are opened before this returns,
    /// so every error is reported here. The server keeps running when the
    /// handle is dropped.
    pub fn start(self) -> Result<ServerHandle, Error> {
        let stack_size = self.config.stack_size;
        let running = self.prepare()?;
        let handle = running.handle();
        thread::Builder::new()
            .name("rtsp-server".into())
            .stack_size(stack_size)
            .spawn(move || running.run())?;
        Ok(handle)
    }

    /// Runs the server in the calling thread until it is stopped.
    ///
    /// Use this instead of [`start`](Self::start) if the application has to
    /// create the thread itself, for example to set its priority. `ready` gets
    /// the handle as soon as clients can connect.
    pub fn run(self, ready: impl FnOnce(ServerHandle)) -> Result<(), Error> {
        let running = self.prepare()?;
        ready(running.handle());
        running.run();
        Ok(())
    }

    fn prepare(self) -> Result<Running, Error> {
        let mut streams = list(self.streams.len())?;
        let mut channels = list(self.streams.len())?;
        let mut sources = list(self.streams.len())?;
        let mut largest_payload = 0;
        let signal = Arc::new(Signal::default());

        for entry in self.streams {
            let Packets { ms, frames } = Packets::fit(entry.format, entry.settings.packet_ms);
            let samples = frames as usize * usize::from(entry.format.channels);
            largest_payload = largest_payload.max(samples * 2);

            let buffered =
                u64::from(entry.format.sample_rate) * u64::from(entry.settings.buffer_ms) / 1000;
            let count = usize::try_from(buffered.div_ceil(frames.into()))
                .map_err(|_| Error::OutOfMemory)?
                .max(2);
            let (a, b) = (random(), random());
            let headers = Headers::new(PAYLOAD_TYPE, a as u32, b as u16, (b >> 32) as u32);
            let ring = Ring::new(count, frames, entry.format.channels, headers)?;

            let channel = match entry.audio {
                Audio::Input(_, channel) => channel,
                Audio::Source(source) => {
                    let channel = Arc::new(Channel::default());
                    let pcm = buffer(samples)?;
                    let stack_size = entry.settings.stack_size;
                    sources.push((source, Arc::clone(&channel), pcm, stack_size));
                    channel
                }
            };
            channel.connect(ring, Arc::clone(&signal));
            channels.push(channel);
            streams.push(StreamInfo {
                path: entry.path,
                format: entry.format,
                payload_type: PAYLOAD_TYPE,
                packet_ms: ms,
            });
        }

        let network = Network::bind(&self.config, largest_payload)?;
        let shared = Arc::new(Shared {
            address: network.address()?,
            streams: streams.into_boxed_slice(),
            channels: channels.into_boxed_slice(),
            password: Mutex::new(self.config.password),
            stopping: AtomicBool::new(false),
            stopped: Mutex::new(false),
            stopped_changed: Condvar::new(),
            signal,
        });

        // If a thread cannot start, dropping `running` ends the others.
        let mut running = Running {
            network: Some(network),
            threads: list(sources.len())?,
            shared,
        };
        for (source, channel, pcm, stack_size) in sources {
            let shared = Arc::clone(&running.shared);
            let thread = thread::Builder::new()
                .name("rtsp-source".into())
                .stack_size(stack_size)
                .spawn(move || source::run(source, &channel, pcm, &shared.stopping))?;
            running.threads.push(thread);
        }
        Ok(running)
    }
}

/// Size of the packets of a stream.
struct Packets {
    /// 0 if the packets are shorter than a millisecond.
    ms: u8,
    frames: u32,
}

impl Packets {
    /// Shortens packets that would be too large for the network.
    fn fit(format: AudioFormat, wanted_ms: u8) -> Self {
        let largest = (MAX_PAYLOAD / (2 * usize::from(format.channels))) as u64;
        let frames = |ms: u8| u64::from(format.sample_rate) * u64::from(ms) / 1000;
        let ms = (1..=wanted_ms).rev().find(|&ms| frames(ms) <= largest);
        Self {
            ms: ms.unwrap_or(0),
            frames: ms.map_or(largest, frames).max(1) as u32,
        }
    }
}

fn is_valid_path(path: &str) -> bool {
    path.len() <= MAX_PATH_LEN
        && path.len() > 1
        && path.starts_with('/')
        && !path.ends_with('/')
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/-_.~".contains(&b))
}

/// What the threads and the handles of a running server share.
#[derive(Debug)]
pub(crate) struct Shared {
    address: SocketAddr,
    pub(crate) streams: Box<[StreamInfo]>,
    /// In the same order as `streams`.
    pub(crate) channels: Box<[Arc<Channel>]>,
    pub(crate) password: Mutex<Option<Password>>,
    pub(crate) stopping: AtomicBool,
    stopped: Mutex<bool>,
    stopped_changed: Condvar,
    pub(crate) signal: Arc<Signal>,
}

impl Shared {
    fn request_stop(&self) {
        self.stopping.store(true, Ordering::Release);
        self.signal.raise();
        for channel in &self.channels {
            channel.wake_source();
        }
    }
}

/// A server with open sockets and running sources.
struct Running {
    /// `None` only after the server has stopped.
    network: Option<Network>,
    threads: Vec<JoinHandle<()>>,
    shared: Arc<Shared>,
}

impl Running {
    fn handle(&self) -> ServerHandle {
        ServerHandle {
            shared: Arc::clone(&self.shared),
        }
    }

    fn run(mut self) {
        if let Some(network) = &mut self.network {
            network.run(&self.shared);
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.shared.request_stop();
        if let Some(network) = self.network.take() {
            network.close(&self.shared);
        }
        for thread in self.threads.drain(..) {
            // A source that panicked has already ended its stream.
            let _ = thread.join();
        }
        for channel in &self.shared.channels {
            channel.release();
        }
        *lock(&self.shared.stopped) = true;
        self.shared.stopped_changed.notify_all();
    }
}

/// Controls a running server. Clones control the same server.
#[derive(Clone, Debug)]
pub struct ServerHandle {
    shared: Arc<Shared>,
}

impl ServerHandle {
    /// The address for RTSP connections, with the port chosen by the system if
    /// the configured one was 0.
    pub fn address(&self) -> SocketAddr {
        self.shared.address
    }

    /// The current state of all streams, in the order they were added.
    pub fn status(&self) -> impl Iterator<Item = StreamStatus<'_>> {
        let streams = self.shared.streams.iter();
        streams
            .zip(&self.shared.channels)
            .map(|(info, channel)| StreamStatus {
                path: &info.path,
                clients: channel.clients(),
                dropped_packets: channel.dropped(),
            })
    }

    /// Changes the password, or opens the server with `None`.
    ///
    /// If it differs from the current one, all clients are disconnected and
    /// have to log in again.
    pub fn set_password(&self, password: Option<Password>) {
        *lock(&self.shared.password) = password;
        self.shared.signal.raise();
    }

    /// Stops the server and waits until all clients are disconnected, all
    /// sources are stopped, and the ports and the buffers are free again.
    ///
    /// Must not be called from an [`AudioSource`](crate::AudioSource) of this
    /// server, because it waits for the source.
    pub fn stop(&self) {
        self.shared.request_stop();
        let stopped = lock(&self.shared.stopped);
        let _stopped = self
            .shared
            .stopped_changed
            .wait_while(stopped, |stopped| !*stopped)
            .unwrap_or_else(PoisonError::into_inner);
    }
}

/// The state of one stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct StreamStatus<'a> {
    /// Path of the stream.
    pub path: &'a str,
    /// Clients that are playing it.
    pub clients: u32,
    /// Packets that clients did not get since the start, because they or the
    /// network were too slow. Counted per client.
    pub dropped_packets: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_fit_the_network() {
        let fit = |sample_rate, channels, ms| {
            let format = AudioFormat {
                sample_rate,
                channels,
            };
            let packets = Packets::fit(format, ms);
            (packets.ms, packets.frames)
        };
        assert_eq!(fit(48_000, 1, 10), (10, 480));
        assert_eq!(fit(44_100, 1, 10), (10, 441));
        assert_eq!(fit(48_000, 2, 10), (7, 336));
        assert_eq!(fit(192_000, 8, 10), (0, 87));
        assert_eq!(fit(1, 1, 1), (1, 1));
        assert_eq!(fit(u32::MAX, 255, 255), (0, 2));
    }

    #[test]
    fn paths_are_checked() {
        for path in ["/mic0", "/a/b-c_d.e~f"] {
            assert!(is_valid_path(path), "{path}");
        }
        for path in ["", "/", "mic", "/mic/", "/a b", "/a?b", "/a\r\nb", "/ä"] {
            assert!(!is_valid_path(path), "{path}");
        }
        assert!(!is_valid_path(&"/a".repeat(65)));
    }
}
