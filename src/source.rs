use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::channel::Channel;
use crate::AudioFormat;

/// Reasons why a source cannot deliver samples.
///
/// The server then disconnects the clients of this stream. Other streams are
/// not affected. The source is started again when the next client arrives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceError {
    /// The source has reached its end, for example the end of a file.
    Ended,
    /// The source does not work, for example because of a hardware error.
    Failed,
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Ended => "the source has ended",
            Self::Failed => "the source has failed",
        })
    }
}

impl std::error::Error for SourceError {}

/// Delivers audio samples to the server, for example from a microphone.
///
/// The server calls all methods except [`format`](Self::format) from a thread
/// that belongs to this source.
pub trait AudioSource: Send {
    /// The format of the samples. The server asks once, when the stream is
    /// added.
    fn format(&self) -> AudioFormat;

    /// Waits for samples, writes them to the start of `pcm` and returns how
    /// many there are. Channels are interleaved, and every call must return all
    /// channels of each frame.
    ///
    /// The source sets the pace: it should return samples at its sample rate.
    /// It may return fewer samples than fit. It should return at least once per
    /// second, with 0 if there is nothing yet, because the server can only stop
    /// between two calls.
    fn read(&mut self, pcm: &mut [i16]) -> Result<usize, SourceError>;

    /// Called before the first `read`, when the first client starts playing.
    fn start(&mut self) -> Result<(), SourceError> {
        Ok(())
    }

    /// Called after the last `read`, when nobody is playing any more, the
    /// source has reported an error or the server stops. Not called if `start`
    /// has failed.
    fn stop(&mut self) {}
}

/// Moves samples from a source to its channel while clients are playing.
pub(crate) fn run(
    mut source: Box<dyn AudioSource>,
    channel: &Channel,
    mut pcm: Box<[i16]>,
    stopping: &AtomicBool,
) {
    /// Closes the channel even if the source panics.
    struct Close<'a>(&'a Channel);
    impl Drop for Close<'_> {
        fn drop(&mut self) {
            self.0.close();
        }
    }
    let _close = Close(channel);

    while !stopping.load(Ordering::Acquire) {
        if !channel.is_wanted() {
            channel.wait();
            continue;
        }
        let mut result = source.start();
        if result.is_ok() {
            result = pump(&mut *source, channel, &mut pcm, stopping);
            source.stop();
        }
        if let Err(error) = result {
            log::warn!("stream interrupted: {error}");
            channel.end();
        }
    }
}

fn pump(
    source: &mut dyn AudioSource,
    channel: &Channel,
    pcm: &mut [i16],
    stopping: &AtomicBool,
) -> Result<(), SourceError> {
    while channel.is_wanted() && !stopping.load(Ordering::Acquire) {
        match source.read(pcm)? {
            // Protects the other threads from a source that never waits.
            0 => std::thread::sleep(Duration::from_millis(1)),
            count => channel.write(&pcm[..count.min(pcm.len())]),
        }
    }
    Ok(())
}
