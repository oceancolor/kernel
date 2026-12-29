//! Ethernet II framing, ARP (RFC 826) and a small static ARP cache.

use super::ipv4::Ipv4Addr;

pub type MacAddr = [u8; 6];
pub const MAC_BROADCAST: MacAddr = [0xff; 6];

pub const ETH_TYPE_ARP: u16 = 0x0806;
pub const ETH_TYPE_IPV4: u16 = 0x0800;

pub const ARP_OP_REQUEST: u16 = 1;
pub const ARP_OP_REPLY: u16 = 2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ArpPacket {
    pub oper: u16,
    pub sha: MacAddr,
    pub spa: Ipv4Addr,
    pub tha: MacAddr,
    pub tpa: Ipv4Addr,
}

impl ArpPacket {
    pub const LEN: usize = 28;

    pub fn parse(buf: &[u8]) -> Option<Self> {
        if buf.len() < Self::LEN {
            return None;
        }
        let htype = u16::from_be_bytes([buf[0], buf[1]]);
        let ptype = u16::from_be_bytes([buf[2], buf[3]]);
        if htype != 1 || ptype != ETH_TYPE_IPV4 || buf[4] != 6 || buf[5] != 4 {
            return None;
        }
        let mut sha = [0u8; 6];
        let mut tha = [0u8; 6];
        sha.copy_from_slice(&buf[8..14]);
        tha.copy_from_slice(&buf[18..24]);
        Some(Self {
            oper: u16::from_be_bytes([buf[6], buf[7]]),
            sha,
            spa: Ipv4Addr([buf[14], buf[15], buf[16], buf[17]]),
            tha,
            tpa: Ipv4Addr([buf[24], buf[25], buf[26], buf[27]]),
        })
    }

    pub fn build(&self, out: &mut [u8]) -> Option<usize> {
        if out.len() < Self::LEN {
            return None;
        }
        out[0..2].copy_from_slice(&1u16.to_be_bytes());
        out[2..4].copy_from_slice(&ETH_TYPE_IPV4.to_be_bytes());
        out[4] = 6;
        out[5] = 4;
        out[6..8].copy_from_slice(&self.oper.to_be_bytes());
        out[8..14].copy_from_slice(&self.sha);
        out[14..18].copy_from_slice(&self.spa.0);
        out[18..24].copy_from_slice(&self.tha);
        out[24..28].copy_from_slice(&self.tpa.0);
        Some(Self::LEN)
    }
}

/// Build an Ethernet II frame wrapping `payload`.
pub fn build_eth(dst: MacAddr, src: MacAddr, ethertype: u16, payload: &[u8], out: &mut [u8]) -> Option<usize> {
    if out.len() < 14 + payload.len() {
        return None;
    }
    out[0..6].copy_from_slice(&dst);
    out[6..12].copy_from_slice(&src);
    out[12..14].copy_from_slice(&ethertype.to_be_bytes());
    out[14..14 + payload.len()].copy_from_slice(payload);
    Some(14 + payload.len())
}

/// Returns (dst_mac, src_mac, ethertype, payload).
pub fn parse_eth(buf: &[u8]) -> Option<(MacAddr, MacAddr, u16, &[u8])> {
    if buf.len() < 14 {
        return None;
    }
    let mut dst = [0u8; 6];
    let mut src = [0u8; 6];
    dst.copy_from_slice(&buf[0..6]);
    src.copy_from_slice(&buf[6..12]);
    let ethertype = u16::from_be_bytes([buf[12], buf[13]]);
    Some((dst, src, ethertype, &buf[14..]))
}

const CACHE_SIZE: usize = 8;

pub struct ArpCache {
    entries: [(Ipv4Addr, MacAddr); CACHE_SIZE],
    len: usize,
    next_replace: usize,
}

impl ArpCache {
    pub const fn new() -> Self {
        Self {
            entries: [(Ipv4Addr::UNSPECIFIED, [0; 6]); CACHE_SIZE],
            len: 0,
            next_replace: 0,
        }
    }

    pub fn lookup(&self, ip: Ipv4Addr) -> Option<MacAddr> {
        for (eip, mac) in self.entries.iter().take(self.len) {
            if *eip == ip {
                return Some(*mac);
            }
        }
        None
    }

    pub fn learn(&mut self, ip: Ipv4Addr, mac: MacAddr) {
        for slot in self.entries.iter_mut().take(self.len) {
            if slot.0 == ip {
                slot.1 = mac;
                return;
            }
        }
        if self.len < CACHE_SIZE {
            self.entries[self.len] = (ip, mac);
            self.len += 1;
        } else {
            self.entries[self.next_replace] = (ip, mac);
            self.next_replace = (self.next_replace + 1) % CACHE_SIZE;
        }
    }
}

impl Default for ArpCache {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arp_roundtrip_and_cache() {
        let pkt = ArpPacket {
            oper: ARP_OP_REQUEST,
            sha: [0x02, 0, 0, 0, 0, 1],
            spa: Ipv4Addr::new(192, 168, 1, 2),
            tha: [0; 6],
            tpa: Ipv4Addr::new(192, 168, 1, 1),
        };
        let mut frame = [0u8; 64];
        let mut abuf = [0u8; 32];
        let an = pkt.build(&mut abuf).unwrap();
        let en = build_eth(MAC_BROADCAST, pkt.sha, ETH_TYPE_ARP, &abuf[..an], &mut frame).unwrap();
        assert_eq!(en, 42);

        let (dst, _src, et, payload) = parse_eth(&frame[..en]).unwrap();
        assert_eq!(dst, MAC_BROADCAST);
        assert_eq!(et, ETH_TYPE_ARP);
        let parsed = ArpPacket::parse(payload).unwrap();
        assert_eq!(parsed, pkt);

        let mut cache = ArpCache::new();
        assert!(cache.lookup(pkt.spa).is_none());
        cache.learn(pkt.spa, pkt.sha);
        assert_eq!(cache.lookup(pkt.spa), Some(pkt.sha));
    }
}
