//! Pure-software network stack facade (L2 ARP + L3 IPv4/ICMP + L4 UDP/DHCP + TCP).
//!
//! No Wi-Fi or Ethernet driver dependency: drivers feed Ethernet frames via
//! `receive_frame()` and pull outbound frames via `next_tx_frame()`.
//! All storage is fixed-size (`no_std`, no heap).

#![allow(dead_code)] // public API surface not yet called by kernel tasks

pub mod arp;
pub mod dhcp;
pub mod dns;
pub mod http;
pub mod ipv4;
pub mod tcp;
pub mod udp;

use arp::{
    build_eth, parse_eth, ArpCache, ArpPacket, ETH_TYPE_ARP, ETH_TYPE_IPV4,
    MAC_BROADCAST, MacAddr, ARP_OP_REPLY, ARP_OP_REQUEST,
};
use dhcp::{DhcpClient, LeaseState, DHCP_CLIENT_PORT, DHCP_SERVER_PORT};
use ipv4::{checksum, Ipv4Header, Ipv4Addr, PROTO_ICMP, PROTO_TCP, PROTO_UDP};
use tcp::TcpSegment;
use udp::UdpHeader;

pub const MAX_FRAME: usize = 1600;
const TX_QUEUE: usize = 8;
const UDP_SLOTS: usize = 4;
const UDP_RX_QUEUE: usize = 4;
const UDP_MAX_PAYLOAD: usize = 512;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    QueueFull,
    BadSlot,
    NotBound,
    ArpUnresolved, // ARP request queued; retry later
    Ip(ipv4::Error),
    Udp(udp::Error),
    Tcp(tcp::Error),
}

#[derive(Clone, Copy)]
struct UdpMeta {
    src_ip: Ipv4Addr,
    src_port: u16,
    len: usize,
}

struct UdpSlot {
    local_port: u16,
    queue: [[u8; UDP_MAX_PAYLOAD]; UDP_RX_QUEUE],
    meta: [UdpMeta; UDP_RX_QUEUE],
    head: usize,
    count: usize,
}

impl UdpSlot {
    const fn new() -> Self {
        Self {
            local_port: 0,
            queue: [[0; UDP_MAX_PAYLOAD]; UDP_RX_QUEUE],
            meta: [UdpMeta { src_ip: Ipv4Addr::UNSPECIFIED, src_port: 0, len: 0 }; UDP_RX_QUEUE],
            head: 0,
            count: 0,
        }
    }

    fn push(&mut self, src_ip: Ipv4Addr, src_port: u16, data: &[u8]) {
        if self.count >= UDP_RX_QUEUE || data.len() > UDP_MAX_PAYLOAD {
            return; // drop on full queue (UDP semantics)
        }
        let idx = (self.head + self.count) % UDP_RX_QUEUE;
        self.queue[idx][..data.len()].copy_from_slice(data);
        self.meta[idx] = UdpMeta { src_ip, src_port, len: data.len() };
        self.count += 1;
    }

    fn pop(&mut self, out: &mut [u8]) -> Option<(Ipv4Addr, u16, usize)> {
        if self.count == 0 {
            return None;
        }
        let m = self.meta[self.head];
        let n = m.len.min(out.len());
        out[..n].copy_from_slice(&self.queue[self.head][..n]);
        self.head = (self.head + 1) % UDP_RX_QUEUE;
        self.count -= 1;
        Some((m.src_ip, m.src_port, n))
    }
}

pub struct NetStack {
    pub mac: MacAddr,
    pub ip: Ipv4Addr,
    pub netmask: Ipv4Addr,
    pub gateway: Ipv4Addr,
    pub arp: ArpCache,
    pub dhcp: DhcpClient,
    udp_slots: [UdpSlot; UDP_SLOTS],
    next_ip_id: u16,
    tx: [[u8; MAX_FRAME]; TX_QUEUE],
    tx_lens: [usize; TX_QUEUE],
    tx_head: usize,
    tx_tail: usize,
    tx_count: usize,
}

impl NetStack {
    pub const fn new(mac: MacAddr, ip: Ipv4Addr, gateway: Ipv4Addr) -> Self {
        Self {
            mac,
            ip,
            netmask: Ipv4Addr::new(255, 255, 255, 0),
            gateway,
            arp: ArpCache::new(),
            dhcp: DhcpClient::new(0x4b45524e, mac),
            udp_slots: [const { UdpSlot::new() }; UDP_SLOTS],
            next_ip_id: 1,
            tx: [[0; MAX_FRAME]; TX_QUEUE],
            tx_lens: [0; TX_QUEUE],
            tx_head: 0,
            tx_tail: 0,
            tx_count: 0,
        }
    }

    pub fn pending_tx(&self) -> usize {
        self.tx_count
    }

    pub fn next_tx_frame(&mut self, out: &mut [u8]) -> Option<usize> {
        if self.tx_count == 0 {
            return None;
        }
        let n = self.tx_lens[self.tx_head].min(out.len());
        out[..n].copy_from_slice(&self.tx[self.tx_head][..n]);
        self.tx_head = (self.tx_head + 1) % TX_QUEUE;
        self.tx_count -= 1;
        Some(n)
    }

    fn queue_frame(&mut self, dst_mac: MacAddr, ethertype: u16, payload: &[u8]) -> Result<(), Error> {
        if self.tx_count >= TX_QUEUE {
            return Err(Error::QueueFull);
        }
        let idx = self.tx_tail;
        let n = build_eth(dst_mac, self.mac, ethertype, payload, &mut self.tx[idx])
            .ok_or(Error::Ip(ipv4::Error::BufferTooSmall))?;
        self.tx_lens[idx] = n;
        self.tx_tail = (self.tx_tail + 1) % TX_QUEUE;
        self.tx_count += 1;
        Ok(())
    }

    fn send_arp(&mut self, oper: u16, tha: MacAddr, tpa: Ipv4Addr, dst_mac: MacAddr) -> Result<(), Error> {
        let ap = ArpPacket { oper, sha: self.mac, spa: self.ip, tha, tpa };
        let mut abuf = [0u8; 28];
        let an = ap.build(&mut abuf).unwrap();
        self.queue_frame(dst_mac, ETH_TYPE_ARP, &abuf[..an])
    }

    pub fn bind_udp(&mut self, port: u16) -> Option<usize> {
        if port == 0 {
            return None;
        }
        for (_i, s) in self.udp_slots.iter().enumerate() {
            if s.local_port == port {
                return None;
            }
        }
        for (i, s) in self.udp_slots.iter_mut().enumerate() {
            if s.local_port == 0 {
                s.local_port = port;
                return Some(i);
            }
        }
        None
    }

    pub fn unbind_udp(&mut self, slot: usize) {
        if let Some(s) = self.udp_slots.get_mut(slot) {
            *s = UdpSlot::new();
        }
    }

    /// Next-hop MAC for an IP destination (direct on subnet, else gateway).
    pub fn next_hop_ip(&self, dst_ip: Ipv4Addr) -> Ipv4Addr {
        let m = self.netmask.0;
        let same_subnet = dst_ip.0.iter().zip(self.ip.0.iter()).zip(m.iter()).all(|((a, b), mk)| (a & mk) == (b & mk));
        if same_subnet || self.gateway.0 == [0, 0, 0, 0] { dst_ip } else { self.gateway }
    }

    pub fn next_hop_mac(&self, dst_ip: Ipv4Addr) -> Option<MacAddr> {
        if dst_ip == Ipv4Addr::BROADCAST {
            return Some(MAC_BROADCAST);
        }
        self.arp.lookup(self.next_hop_ip(dst_ip))
    }

    pub fn udp_send_to(&mut self, slot: usize, dst_ip: Ipv4Addr, dst_port: u16, payload: &[u8]) -> Result<(), Error> {
        let local_port = self.udp_slots.get(slot).map(|s| s.local_port).ok_or(Error::BadSlot)?;
        if local_port == 0 {
            return Err(Error::NotBound);
        }
        let dst_mac = match self.next_hop_mac(dst_ip) {
            Some(mac) => mac,
            None => {
                self.send_arp(ARP_OP_REQUEST, [0; 6], self.next_hop_ip(dst_ip), MAC_BROADCAST)?;
                return Err(Error::ArpUnresolved);
            }
        };
        let mut seg = [0u8; 512];
        let un = UdpHeader { src_port: local_port, dst_port }
            .build(self.ip, dst_ip, payload, &mut seg)
            .map_err(Error::Udp)?;
        let mut ipbuf = [0u8; 532];
        let ih = Ipv4Header {
            total_len: 0,
            id: self.next_ip_id,
            ttl: 64,
            proto: PROTO_UDP,
            src: self.ip,
            dst: dst_ip,
        };
        self.next_ip_id = self.next_ip_id.wrapping_add(1);
        let ipn = ih.build(&seg[..un], &mut ipbuf).map_err(Error::Ip)?;
        self.queue_frame(dst_mac, ETH_TYPE_IPV4, &ipbuf[..ipn])
    }

    pub fn udp_recv_from(&mut self, slot: usize, out: &mut [u8]) -> Option<(Ipv4Addr, u16, usize)> {
        self.udp_slots.get_mut(slot)?.pop(out)
    }

    pub fn dhcp_start(&mut self) -> Result<(), Error> {
        let mut payload = [0u8; 300];
        let n = self.dhcp.start(&mut payload).unwrap();
        self.send_dhcp_broadcast(&payload[..n])
    }

    pub fn dhcp_tick(&mut self) {
        let mut payload = [0u8; 300];
        if let Some(n) = self.dhcp.on_tick(&mut payload) {
            let _ = self.send_dhcp_broadcast(&payload[..n]);
        }
    }

    fn send_dhcp_broadcast(&mut self, payload: &[u8]) -> Result<(), Error> {
        let mut seg = [0u8; 320];
        let un = UdpHeader { src_port: DHCP_CLIENT_PORT, dst_port: DHCP_SERVER_PORT }
            .build(self.ip, Ipv4Addr::BROADCAST, payload, &mut seg)
            .map_err(Error::Udp)?;
        let mut ipbuf = [0u8; 340];
        let ipn = Ipv4Header {
            total_len: 0,
            id: self.next_ip_id,
            ttl: 64,
            proto: PROTO_UDP,
            src: self.ip,
            dst: Ipv4Addr::BROADCAST,
        }
        .build(&seg[..un], &mut ipbuf)
        .map_err(Error::Ip)?;
        self.next_ip_id = self.next_ip_id.wrapping_add(1);
        self.queue_frame(MAC_BROADCAST, ETH_TYPE_IPV4, &ipbuf[..ipn])
    }

    /// Wrap a TCP segment into IP and queue an Ethernet frame.
    pub fn tcp_send_segment(
        &mut self,
        conn_ip: Ipv4Addr,
        remote_ip: Ipv4Addr,
        seg: &TcpSegment,
        data: &[u8],
    ) -> Result<(), Error> {
        let mut tbuf = [0u8; 560];
        let tn = seg
            .build(conn_ip, remote_ip, data, &mut tbuf)
            .map_err(Error::Tcp)?;
        let dst_mac = self.next_hop_mac(remote_ip).ok_or(Error::ArpUnresolved)?;
        let mut ipbuf = [0u8; 600];
        let ipn = Ipv4Header {
            total_len: 0,
            id: self.next_ip_id,
            ttl: 64,
            proto: PROTO_TCP,
            src: conn_ip,
            dst: remote_ip,
        }
        .build(&tbuf[..tn], &mut ipbuf)
        .map_err(Error::Ip)?;
        self.next_ip_id = self.next_ip_id.wrapping_add(1);
        self.queue_frame(dst_mac, ETH_TYPE_IPV4, &ipbuf[..ipn])
    }

    pub fn receive_frame(&mut self, frame: &[u8]) {
        let Some((dst_mac, src_mac, ethertype, payload)) = parse_eth(frame) else { return };
        if dst_mac != self.mac && dst_mac != MAC_BROADCAST {
            return;
        }
        match ethertype {
            ETH_TYPE_ARP => {
                if let Some(ap) = ArpPacket::parse(payload) {
                    self.arp.learn(ap.spa, ap.sha);
                    if ap.oper == ARP_OP_REQUEST && ap.tpa == self.ip {
                        let _ = self.send_arp(ARP_OP_REPLY, ap.sha, ap.spa, ap.sha);
                    }
                }
            }
            ETH_TYPE_IPV4 => {
                if let Ok((ih, _ihl, pl)) = Ipv4Header::parse(payload) {
                    let for_us = ih.dst == self.ip || ih.dst == Ipv4Addr::BROADCAST;
                    if !for_us {
                        return;
                    }
                    if ih.src != Ipv4Addr::UNSPECIFIED {
                        self.arp.learn(ih.src, src_mac);
                    }
                    match ih.proto {
                        PROTO_ICMP => self.handle_icmp(&ih, pl),
                        PROTO_UDP => {
                            if let Ok((uh, upl)) = UdpHeader::parse(ih.src, ih.dst, pl) {
                                if uh.dst_port == DHCP_CLIENT_PORT {
                                    self.handle_dhcp(upl);
                                } else {
                                    for s in self.udp_slots.iter_mut() {
                                        if s.local_port == uh.dst_port {
                                            s.push(ih.src, uh.src_port, upl);
                                        }
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    fn handle_dhcp(&mut self, payload: &[u8]) {
        let mut out = [0u8; 300];
        if let Some(n) = self.dhcp.on_dhcp(payload, &mut out) {
            if let Some(o) = self.dhcp.offer {
                self.ip = o.yiaddr; // tentative IP during request
            }
            let _ = self.send_dhcp_broadcast(&out[..n]);
        }
        if self.dhcp.state == LeaseState::Bound {
            if let Some(o) = self.dhcp.offer {
                self.ip = o.yiaddr;
                self.netmask = o.subnet_mask;
                self.gateway = o.router;
            }
        }
    }

    fn handle_icmp(&mut self, ih: &Ipv4Header, payload: &[u8]) {
        if payload.len() < 8 || payload[0] != 8 {
            return; // only echo request
        }
        let mut reply = [0u8; 560];
        let n = payload.len().min(reply.len());
        reply[..n].copy_from_slice(&payload[..n]);
        reply[0] = 0; // echo reply
        reply[2] = 0;
        reply[3] = 0;
        let cs = checksum(&reply[..n]);
        reply[2..4].copy_from_slice(&cs.to_be_bytes());

        let mut ipbuf = [0u8; 600];
        if let Ok(ipn) = (Ipv4Header {
            total_len: 0,
            id: ih.id,
            ttl: 64,
            proto: PROTO_ICMP,
            src: self.ip,
            dst: ih.src,
        })
        .build(&reply[..n], &mut ipbuf)
        {
            let dst_mac = self.arp.lookup(ih.src).unwrap_or(MAC_BROADCAST);
            let _ = self.queue_frame(dst_mac, ETH_TYPE_IPV4, &ipbuf[..ipn]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    fn frame_from_ip(dst_mac: MacAddr, src_mac: MacAddr, ip: &Ipv4Header, payload: &[u8]) -> Vec<u8> {
        let mut ipbuf = [0u8; 800];
        let n = ip.build(payload, &mut ipbuf).unwrap();
        let mut frame = [0u8; 820];
        let en = build_eth(dst_mac, src_mac, ETH_TYPE_IPV4, &ipbuf[..n], &mut frame).unwrap();
        frame[..en].to_vec()
    }

    #[test]
    fn arp_query_then_udp_delivery_and_ping_reply() {
        let mac = [0x02, 0, 0, 0, 0, 2];
        let peer_mac = [0x02, 0, 0, 0, 0, 1];
        let peer_ip = Ipv4Addr::new(192, 168, 1, 10);
        let mut stack = NetStack::new(mac, Ipv4Addr::new(192, 168, 1, 20), Ipv4Addr::new(192, 168, 1, 1));

        // 1. Send UDP to unknown peer -> emits ARP request and returns ArpUnresolved
        let slot = stack.bind_udp(5000).unwrap();
        assert_eq!(stack.udp_send_to(slot, peer_ip, 5001, b"ping-udp"), Err(Error::ArpUnresolved));
        let mut frame = [0u8; MAX_FRAME];
        let n = stack.next_tx_frame(&mut frame).unwrap();
        let (_, _, et, arp_payload) = parse_eth(&frame[..n]).unwrap();
        assert_eq!(et, ETH_TYPE_ARP);
        let req = ArpPacket::parse(arp_payload).unwrap();
        assert_eq!(req.oper, ARP_OP_REQUEST);

        // 2. Peer ARP request for our IP -> ARP reply queued + peer learned
        let peer_req = ArpPacket { oper: ARP_OP_REQUEST, sha: peer_mac, spa: peer_ip, tha: [0; 6], tpa: Ipv4Addr::new(192, 168, 1, 20) };
        let mut pb = [0u8; 32];
        let pn = peer_req.build(&mut pb).unwrap();
        let mut pf = [0u8; 64];
        let pfn = build_eth(MAC_BROADCAST, peer_mac, ETH_TYPE_ARP, &pb[..pn], &mut pf).unwrap();
        stack.receive_frame(&pf[..pfn]);
        assert_eq!(stack.arp.lookup(peer_ip), Some(peer_mac));
        let an = stack.next_tx_frame(&mut frame).unwrap();
        let (_, _, _, ap) = parse_eth(&frame[..an]).unwrap();
        assert_eq!(ArpPacket::parse(ap).unwrap().oper, ARP_OP_REPLY);

        // 3. Retry UDP send -> now ARP resolved, IPv4/UDP frame emitted and verified
        stack.udp_send_to(slot, peer_ip, 5001, b"ping-udp").unwrap();
        let n = stack.next_tx_frame(&mut frame).unwrap();
        let (dst, src, _, ipbuf) = parse_eth(&frame[..n]).unwrap();
        assert_eq!(dst, peer_mac);
        assert_eq!(src, mac);
        let (ih, _, pl) = Ipv4Header::parse(ipbuf).unwrap();
        let (uh, ud) = UdpHeader::parse(ih.src, ih.dst, pl).unwrap();
        assert_eq!(uh.dst_port, 5001);
        assert_eq!(ud, b"ping-udp");

        // 4. Incoming UDP -> delivered to bound socket
        let uh_in = UdpHeader { src_port: 5001, dst_port: 5000 };
        let mut seg = [0u8; 64];
        let sn = uh_in.build(peer_ip, stack.ip, b"reply-data", &mut seg).unwrap();
        let f = frame_from_ip(mac, peer_mac, &Ipv4Header { total_len: 0, id: 7, ttl: 64, proto: PROTO_UDP, src: peer_ip, dst: stack.ip }, &seg[..sn]);
        stack.receive_frame(&f);
        let mut rbuf = [0u8; 64];
        let (sip, sport, rn) = stack.udp_recv_from(slot, &mut rbuf).unwrap();
        assert_eq!((sip, sport), (peer_ip, 5001));
        assert_eq!(&rbuf[..rn], b"reply-data");

        // 5. ICMP ping request -> echo reply
        let echo_req = [0x08u8, 0, 0, 0, 0, 1, 0, 1, b'h', b'i'];
        let mut ebuf = [0u8; 64];
        ebuf[..echo_req.len()].copy_from_slice(&echo_req);
        let ecs = checksum(&ebuf[..echo_req.len()]);
        ebuf[2..4].copy_from_slice(&ecs.to_be_bytes());
        let f = frame_from_ip(mac, peer_mac, &Ipv4Header { total_len: 0, id: 9, ttl: 64, proto: PROTO_ICMP, src: peer_ip, dst: stack.ip }, &ebuf[..echo_req.len()]);
        stack.receive_frame(&f);
        let n = stack.next_tx_frame(&mut frame).unwrap();
        let (_, _, _, ipbuf) = parse_eth(&frame[..n]).unwrap();
        let (ih, _, pl) = Ipv4Header::parse(ipbuf).unwrap();
        assert_eq!(ih.proto, PROTO_ICMP);
        assert_eq!(ih.dst, peer_ip);
        assert_eq!(pl[0], 0); // echo reply type 0
        assert_eq!(checksum(pl), 0);
    }

    #[test]
    fn tcp_over_netstack_framing_roundtrip() {
        let mac = [0x02, 0, 0, 0, 0, 2];
        let server_mac = [0x02, 0, 0, 0, 0, 9];
        let server_ip = Ipv4Addr::new(10, 0, 0, 9);
        let mut stack = NetStack::new(mac, Ipv4Addr::new(10, 0, 0, 2), Ipv4Addr::new(10, 0, 0, 1));
        stack.arp.learn(server_ip, server_mac);
        let mut conn_buf = [0u8; 512];
        let (mut conn, syn_n) = tcp::TcpConnection::connect(stack.ip, 41000, server_ip, 80, 7000, &mut conn_buf).unwrap();
        let (seg, data) = TcpSegment::parse(stack.ip, server_ip, &conn_buf[..syn_n]).unwrap();
        stack.tcp_send_segment(stack.ip, server_ip, &seg, data).unwrap();

        let mut frame = [0u8; MAX_FRAME];
        let n = stack.next_tx_frame(&mut frame).unwrap();
        let (dst, _, _, ipbuf) = parse_eth(&frame[..n]).unwrap();
        assert_eq!(dst, server_mac);
        let (ih, _, pl) = Ipv4Header::parse(ipbuf).unwrap();
        assert_eq!(ih.proto, PROTO_TCP);
        let (tseg, tdata) = TcpSegment::parse(stack.ip, server_ip, pl).unwrap();
        assert_eq!(tseg.flags, tcp::SYN);
        assert_eq!(tseg.seq, 7000);
        assert!(tdata.is_empty());
        let _ = conn.on_timeout(&mut conn_buf);
    }

    #[test]
    fn dhcp_end_to_end_through_netstack() {
        use super::dhcp::{push_test_offer_ack, DHCP_ACK, DHCP_OFFER};
        let mac = [0x02, 0xab, 0xcd, 0x00, 0x00, 1];
        let mut stack = NetStack::new(mac, Ipv4Addr::UNSPECIFIED, Ipv4Addr::UNSPECIFIED);
        stack.dhcp_start().unwrap();
        // Discard discover frame for inspection
        let mut frame = [0u8; MAX_FRAME];
        let n = stack.next_tx_frame(&mut frame).unwrap();
        assert!(n > 42);

        let server = Ipv4Addr::new(192, 168, 10, 1);
        let offered = Ipv4Addr::new(192, 168, 10, 77);
        let offer_payload = push_test_offer_ack(DHCP_OFFER, stack.dhcp.xid, offered, server);
        let uh = UdpHeader { src_port: 67, dst_port: 68 };
        let mut seg = [0u8; 400];
        let un = uh.build(server, Ipv4Addr::BROADCAST, &offer_payload, &mut seg).unwrap();
        let f = frame_from_ip(MAC_BROADCAST, server_mac_addr(), &Ipv4Header { total_len: 0, id: 1, ttl: 64, proto: PROTO_UDP, src: server, dst: Ipv4Addr::BROADCAST }, &seg[..un]);
        stack.receive_frame(&f);
        assert_eq!(stack.dhcp.state, LeaseState::Requesting);

        let ack_payload = push_test_offer_ack(DHCP_ACK, stack.dhcp.xid, offered, server);
        let un2 = uh.build(server, Ipv4Addr::BROADCAST, &ack_payload, &mut seg).unwrap();
        let f2 = frame_from_ip(MAC_BROADCAST, server_mac_addr(), &Ipv4Header { total_len: 0, id: 2, ttl: 64, proto: PROTO_UDP, src: server, dst: Ipv4Addr::BROADCAST }, &seg[..un2]);
        stack.receive_frame(&f2);
        assert_eq!(stack.dhcp.state, LeaseState::Bound);
        assert_eq!(stack.ip, offered);
        assert_eq!(stack.gateway, server);
        assert_eq!(stack.netmask, Ipv4Addr::new(255, 255, 255, 0));
    }

    fn server_mac_addr() -> MacAddr { [0x02, 0, 0, 0, 0xab, 1] }
}
