//! Minimal DHCP client message codec and lease state machine (RFC 2131).
//! Operates on the UDP payload (src/dst ports 68/67).

use super::ipv4::Ipv4Addr;

pub const DHCP_DISCOVER: u8 = 1;
pub const DHCP_OFFER: u8 = 2;
pub const DHCP_REQUEST: u8 = 3;
pub const DHCP_ACK: u8 = 5;
pub const DHCP_NAK: u8 = 6;

pub const DHCP_CLIENT_PORT: u16 = 68;
pub const DHCP_SERVER_PORT: u16 = 67;

const BOOTP_LEN: usize = 236;
const MAGIC_COOKIE: [u8; 4] = [99, 130, 83, 99];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DhcpOffer {
    pub msg_type: u8,
    pub yiaddr: Ipv4Addr,       // offered IP
    pub server_id: Ipv4Addr,    // DHCP server identifier
    pub router: Ipv4Addr,       // default gateway (option 3)
    pub subnet_mask: Ipv4Addr,  // option 1
    pub lease_secs: u32,
}

/// Build a DHCP Discover (option 53=1) from a given MAC / transaction id.
pub fn build_discover(xid: u32, mac: [u8; 6], out: &mut [u8]) -> Option<usize> {
    let len = build_base(xid, mac, out)?;
    let mut i = BOOTP_LEN + 4;
    i = push_option(out, i, 53, &[DHCP_DISCOVER])?;
    i = push_option(out, i, 55, &[1, 3, 6])?; // parameter request: mask, router, dns
    out[i] = 255; // end
    Some(i + 1)
}

/// Build a DHCP Request (option 53=3) with requested IP (50) and server id (54).
pub fn build_request(
    xid: u32,
    mac: [u8; 6],
    requested: Ipv4Addr,
    server_id: Ipv4Addr,
    out: &mut [u8],
) -> Option<usize> {
    let len = build_base(xid, mac, out)?;
    let mut i = BOOTP_LEN + 4;
    i = push_option(out, i, 53, &[DHCP_REQUEST])?;
    i = push_option(out, i, 50, &requested.0)?;
    i = push_option(out, i, 54, &server_id.0)?;
    out[i] = 255;
    let _ = len;
    Some(i + 1)
}

fn push_option(out: &mut [u8], i: usize, code: u8, val: &[u8]) -> Option<usize> {
    if i + 2 + val.len() > out.len() || val.len() > 255 {
        return None;
    }
    out[i] = code;
    out[i + 1] = val.len() as u8;
    out[i + 2..i + 2 + val.len()].copy_from_slice(val);
    Some(i + 2 + val.len())
}

fn build_base(xid: u32, mac: [u8; 6], out: &mut [u8]) -> Option<usize> {
    if out.len() < 280 {
        return None;
    }
    out.fill(0);
    out[0] = 1; // op = BOOTREQUEST
    out[1] = 1; // htype = ethernet
    out[2] = 6; // hlen = 6
    out[3] = 0; // hops
    out[4..8].copy_from_slice(&xid.to_be_bytes());
    // secs (10..12) = 0, flags (12..14) = 0x8000 (broadcast)
    out[12] = 0x80;
    out[28..34].copy_from_slice(&mac); // chaddr
    out[BOOTP_LEN..BOOTP_LEN + 4].copy_from_slice(&MAGIC_COOKIE);
    Some(BOOTP_LEN + 4)
}

/// Parse Offer / ACK (verify cookie and BOOTREPLY op); returns offer info and XID.
pub fn parse_offer_or_ack(buf: &[u8]) -> Option<(u32, DhcpOffer)> {
    if buf.len() < BOOTP_LEN + 4 {
        return None;
    }
    if buf[0] != 2 || buf[BOOTP_LEN..BOOTP_LEN + 4] != MAGIC_COOKIE {
        return None;
    }
    let xid = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
    let yiaddr = Ipv4Addr([buf[16], buf[17], buf[18], buf[19]]);

    let mut offer = DhcpOffer {
        msg_type: 0,
        yiaddr,
        server_id: Ipv4Addr::UNSPECIFIED,
        router: Ipv4Addr::UNSPECIFIED,
        subnet_mask: Ipv4Addr::UNSPECIFIED,
        lease_secs: 0,
    };

    let mut i = BOOTP_LEN + 4;
    while i < buf.len() {
        let code = buf[i];
        i += 1;
        if code == 255 {
            break;
        }
        if code == 0 {
            continue; // pad
        }
        if i >= buf.len() {
            return None;
        }
        let l = buf[i] as usize;
        i += 1;
        if i + l > buf.len() {
            return None;
        }
        let val = &buf[i..i + l];
        match code {
            53 if l == 1 => offer.msg_type = val[0],
            54 if l == 4 => offer.server_id = Ipv4Addr([val[0], val[1], val[2], val[3]]),
            3 if l >= 4 => offer.router = Ipv4Addr([val[0], val[1], val[2], val[3]]),
            1 if l == 4 => offer.subnet_mask = Ipv4Addr([val[0], val[1], val[2], val[3]]),
            51 if l == 4 => {
                offer.lease_secs = u32::from_be_bytes([val[0], val[1], val[2], val[3]])
            }
            _ => {}
        }
        i += l;
    }
    if offer.msg_type == DHCP_OFFER || offer.msg_type == DHCP_ACK {
        Some((xid, offer))
    } else {
        None
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LeaseState {
    Init,
    Selecting, // Discover sent, waiting for Offer
    Requesting, // Request sent, waiting for ACK
    Bound,     // lease active
}

pub struct DhcpClient {
    pub state: LeaseState,
    pub xid: u32,
    pub mac: [u8; 6],
    pub offer: Option<DhcpOffer>,
    pub lease_remaining_ticks: u32,
}

impl DhcpClient {
    pub const fn new(xid: u32, mac: [u8; 6]) -> Self {
        Self {
            state: LeaseState::Init,
            xid,
            mac,
            offer: None,
            lease_remaining_ticks: 0,
        }
    }

    /// Start discovery -> returns UDP payload length for a broadcast Discover.
    pub fn start(&mut self, out: &mut [u8]) -> Option<usize> {
        let n = build_discover(self.xid, self.mac, out)?;
        self.state = LeaseState::Selecting;
        Some(n)
    }

    /// Handle an incoming DHCP payload; if state transitions, writes the next
    /// outgoing DHCP payload into `out` and returns Some(len).
    pub fn on_dhcp(&mut self, payload: &[u8], out: &mut [u8]) -> Option<usize> {
        let (xid, offer) = parse_offer_or_ack(payload)?;
        if xid != self.xid {
            return None;
        }
        match (self.state, offer.msg_type) {
            (LeaseState::Selecting, DHCP_OFFER) => {
                self.offer = Some(offer);
                self.state = LeaseState::Requesting;
                build_request(self.xid, self.mac, offer.yiaddr, offer.server_id, out)
            }
            (LeaseState::Requesting, DHCP_ACK) => {
                self.offer = Some(offer);
                self.lease_remaining_ticks = offer.lease_secs.saturating_mul(60); // ~60 ticks per lease-second unit
                self.state = LeaseState::Bound;
                None
            }
            _ => None,
        }
    }

    /// Renew before lease expiry (bound -> requesting).
    pub fn on_tick(&mut self, out: &mut [u8]) -> Option<usize> {
        if self.state != LeaseState::Bound {
            return None;
        }
        if self.lease_remaining_ticks > 0 {
            self.lease_remaining_ticks -= 1;
        }
        if self.lease_remaining_ticks == 0 {
            let offer = self.offer?;
            self.state = LeaseState::Requesting;
            return build_request(self.xid, self.mac, offer.yiaddr, offer.server_id, out);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrap_dhcp(msg_type: u8, xid: u32, offered: Ipv4Addr, server: Ipv4Addr) -> Vec<u8> {
        let mut b = vec![0u8; 288];
        b[0] = 2; // BOOTREPLY
        b[4..8].copy_from_slice(&xid.to_be_bytes());
        b[16..20].copy_from_slice(&offered.0);
        b[BOOTP_LEN..BOOTP_LEN + 4].copy_from_slice(&MAGIC_COOKIE);
        let mut i = BOOTP_LEN + 4;
        i = push_option(&mut b, i, 53, &[msg_type]).unwrap();
        i = push_option(&mut b, i, 54, &server.0).unwrap();
        i = push_option(&mut b, i, 3, &[192, 168, 1, 1]).unwrap();
        i = push_option(&mut b, i, 1, &[255, 255, 255, 0]).unwrap();
        i = push_option(&mut b, i, 51, &3600u32.to_be_bytes()).unwrap();
        b[i] = 255;
        b.truncate(i + 1);
        b
    }

    #[test]
    fn dhcp_discover_offer_request_ack_lifecycle() {
        let mac = [0x02, 0x12, 0x34, 0x56, 0x78, 0x9a];
        let mut client = DhcpClient::new(0xdeadbeef, mac);
        let mut buf = [0u8; 300];
        let mut tx = [0u8; 300];

        let n = client.start(&mut buf).unwrap();
        assert_eq!(client.state, LeaseState::Selecting);
        assert_eq!(buf[0], 1); // BOOTREQUEST
        assert!(buf[..n].windows(2).any(|w| w == [53, 1])); // option 53 = Discover

        // Offer for wrong XID ignored
        let wrong = wrap_dhcp(DHCP_OFFER, 0x1111, Ipv4Addr::new(192, 168, 1, 99), Ipv4Addr::new(192, 168, 1, 1));
        assert!(client.on_dhcp(&wrong, &mut tx).is_none());
        assert_eq!(client.state, LeaseState::Selecting);

        // Valid Offer -> Request
        let offered = Ipv4Addr::new(192, 168, 1, 50);
        let server = Ipv4Addr::new(192, 168, 1, 1);
        let offer = wrap_dhcp(DHCP_OFFER, 0xdeadbeef, offered, server);
        let rn = client.on_dhcp(&offer, &mut tx).unwrap();
        assert_eq!(client.state, LeaseState::Requesting);
        assert!(tx[..rn].windows(3).any(|w| w == [53, 1, DHCP_REQUEST]));

        // Valid ACK -> Bound
        let ack = wrap_dhcp(DHCP_ACK, 0xdeadbeef, offered, server);
        assert!(client.on_dhcp(&ack, &mut tx).is_none());
        assert_eq!(client.state, LeaseState::Bound);
        assert_eq!(client.offer.unwrap().yiaddr, offered);
        assert_eq!(client.offer.unwrap().router, Ipv4Addr::new(192, 168, 1, 1));
        assert_eq!(client.offer.unwrap().subnet_mask, Ipv4Addr::new(255, 255, 255, 0));

        // Expiry triggers re-request
        client.lease_remaining_ticks = 1;
        assert!(client.on_tick(&mut tx).is_some());
        assert_eq!(client.state, LeaseState::Requesting);
    }
}

/// Test helper: build a server-side Offer or ACK payload.
#[cfg(test)]
pub fn push_test_offer_ack(msg_type: u8, xid: u32, offered: Ipv4Addr, server: Ipv4Addr) -> std::vec::Vec<u8> {
    let mut b = std::vec![0u8; 288];
    b[0] = 2;
    b[4..8].copy_from_slice(&xid.to_be_bytes());
    b[16..20].copy_from_slice(&offered.0);
    b[BOOTP_LEN..BOOTP_LEN + 4].copy_from_slice(&MAGIC_COOKIE);
    let mut i = BOOTP_LEN + 4;
    i = push_option(&mut b, i, 53, &[msg_type]).unwrap();
    i = push_option(&mut b, i, 54, &server.0).unwrap();
    i = push_option(&mut b, i, 3, &server.0).unwrap();
    i = push_option(&mut b, i, 1, &[255, 255, 255, 0]).unwrap();
    i = push_option(&mut b, i, 51, &3600u32.to_be_bytes()).unwrap();
    b[i] = 255;
    b.truncate(i + 1);
    b
}
