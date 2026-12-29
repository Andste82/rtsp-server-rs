use std::fmt;
use std::sync::Arc;

use crate::channel::Channel;
use crate::source::AudioSource;
use crate::AudioFormat;

/// A stream before it is added to the server.
///
/// ```
/// use rtsp_server::{AudioFormat, Stream};
///
/// let format = AudioFormat { sample_rate: 48_000, channels: 1 };
/// let (stream, input) = Stream::new().buffer_ms(200).audio_input(format);
/// # let _ = (stream, input);
/// ```
#[derive(Default)]
pub struct Stream {
    pub(crate) audio: Option<Audio>,
    pub(crate) settings: Settings,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Settings {
    pub(crate) packet_ms: u8,
    pub(crate) buffer_ms: u16,
    pub(crate) stack_size: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            packet_ms: 10,
            buffer_ms: 80,
            stack_size: 4 * 1024,
        }
    }
}

pub(crate) enum Audio {
    Source(Box<dyn AudioSource>),
    Input(AudioFormat, Arc<Channel>),
}

impl Stream {
    /// A stream without media. Call [`audio`](Self::audio) or
    /// [`audio_input`](Self::audio_input) next.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sends the samples of a source, which the server reads in a thread of its
    /// own.
    pub fn audio(mut self, source: impl AudioSource + 'static) -> Self {
        self.audio = Some(Audio::Source(Box::new(source)));
        self
    }

    /// Sends the samples that the application writes into the returned input.
    pub fn audio_input(mut self, format: AudioFormat) -> (Self, AudioInput) {
        let channel = Arc::new(Channel::default());
        self.audio = Some(Audio::Input(format, Arc::clone(&channel)));
        (self, AudioInput { channel })
    }

    /// Audio per packet in milliseconds, 10 by default. The server uses shorter
    /// packets if this would not fit into a network packet.
    pub fn packet_ms(mut self, packet_ms: u8) -> Self {
        self.settings.packet_ms = packet_ms;
        self
    }

    /// How much audio the server keeps for clients that are temporarily slow,
    /// in milliseconds. 80 by default. All clients share this buffer. It does
    /// not delay the audio. It must be longer than the blocks that the source or
    /// the application delivers.
    pub fn buffer_ms(mut self, buffer_ms: u16) -> Self {
        self.settings.buffer_ms = buffer_ms;
        self
    }

    /// Stack of the thread that reads the source, 4 KB by default.
    ///
    /// The server itself needs less than 1 KB of it. Raise the value if the
    /// source needs more. Desktop systems round it up, Linux to at least 16 KB
    /// and Windows to 64 KB.
    pub fn source_stack_size(mut self, bytes: usize) -> Self {
        self.settings.stack_size = bytes;
        self
    }
}

impl fmt::Debug for Stream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Stream")
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

/// Takes samples from the application, for audio that is also used elsewhere.
///
/// Dropping the input ends the stream and disconnects its clients.
#[derive(Debug)]
pub struct AudioInput {
    channel: Arc<Channel>,
}

impl AudioInput {
    /// Sends samples to all clients. Channels are interleaved.
    ///
    /// Every call must contain all channels of each frame, an incomplete frame at
    /// the end is ignored. Never waits for the network. While nobody is playing,
    /// the samples are discarded.
    ///
    /// The application sets the pace and should write regularly, ideally every
    /// packet duration or more often. A single call must be shorter than
    /// [`buffer_ms`](Stream::buffer_ms), otherwise its first part is lost.
    pub fn write(&self, pcm: &[i16]) {
        self.channel.write(pcm);
    }

    /// Whether at least one client is playing the stream.
    pub fn is_playing(&self) -> bool {
        self.channel.is_wanted()
    }
}

impl Drop for AudioInput {
    fn drop(&mut self) {
        self.channel.close();
    }
}
