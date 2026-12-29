use core::fmt;

/// How a client receives RTP and RTCP.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    /// Separate UDP packets to these ports of the client.
    Udp {
        /// Port for RTP.
        rtp: u16,
        /// Port for RTCP.
        rtcp: u16,
    },
    /// Interleaved with RTSP on the existing TCP connection.
    Tcp {
        /// Channel for RTP.
        rtp: u8,
        /// Channel for RTCP.
        rtcp: u8,
    },
}

impl Transport {
    /// Picks the first option of a `Transport` header that the server supports.
    ///
    /// A `destination` is ignored on purpose: the server only ever sends to the
    /// address that the RTSP connection comes from.
    pub fn choose(header: &str, udp_available: bool) -> Option<Self> {
        header
            .split(',')
            .filter_map(Self::parse_option)
            .find(|choice| udp_available || matches!(choice, Self::Tcp { .. }))
    }

    fn parse_option(option: &str) -> Option<Self> {
        let mut parts = option.split(';').map(str::trim);
        let protocol = parts.next()?;
        let tcp = if protocol.eq_ignore_ascii_case("RTP/AVP/TCP") {
            true
        } else if protocol.eq_ignore_ascii_case("RTP/AVP")
            || protocol.eq_ignore_ascii_case("RTP/AVP/UDP")
        {
            false
        } else {
            return None;
        };

        let mut client_port = None;
        let mut interleaved = None;
        for part in parts {
            let (name, value) = part.split_once('=').unwrap_or((part, ""));
            if name.eq_ignore_ascii_case("multicast") {
                return None;
            } else if name.eq_ignore_ascii_case("mode") {
                if !value.trim_matches('"').eq_ignore_ascii_case("PLAY") {
                    return None;
                }
            } else if name.eq_ignore_ascii_case("client_port") {
                client_port = Some(pair(value)?);
            } else if name.eq_ignore_ascii_case("interleaved") {
                interleaved = Some(pair(value)?);
            }
        }

        if tcp {
            let (rtp, rtcp) = interleaved.unwrap_or((0, 1));
            Some(Self::Tcp {
                rtp: u8::try_from(rtp).ok()?,
                rtcp: u8::try_from(rtcp).ok()?,
            })
        } else {
            let (rtp, rtcp) = client_port?;
            (rtp != 0).then_some(Self::Udp { rtp, rtcp })
        }
    }
}

/// Parses `a-b`, or `a` alone, which stands for `a` and the number after it.
fn pair(text: &str) -> Option<(u16, u16)> {
    let (first, second) = match text.split_once('-') {
        Some((first, second)) => (first.trim().parse().ok()?, second.trim().parse().ok()?),
        None => {
            let first: u16 = text.trim().parse().ok()?;
            (first, first.checked_add(1)?)
        }
    };
    (first != second && second != 0).then_some((first, second))
}

/// Writes the value for the `Transport` header of the response.
pub(super) struct Accepted {
    pub(super) transport: Transport,
    pub(super) server_ports: Option<(u16, u16)>,
}

impl fmt::Display for Accepted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.transport {
            Transport::Udp { rtp, rtcp } => {
                write!(f, "RTP/AVP;unicast;client_port={rtp}-{rtcp}")?;
                match self.server_ports {
                    Some((rtp, rtcp)) => write!(f, ";server_port={rtp}-{rtcp}"),
                    None => Ok(()),
                }
            }
            Transport::Tcp { rtp, rtcp } => {
                write!(f, "RTP/AVP/TCP;unicast;interleaved={rtp}-{rtcp}")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn understands_common_headers() {
        let udp = |rtp, rtcp| Some(Transport::Udp { rtp, rtcp });
        let tcp = |rtp, rtcp| Some(Transport::Tcp { rtp, rtcp });
        for (header, expected) in [
            ("RTP/AVP;unicast;client_port=5000-5001", udp(5000, 5001)),
            ("RTP/AVP/UDP;unicast;client_port=5000", udp(5000, 5001)),
            (
                "rtp/avp; unicast; client_port=5000-5001; mode=\"PLAY\"",
                udp(5000, 5001),
            ),
            ("RTP/AVP/TCP;unicast;interleaved=2-3", tcp(2, 3)),
            ("RTP/AVP/TCP", tcp(0, 1)),
            ("RTP/SAVP;unicast;client_port=1-2,RTP/AVP/TCP", tcp(0, 1)),
        ] {
            assert_eq!(Transport::choose(header, true), expected, "{header}");
        }
    }

    #[test]
    fn refuses_what_it_cannot_do() {
        for header in [
            "",
            "RTP/AVP",
            "RTP/AVP;multicast;client_port=5000-5001",
            "RTP/AVP;unicast;client_port=0-1",
            "RTP/AVP;unicast;client_port=65535",
            "RTP/AVP;unicast;client_port=5000-5000",
            "RTP/AVP;unicast;client_port=70000-70001",
            "RTP/AVP;unicast;client_port=5000-5001;mode=record",
            "RTP/AVP/TCP;interleaved=255-256",
            "RAW/RAW/UDP;unicast;client_port=5000-5001",
        ] {
            assert_eq!(Transport::choose(header, true), None, "{header}");
        }
    }

    #[test]
    fn falls_back_to_tcp_without_udp() {
        let header = "RTP/AVP;unicast;client_port=5000-5001,RTP/AVP/TCP;interleaved=0-1";
        assert_eq!(
            Transport::choose(header, false),
            Some(Transport::Tcp { rtp: 0, rtcp: 1 })
        );
    }
}
