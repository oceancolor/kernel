//! IPv4 header encode/decode and Internet checksum (RFC 791 / RFC 1071).

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Ipv4Addr(pub [u8; 4]);

impl Ipv4Addr {
    pub const UNSPECIFIED: Self = Self([0, 0, 0, 0]);
    pub const BROADCAST: Self = Self([255, 255, 255, 255]);

    pub const fn new(a: u8, b: u8, c: u8, d: u8) -> Self {
        Self([a, b, c, d])
    }
}

pub const PROTO_ICMP: u8 = 1;
pub const PROTO_TCP: u8 = 6;
pub const PROTO_UDP: u8 = 17;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Ipv4Header {
    pub total_len: u16,
    pub id: u16,
    pub ttl: u8,
    pub proto: u8,
    pub src: Ipv4Addr,
    pub dst: Ipv4Addr,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    TooShort,
    BadVersion,
    BadChecksum,
    BadLength,
    BufferTooSmall,
}

/// Internet one's-complement checksum over `data` (odd byte padded with 0).
pub fn checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let mut i = 0;
    while i + 1 < data.len() {
        sum += u16::from_be_bytes([data[i], data[i + 1]]) as u32;
        i += 2;
    }
    if i < data.len() {
        sum += (data[i] as u32) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// Pseudo-header checksum covering src, dst, protocol and payload length.
pub fn pseudo_checksum(src: Ipv4Addr, dst: Ipv4Addr, proto: u8, payload_len: usize) -> u32 {
    let mut sum: u32 = 0;
    sum += u16::from_be_bytes([src.0[0], src.0[1]]) as u32;
    sum += u16::from_be_bytes([src.0[2], src.0[3]]) as u32;
    sum += u16::from_be_bytes([dst.0[0], dst.0[1]]) as u32;
    sum += u16::from_be_bytes([dst.0[2], dst.0[3]]) as u32;
    sum += proto as u32;
    sum += payload_len as u32;
    sum
}

/// Fold a 32-bit accumulator into a 16-bit checksum.
pub fn fold(mut sum: u32) -> u16 {
    while (sum >> 16) != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// Compute transport checksum over pseudo-header + transport segment.
pub fn transport_checksum(src: Ipv4Addr, dst: Ipv4Addr, proto: u8, segment: &[u8]) -> u16 {
    let mut sum = pseudo_checksum(src, dst, proto, segment.len());
    let mut i = 0;
    while i + 1 < segment.len() {
        sum += u16::from_be_bytes([segment[i], segment[i + 1]]) as u32;
        i += 2;
    }
    if i < segment.len() {
        sum += (segment[i] as u32) << 8;
    }
    fold(sum)
}

impl Ipv4Header {
    pub const LEN: usize = 20;

    /// Parse an IPv4 header from `buf`, verifying header checksum.
    /// Returns (header, header_length, payload slice).
    pub fn parse<'a>(buf: &'a [u8]) -> Result<(Self, usize, &'a [u8]), Error> {
        if buf.len() < Self::LEN {
            return Err(Error::TooShort);
        }
        let ver_ihl = buf[0];
        if ver_ihl >> 4 != 4 {
            return Err(Error::BadVersion);
        }
        let ihl = (ver_ihl & 0x0f) as usize * 4;
        if ihl < Self::LEN || ihl > buf.len() {
            return Err(Error::TooShort);
        }
        if checksum(&buf[..ihl]) != 0 {
            return Err(Error::BadChecksum);
        }
        let total_len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
        if total_len < ihl || total_len > buf.len() {
            return Err(Error::BadLength);
        }
        Ok((
            Self {
                total_len: total_len as u16,
                id: u16::from_be_bytes([buf[4], buf[5]]),
                ttl: buf[8],
                proto: buf[9],
                src: Ipv4Addr([buf[12], buf[13], buf[14], buf[15]]),
                dst: Ipv4Addr([buf[16], buf[17], buf[18], buf[19]]),
            },
            ihl,
            &buf[ihl..total_len],
        ))
    }

    pub fn build(&self, payload: &[u8], out: &mut [u8]) -> Result<usize, Error> {
        let total = Self::LEN + payload.len();
        if payload.len() > 65515 || total > u16::MAX as usize {
            return Err(Error::BadLength);
        }
        if out.len() < total {
            return Err(Error::BufferTooSmall);
        }
        out[0] = 0x45; // IPv4, IHL=5
        out[1] = 0; // DSCP/ECN
        out[2..4].copy_from_slice(&(total as u16).to_be_bytes());
        out[4..6].copy_from_slice(&self.id.to_be_bytes());
        out[6..8].copy_from_slice(&0x4000u16.to_be_bytes()); // Don't Fragment
        out[8] = self.ttl;
        out[9] = self.proto;
        out[10] = 0;
        out[11] = 0;
        out[12..16].copy_from_slice(&self.src.0);
        out[16..20].copy_from_slice(&self.dst.0);
        let cs = checksum(&out[..Self::LEN]);
        out[10..12].copy_from_slice(&cs.to_be_bytes());
        out[Self::LEN..total].copy_from_slice(payload);
        Ok(total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipv4_roundtrip_and_checksum_vectors() {
        // RFC 1071 known vector: bytes 00 01 f2 03 ... checksum 0x220d or similar standard vectors.
        assert_eq!(checksum(&[0x00, 0x01]), 0xfffe);
        assert_eq!(checksum(&[0x00, 0x01, 0xf2, 0x03, 0xf4, 0xf5, 0xf6, 0xf7]), 0x220d);

        let hdr = Ipv4Header {
            total_len: 0,
            id: 0x1234,
            ttl: 64,
            proto: PROTO_UDP,
            src: Ipv4Addr::new(192, 168, 1, 10),
            dst: Ipv4Addr::new(192, 168, 1, 1),
        };
        let mut out = [0u8; 64];
        let payload = b"hello ip";
        let n = hdr.build(payload, &mut out).unwrap();
        assert_eq!(n, 20 + payload.len());
        assert_eq!(checksum(&out[..20]), 0); // valid header checksum

        let (parsed, ihl, pl) = Ipv4Header::parse(&out[..n]).unwrap();
        assert_eq!(ihl, 20);
        assert_eq!(parsed.src, hdr.src);
        assert_eq!(parsed.dst, hdr.dst);
        assert_eq!(parsed.proto, PROTO_UDP);
        assert_eq!(pl, payload);

        // Corrupt header -> BadChecksum
        out[10] ^= 1;
        assert_eq!(Ipv4Header::parse(&out[..n]), Err(Error::BadChecksum));
    }
}
