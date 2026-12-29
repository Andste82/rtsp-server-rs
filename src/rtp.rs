//! RTP packets (RFC 3550) carrying 16-bit PCM (L16, RFC 3551).

use core::fmt;

use crate::AudioFormat;

/// Length of the RTP header that precedes every payload.
pub const HEADER_LEN: usize = 12;

/// Reasons why a packet cannot be written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacketError {
    /// The format has no channels.
    InvalidFormat,
    /// The samples do not cover all channels of the last frame.
    IncompleteFrame,
    /// The output buffer cannot hold the header and all samples.
    BufferTooSmall,
}

impl fmt::Display for PacketError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidFormat => "audio format has no channels",
            Self::IncompleteFrame => "samples do not cover all channels",
            Self::BufferTooSmall => "output buffer is too small",
        })
    }
}

impl std::error::Error for PacketError {}

/// Writes consecutive RTP packets of one stream.
#[derive(Debug)]
pub struct Packetizer {
    ssrc: u32,
    timestamp: u32,
    sequence: u16,
    payload_type: u8,
    channels: u8,
}

impl Packetizer {
    /// Creates a packetizer.
    ///
    /// `ssrc`, `sequence` and `timestamp` should be random, as RFC 3550 asks.
    /// Only the lower seven bits of `payload_type` are used.
    pub fn new(
        format: AudioFormat,
        payload_type: u8,
        ssrc: u32,
        sequence: u16,
        timestamp: u32,
    ) -> Result<Self, PacketError> {
        if format.channels == 0 {
            return Err(PacketError::InvalidFormat);
        }
        Ok(Self {
            ssrc,
            timestamp,
            sequence,
            payload_type: payload_type & 0x7f,
            channels: format.channels,
        })
    }

    /// Writes one packet with `pcm` into `out` and returns its length.
    ///
    /// The timestamp advances by the frames actually written, so short packets
    /// do not make the stream drift. On an error nothing changes.
    pub fn write(&mut self, pcm: &[i16], out: &mut [u8]) -> Result<usize, PacketError> {
        let channels = usize::from(self.channels);
        if pcm.len() % channels != 0 {
            return Err(PacketError::IncompleteFrame);
        }
        let len = HEADER_LEN + pcm.len() * 2;
        let packet = out.get_mut(..len).ok_or(PacketError::BufferTooSmall)?;
        let (header, payload) = packet.split_at_mut(HEADER_LEN);

        header[0] = 0x80; // version 2, no padding, extension or CSRC
        header[1] = self.payload_type;
        header[2..4].copy_from_slice(&self.sequence.to_be_bytes());
        header[4..8].copy_from_slice(&self.timestamp.to_be_bytes());
        header[8..12].copy_from_slice(&self.ssrc.to_be_bytes());
        for (bytes, sample) in payload.chunks_exact_mut(2).zip(pcm) {
            bytes.copy_from_slice(&sample.to_be_bytes());
        }

        self.sequence = self.sequence.wrapping_add(1);
        self.timestamp = self.timestamp.wrapping_add((pcm.len() / channels) as u32);
        Ok(len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packetizer(channels: u8, sequence: u16, timestamp: u32) -> Packetizer {
        let format = AudioFormat {
            sample_rate: 48_000,
            channels,
        };
        Packetizer::new(format, 96, 0x0102_0304, sequence, timestamp).unwrap()
    }

    #[test]
    fn writes_header_and_big_endian_samples() {
        let mut out = [0xff; 20];
        let len = packetizer(1, 0x1122, 0x3344_5566)
            .write(&[0x0102, -2], &mut out)
            .unwrap();
        assert_eq!(
            out[..len],
            [0x80, 96, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 1, 2, 3, 4, 1, 2, 0xff, 0xfe]
        );
        assert_eq!(out[len..], [0xff; 4]);
    }

    #[test]
    fn timestamp_counts_frames_not_samples() {
        let mut stereo = packetizer(2, 0, 0);
        let mut out = [0; 64];
        stereo.write(&[0; 20], &mut out).unwrap();
        stereo.write(&[0; 4], &mut out).unwrap();
        assert_eq!(out[2..8], [0, 1, 0, 0, 0, 10]);
    }

    #[test]
    fn counters_wrap_around() {
        let mut mono = packetizer(1, u16::MAX, u32::MAX);
        let mut out = [0; 16];
        mono.write(&[0], &mut out).unwrap();
        mono.write(&[0], &mut out).unwrap();
        assert_eq!(out[2..8], [0; 6]);
    }

    #[test]
    fn errors_leave_the_state_unchanged() {
        let mut stereo = packetizer(2, 7, 9);
        assert_eq!(
            stereo.write(&[0; 3], &mut [0; 64]),
            Err(PacketError::IncompleteFrame)
        );
        assert_eq!(
            stereo.write(&[0; 4], &mut [0; 19]),
            Err(PacketError::BufferTooSmall)
        );
        let mut out = [0; 20];
        stereo.write(&[0; 4], &mut out).unwrap();
        assert_eq!(out[2..8], [0, 7, 0, 0, 0, 9]);
    }

    #[test]
    fn rejects_a_format_without_channels() {
        let format = AudioFormat {
            sample_rate: 48_000,
            channels: 0,
        };
        assert_eq!(
            Packetizer::new(format, 96, 0, 0, 0).unwrap_err(),
            PacketError::InvalidFormat
        );
    }
}
