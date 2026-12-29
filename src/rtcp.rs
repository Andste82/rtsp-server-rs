//! RTCP sender reports (RFC 3550), which relate RTP timestamps to the time.

use std::time::{Duration, SystemTime};

use crate::rtp::Clock;

/// Length of a report: 28 bytes sender report and 20 bytes name.
pub(crate) const REPORT_LEN: usize = 48;
/// Time between two reports to a client.
pub(crate) const INTERVAL: Duration = Duration::from_secs(5);

/// Seconds from 1900, the start of NTP time, to 1970.
const NTP_OFFSET: u64 = 2_208_988_800;

/// Writes a report to the start of `out`.
///
/// `packets` and `bytes` count what the client was sent, without headers.
pub(crate) fn write(out: &mut [u8], clock: Clock, now: SystemTime, packets: u32, bytes: u32) {
    let since_1970 = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    let seconds = since_1970.as_secs().wrapping_add(NTP_OFFSET) as u32;
    let fraction = ((u64::from(since_1970.subsec_nanos()) << 32) / 1_000_000_000) as u32;
    let id = clock.ssrc.to_be_bytes();
    let words = [
        // Version 2, sender report, 6 more words.
        0x80c8_0006,
        clock.ssrc,
        seconds,
        fraction,
        clock.timestamp,
        packets,
        bytes,
        // Version 2, one source description, 4 more words.
        0x81ca_0004,
        clock.ssrc,
        // Item 1 (CNAME) with 8 characters, followed by the terminating zeros.
        u32::from_be_bytes([1, 8, hex(id[0] >> 4), hex(id[0])]),
        u32::from_be_bytes([hex(id[1] >> 4), hex(id[1]), hex(id[2] >> 4), hex(id[2])]),
        u32::from_be_bytes([hex(id[3] >> 4), hex(id[3]), 0, 0]),
    ];
    for (bytes, word) in out[..REPORT_LEN].chunks_exact_mut(4).zip(words) {
        bytes.copy_from_slice(&word.to_be_bytes());
    }
}

fn hex(digit: u8) -> u8 {
    b"0123456789abcdef"[usize::from(digit & 15)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_have_the_right_layout() {
        let clock = Clock {
            ssrc: 0x0123_abcd,
            timestamp: 0x1122_3344,
        };
        let now = SystemTime::UNIX_EPOCH + Duration::from_millis(1_500);
        let mut out = [0xff; REPORT_LEN];
        write(&mut out, clock, now, 7, 6720);
        assert_eq!(out[..8], [0x80, 200, 0, 6, 0x01, 0x23, 0xab, 0xcd]);
        assert_eq!(out[8..12], (NTP_OFFSET as u32 + 1).to_be_bytes());
        assert_eq!(out[12..16], [0x80, 0, 0, 0]);
        assert_eq!(out[16..20], [0x11, 0x22, 0x33, 0x44]);
        assert_eq!(out[20..28], [0, 0, 0, 7, 0, 0, 0x1a, 0x40]);
        assert_eq!(out[28..36], [0x81, 202, 0, 4, 0x01, 0x23, 0xab, 0xcd]);
        assert_eq!(&out[36..], b"\x01\x080123abcd\0\0");
    }
}
