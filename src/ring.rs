use crate::memory::buffer;
use crate::rtp::{encode_l16, Headers, HEADER_LEN};
use crate::Error;

/// The most recent RTP packets of a stream, in memory reserved up front.
///
/// Packets are numbered from zero. Every client keeps the number of the packet
/// it wants next, so the packets themselves exist only once.
#[derive(Debug)]
pub(crate) struct Ring {
    slots: Box<[u8]>,
    packet_len: usize,
    /// Slots in total. One of them is being filled, the others can be read.
    count: u64,
    /// Number of the packet being filled.
    head: u64,
    /// Payload bytes already in the packet being filled.
    filled: usize,
    frames: u32,
    channels: usize,
    headers: Headers,
}

pub(crate) use crate::rtp::Clock;

/// What a client finds at its position.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Found {
    /// The packet was copied and has this length.
    Packet(usize),
    /// The client has all packets.
    Nothing,
    /// The client was too slow. This many packets are gone, the next one is
    /// still there.
    Lost(u64),
}

impl Ring {
    /// Reserves room for `packets` packets with `frames` frames each.
    pub(crate) fn new(
        packets: usize,
        frames: u32,
        channels: u8,
        headers: Headers,
    ) -> Result<Self, Error> {
        let packet_len = HEADER_LEN + frames as usize * usize::from(channels) * 2;
        let count = packets.max(1) + 1;
        let len = count.checked_mul(packet_len).ok_or(Error::OutOfMemory)?;
        Ok(Self {
            slots: buffer(len)?,
            packet_len,
            count: count as u64,
            head: 0,
            filled: 0,
            frames,
            channels: usize::from(channels),
            headers,
        })
    }

    /// The media time of the next packet.
    pub(crate) fn clock(&self) -> Clock {
        self.headers.clock()
    }

    /// Number of the next packet that will be completed.
    pub(crate) fn head(&self) -> u64 {
        self.head
    }

    /// Forgets samples that do not fill a packet yet.
    pub(crate) fn discard_partial(&mut self) {
        self.filled = 0;
    }

    /// Adds samples and returns whether at least one packet was completed.
    ///
    /// An incomplete frame at the end is ignored. It would swap the channels of
    /// everything that follows.
    pub(crate) fn push(&mut self, pcm: &[i16]) -> bool {
        let mut pcm = &pcm[..pcm.len() - pcm.len() % self.channels];
        let before = self.head;
        while !pcm.is_empty() {
            let start = self.start_of(self.head);
            let packet = &mut self.slots[start..start + self.packet_len];
            let (header, payload) = packet.split_at_mut(HEADER_LEN);
            let free = &mut payload[self.filled..];
            let (now, later) = pcm.split_at(pcm.len().min(free.len() / 2));
            encode_l16(now, &mut free[..now.len() * 2]);
            self.filled += now.len() * 2;
            pcm = later;
            if self.filled == payload.len() {
                header.copy_from_slice(&self.headers.next(self.frames));
                self.filled = 0;
                self.head += 1;
            }
        }
        self.head != before
    }

    /// Number of packets that a client at `position` can no longer get.
    pub(crate) fn lost(&self, position: u64) -> u64 {
        (self.head - position).saturating_sub(self.count - 1)
    }

    /// Copies packet number `position` to the start of `out`.
    pub(crate) fn read(&self, position: u64, out: &mut [u8]) -> Found {
        match (self.head - position, self.lost(position)) {
            (0, _) => Found::Nothing,
            (_, lost) if lost > 0 => Found::Lost(lost),
            _ => {
                let start = self.start_of(position);
                out[..self.packet_len].copy_from_slice(&self.slots[start..start + self.packet_len]);
                Found::Packet(self.packet_len)
            }
        }
    }

    fn start_of(&self, position: u64) -> usize {
        (position % self.count) as usize * self.packet_len
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ring(packets: usize) -> Ring {
        Ring::new(packets, 2, 1, Headers::new(96, 0, 0, 0)).unwrap()
    }

    fn payload(ring: &Ring, position: u64) -> [u8; 4] {
        let mut out = [0; 16];
        assert_eq!(ring.read(position, &mut out), Found::Packet(16));
        assert_eq!(u64::from(out[3]), position, "sequence number");
        assert_eq!(u64::from(out[7]), position * 2, "timestamp");
        out[12..].try_into().unwrap()
    }

    #[test]
    fn packets_do_not_depend_on_the_size_of_writes() {
        let pcm: Vec<i16> = (0..20).collect();
        for size in 1..20 {
            let mut ring = ring(10);
            for part in pcm.chunks(size) {
                ring.push(part);
            }
            assert_eq!(ring.head(), 10);
            for n in 0..10 {
                let first = n as u8 * 2;
                assert_eq!(payload(&ring, n), [0, first, 0, first + 1]);
            }
        }
    }

    #[test]
    fn push_reports_completed_packets() {
        let mut ring = ring(2);
        assert!(!ring.push(&[1]));
        assert!(ring.push(&[2]));
        assert!(!ring.push(&[]));
        assert_eq!(ring.read(1, &mut [0; 16]), Found::Nothing);
    }

    #[test]
    fn slow_readers_learn_what_they_lost() {
        let mut ring = ring(3);
        ring.push(&[0; 2 * 3]);
        assert_eq!(payload(&ring, 0), [0; 4]);
        ring.push(&[7, 7]);
        assert_eq!(ring.read(0, &mut [0; 16]), Found::Lost(1));
        payload(&ring, 1);
        assert_eq!(payload(&ring, 3), [0, 7, 0, 7]);
    }

    #[test]
    fn channels_are_never_swapped() {
        let headers = Headers::new(96, 0, 0, 0);
        let mut ring = Ring::new(2, 2, 2, headers).unwrap();
        ring.push(&[1, 2, 1]);
        ring.push(&[1, 2]);
        let mut out = [0; 20];
        assert_eq!(ring.read(0, &mut out), Found::Packet(20));
        assert_eq!(out[12..], [0, 1, 0, 2, 0, 1, 0, 2]);
    }

    #[test]
    fn partial_packets_can_be_discarded() {
        let mut ring = ring(2);
        ring.push(&[1]);
        ring.discard_partial();
        ring.push(&[2, 3]);
        assert_eq!(payload(&ring, 0), [0, 2, 0, 3]);
    }
}
