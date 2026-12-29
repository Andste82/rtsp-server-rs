//! RTP packets (RFC 3550) carrying 16-bit PCM (L16, RFC 3551).

/// Length of the RTP header that precedes every payload.
pub(crate) const HEADER_LEN: usize = 12;

/// Relates the packets of a stream to the time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Clock {
    /// Identifies the stream.
    pub(crate) ssrc: u32,
    /// Timestamp of the next packet.
    pub(crate) timestamp: u32,
}

/// Produces the headers of consecutive RTP packets.
#[derive(Debug)]
pub(crate) struct Headers {
    ssrc: u32,
    timestamp: u32,
    sequence: u16,
    payload_type: u8,
}

impl Headers {
    /// `ssrc`, `sequence` and `timestamp` should be random, as RFC 3550 asks.
    pub(crate) fn new(payload_type: u8, ssrc: u32, sequence: u16, timestamp: u32) -> Self {
        debug_assert!(payload_type < 128);
        Self {
            ssrc,
            timestamp,
            sequence,
            payload_type,
        }
    }

    pub(crate) fn clock(&self) -> Clock {
        Clock {
            ssrc: self.ssrc,
            timestamp: self.timestamp,
        }
    }

    /// The header for the next packet, which carries `frames` samples per
    /// channel.
    pub(crate) fn next(&mut self, frames: u32) -> [u8; HEADER_LEN] {
        let mut header = [0; HEADER_LEN];
        header[0] = 0x80; // version 2, no padding, extension or CSRC
        header[1] = self.payload_type;
        header[2..4].copy_from_slice(&self.sequence.to_be_bytes());
        header[4..8].copy_from_slice(&self.timestamp.to_be_bytes());
        header[8..12].copy_from_slice(&self.ssrc.to_be_bytes());
        self.sequence = self.sequence.wrapping_add(1);
        self.timestamp = self.timestamp.wrapping_add(frames);
        header
    }
}

/// Writes samples in network byte order. `out` has two bytes per sample.
pub(crate) fn encode_l16(pcm: &[i16], out: &mut [u8]) {
    debug_assert_eq!(pcm.len() * 2, out.len());
    for (bytes, sample) in out.chunks_exact_mut(2).zip(pcm) {
        bytes.copy_from_slice(&sample.to_be_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_all_header_fields() {
        let header = Headers::new(96, 0x0102_0304, 0x1122, 0x3344_5566).next(1);
        assert_eq!(
            header,
            [0x80, 96, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 1, 2, 3, 4]
        );
    }

    #[test]
    fn counters_advance_and_wrap_around() {
        let mut headers = Headers::new(96, 0, u16::MAX, u32::MAX);
        headers.next(480);
        assert_eq!(headers.next(480)[2..8], [0, 0, 0, 0, 1, 223]);
    }

    #[test]
    fn samples_are_big_endian() {
        let mut out = [0; 4];
        encode_l16(&[0x0102, -2], &mut out);
        assert_eq!(out, [1, 2, 0xff, 0xfe]);
    }
}
