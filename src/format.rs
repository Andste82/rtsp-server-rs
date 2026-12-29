/// Describes the PCM samples that an audio source delivers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioFormat {
    /// Samples per second and channel, for example 48 000.
    pub sample_rate: u32,
    /// Number of interleaved channels, 1 for mono.
    pub channels: u8,
}
