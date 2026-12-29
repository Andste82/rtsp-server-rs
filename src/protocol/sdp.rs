use core::fmt;
use std::net::IpAddr;

use super::StreamInfo;

/// Path suffix that names the only track of an audio stream.
pub(super) const TRACK: &str = "trackID=0";

/// Writes the stream description (SDP, RFC 4566).
pub(super) fn write(out: &mut impl fmt::Write, stream: &StreamInfo, server: IpAddr) -> fmt::Result {
    let (family, any) = match server {
        IpAddr::V4(_) => ("IP4", "0.0.0.0"),
        IpAddr::V6(_) => ("IP6", "::"),
    };
    write!(
        out,
        "v=0\r\n\
         o=- 0 0 IN {family} {server}\r\n\
         s=Live\r\n\
         c=IN {family} {any}\r\n\
         t=0 0\r\n\
         a=control:*\r\n\
         m=audio 0 RTP/AVP {payload}\r\n\
         a=rtpmap:{payload} L16/{rate}/{channels}\r\n\
",
        payload = stream.payload_type,
        rate = stream.format.sample_rate,
        channels = stream.format.channels,
    )?;
    if stream.packet_ms > 0 {
        write!(out, "a=ptime:{}\r\n", stream.packet_ms)?;
    }
    write!(out, "a=control:{TRACK}\r\n")
}
