//! UDP datagram encode/decode (RFC 768), with IPv4 pseudo-header checksum.

use super::ipv4::{transport_checksum, Ipv4Addr, Error as IpError};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct UdpHeader {
    pub src_port: u16,
    pub dst_port: u16,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    TooShort,
    BadLength,
    BadChecksum,
    BufferTooSmall,
    Ip(IpError),
}

impl UdpHeader {
    pub const LEN: usize = 8;

    /// Parse and verify UDP checksum against src/dst IP. Returns (header, payload).
    pub fn parse<'a>(
        src_ip: Ipv4Addr,
        dst_ip: Ipv4Addr,
        buf: &'a [u8],
    ) -> Result<(Self, &'a [u8]), Error> {
        if buf.len() < Self::LEN {
            return Err(Error::TooShort);
        }
        let len = u16::from_be_bytes([buf[4], buf[5]]) as usize;
        if len < Self::LEN || len > buf.len() {
            return Err(Error::BadLength);
        }
        let seg = &buf[..len];
        let expected = u16::from_be_bytes([seg[6], seg[7]]);
        if expected != 0 {
            // One's complement checksum over segment with checksum field zeroed
            // equals the pseudo-header partial sum plus folded segment sum.
            if transport_checksum(src_ip, dst_ip, super::ipv4::PROTO_UDP, seg) != 0 {
                return Err(Error::BadChecksum);
            }
        }
        Ok((
            Self {
                src_port: u16::from_be_bytes([seg[0], seg[1]]),
                dst_port: u16::from_be_bytes([seg[2], seg[3]]),
            },
            &seg[Self::LEN..],
        ))
    }

    pub fn build(
        &self,
        src_ip: Ipv4Addr,
        dst_ip: Ipv4Addr,
        payload: &[u8],
        out: &mut [u8],
    ) -> Result<usize, Error> {
        let total = Self::LEN + payload.len();
        if total > u16::MAX as usize {
            return Err(Error::BadLength);
        }
        if out.len() < total {
            return Err(Error::BufferTooSmall);
        }
        out[0..2].copy_from_slice(&self.src_port.to_be_bytes());
        out[2..4].copy_from_slice(&self.dst_port.to_be_bytes());
        out[4..6].copy_from_slice(&(total as u16).to_be_bytes());
        out[6] = 0;
        out[7] = 0;
        out[Self::LEN..total].copy_from_slice(payload);

        let cs = transport_checksum(src_ip, dst_ip, super::ipv4::PROTO_UDP, &out[..total]);
        let cs = if cs == 0 { 0xffff } else { cs }; // RFC 768: zero checksum -> all ones
        out[6..8].copy_from_slice(&cs.to_be_bytes());
        Ok(total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::ipv4::Ipv4Header;

    #[test]
    fn udp_roundtrip_and_checksum_rejection() {
        let src = Ipv4Addr::new(10, 0, 0, 2);
        let dst = Ipv4Addr::new(10, 0, 0, 1);
        let u = UdpHeader { src_port: 49152, dst_port: 1234 };
        let payload = b"udp payload 123";
        let mut buf = [0u8; 128];
        let n = u.build(src, dst, payload, &mut buf).unwrap();
        assert_eq!(n, 8 + payload.len());

        // Wrap in IPv4 and parse through IP layer.
        let ip = Ipv4Header { total_len: 0, id: 1, ttl: 64, proto: super::super::ipv4::PROTO_UDP, src, dst };
        let mut frame = [0u8; 160];
        let ipn = ip.build(&buf[..n], &mut frame).unwrap();
        let (iph, _, pl) = Ipv4Header::parse(&frame[..ipn]).unwrap();
        let (uh, upl) = UdpHeader::parse(iph.src, iph.dst, pl).unwrap();
        assert_eq!(uh, u);
        assert_eq!(upl, payload);

        // Corrupt one payload byte -> checksum mismatch.
        frame[20 + 8] ^= 0x40;
        assert_eq!(UdpHeader::parse(iph.src, iph.dst, &frame[20..ipn]), Err(Error::BadChecksum));
    }
}
