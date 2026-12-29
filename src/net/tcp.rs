//! Minimal TCP (RFC 793) segment codec and client-side state machine.
//!
//! Supports active open (SYN), three-way handshake, data send/ack, active and
//! passive close, retransmission on timeout, and time-wait expiry. No heap.

use super::ipv4::{transport_checksum, Error as IpError, Ipv4Addr, PROTO_TCP};

pub const FIN: u8 = 0x01;
pub const SYN: u8 = 0x02;
pub const RST: u8 = 0x04;
pub const PSH: u8 = 0x08;
pub const ACK: u8 = 0x10;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct TcpSegment {
    pub src_port: u16,
    pub dst_port: u16,
    pub seq: u32,
    pub ack: u32,
    pub flags: u8,
    pub window: u16,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    TooShort,
    BadLength,
    BadChecksum,
    BadDataOffset,
    BufferTooSmall,
    Ip(IpError),
}

impl TcpSegment {
    pub const LEN: usize = 20;

    pub fn parse<'a>(
        src_ip: Ipv4Addr,
        dst_ip: Ipv4Addr,
        buf: &'a [u8],
    ) -> Result<(Self, &'a [u8]), Error> {
        if buf.len() < Self::LEN {
            return Err(Error::TooShort);
        }
        let hdr_len = ((buf[12] >> 4) & 0x0f) as usize * 4;
        if hdr_len < Self::LEN {
            return Err(Error::BadDataOffset);
        }
        if hdr_len > buf.len() {
            return Err(Error::BadLength);
        }
        if transport_checksum(src_ip, dst_ip, PROTO_TCP, buf) != 0 {
            return Err(Error::BadChecksum);
        }
        Ok((
            Self {
                src_port: u16::from_be_bytes([buf[0], buf[1]]),
                dst_port: u16::from_be_bytes([buf[2], buf[3]]),
                seq: u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]),
                ack: u32::from_be_bytes([buf[8], buf[9], buf[10], buf[11]]),
                flags: buf[13] & 0x3f,
                window: u16::from_be_bytes([buf[14], buf[15]]),
            },
            &buf[hdr_len..],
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
        if out.len() < total {
            return Err(Error::BufferTooSmall);
        }
        out[0..2].copy_from_slice(&self.src_port.to_be_bytes());
        out[2..4].copy_from_slice(&self.dst_port.to_be_bytes());
        out[4..8].copy_from_slice(&self.seq.to_be_bytes());
        out[8..12].copy_from_slice(&self.ack.to_be_bytes());
        out[12] = 5 << 4; // data offset = 20 bytes
        out[13] = self.flags;
        out[14..16].copy_from_slice(&self.window.to_be_bytes());
        out[16] = 0;
        out[17] = 0;
        out[18] = 0;
        out[19] = 0;
        out[Self::LEN..total].copy_from_slice(payload);
        let cs = transport_checksum(src_ip, dst_ip, PROTO_TCP, &out[..total]);
        out[16..18].copy_from_slice(&cs.to_be_bytes());
        Ok(total)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Closed,
    SynSent,
    Established,
    FinWait1,
    FinWait2,
    TimeWait,
    CloseWait,
    LastAck,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    None,
    Connected,
    Data(usize), // bytes written into rx_buf
    Closed,
}

const MAX_RETRIES: u8 = 5;
const TIME_WAIT_TICKS: u32 = 30;

pub struct TcpConnection {
    pub state: State,
    pub local_ip: Ipv4Addr,
    pub remote_ip: Ipv4Addr,
    pub local_port: u16,
    pub remote_port: u16,
    pub snd_una: u32, // oldest unacked seq
    pub snd_nxt: u32, // next seq to send
    pub rcv_nxt: u32, // next seq expected from peer
    pub timewait_ticks: u32,
    retries: u8,
    last_tx_len: usize,
    last_tx: [u8; 256],
}

impl TcpConnection {
    pub const fn closed() -> Self {
        Self {
            state: State::Closed,
            local_ip: Ipv4Addr::UNSPECIFIED,
            remote_ip: Ipv4Addr::UNSPECIFIED,
            local_port: 0,
            remote_port: 0,
            snd_una: 0,
            snd_nxt: 0,
            rcv_nxt: 0,
            timewait_ticks: 0,
            retries: 0,
            last_tx_len: 0,
            last_tx: [0; 256],
        }
    }

    fn emit(&mut self, flags: u8, payload: &[u8], out: &mut [u8], record: bool) -> Option<usize> {
        let seg = TcpSegment {
            src_port: self.local_port,
            dst_port: self.remote_port,
            seq: if record { self.snd_nxt } else { self.snd_nxt },
            ack: self.rcv_nxt,
            flags,
            window: 4096,
        };
        let n = seg.build(self.local_ip, self.remote_ip, payload, out).ok()?;
        if record && out.len() >= 20 {
            self.last_tx_len = n.min(self.last_tx.len());
            self.last_tx[..self.last_tx_len].copy_from_slice(&out[..self.last_tx_len]);
        }
        Some(n)
    }

    pub fn connect(
        local_ip: Ipv4Addr,
        local_port: u16,
        remote_ip: Ipv4Addr,
        remote_port: u16,
        iss: u32,
        out: &mut [u8],
    ) -> Option<(Self, usize)> {
        let mut c = Self {
            state: State::SynSent,
            local_ip,
            remote_ip,
            local_port,
            remote_port,
            snd_una: iss,
            snd_nxt: iss,
            rcv_nxt: 0,
            timewait_ticks: 0,
            retries: 0,
            last_tx_len: 0,
            last_tx: [0; 256],
        };
        let seg = TcpSegment {
            src_port: local_port,
            dst_port: remote_port,
            seq: iss,
            ack: 0,
            flags: SYN,
            window: 4096,
        };
        let n = seg.build(local_ip, remote_ip, &[], out).ok()?;
        c.last_tx_len = n;
        c.last_tx[..n].copy_from_slice(&out[..n]);
        c.snd_nxt = iss.wrapping_add(1); // SYN consumes one sequence number
        Some((c, n))
    }

    /// Process an incoming segment; returns (event, response_len_in_out).
    pub fn on_segment(
        &mut self,
        seg: &TcpSegment,
        data: &[u8],
        out: &mut [u8],
        rx_buf: &mut [u8],
    ) -> (Event, Option<usize>) {
        // Reset / RST handling
        if (seg.flags & RST) != 0 {
            if self.state == State::SynSent || self.state == State::Established {
                self.state = State::Closed;
                return (Event::Closed, None);
            }
            return (Event::None, None);
        }

        match self.state {
            State::SynSent => {
                if (seg.flags & SYN) != 0 && (seg.flags & ACK) != 0 && seg.ack == self.snd_nxt {
                    self.snd_una = seg.ack;
                    self.rcv_nxt = seg.seq.wrapping_add(1);
                    self.state = State::Established;
                    let n = self.emit(ACK, &[], out, false);
                    return (Event::Connected, n);
                }
                (Event::None, None)
            }
            State::Established => {
                let mut ev = Event::None;
                // ACK of our data
                if (seg.flags & ACK) != 0 && seg.ack > self.snd_una {
                    self.snd_una = seg.ack;
                    self.retries = 0;
                }
                if !data.is_empty() && seg.seq == self.rcv_nxt {
                    let n = data.len().min(rx_buf.len());
                    rx_buf[..n].copy_from_slice(&data[..n]);
                    self.rcv_nxt = self.rcv_nxt.wrapping_add(n as u32);
                    ev = Event::Data(n);
                }
                let mut tx = self.emit(ACK, &[], out, false);
                if (seg.flags & FIN) != 0 && seg.seq.wrapping_add(data.len() as u32) == self.rcv_nxt {
                    self.rcv_nxt = self.rcv_nxt.wrapping_add(1);
                    self.state = State::CloseWait;
                    tx = self.emit(ACK, &[], out, false);
                }
                (ev, tx)
            }
            State::CloseWait => {
                // Ack dup FIN etc; passive close proceeds on close()
                if (seg.flags & FIN) != 0 {
                    let n = self.emit(ACK, &[], out, false);
                    (Event::None, n)
                } else {
                    (Event::None, None)
                }
            }
            State::FinWait1 => {
                let mut next = State::FinWait1;
                if (seg.flags & ACK) != 0 && seg.ack >= self.snd_nxt {
                    self.snd_una = seg.ack;
                    next = State::FinWait2;
                }
                if (seg.flags & FIN) != 0 {
                    self.rcv_nxt = self.rcv_nxt.wrapping_add(1);
                    next = State::TimeWait;
                    self.timewait_ticks = TIME_WAIT_TICKS;
                }
                let tx = if next != self.state || (seg.flags & FIN) != 0 {
                    self.emit(ACK, &[], out, false)
                } else {
                    None
                };
                self.state = next;
                let ev = if self.state == State::TimeWait { Event::Closed } else { Event::None };
                (ev, tx)
            }
            State::FinWait2 => {
                if (seg.flags & FIN) != 0 {
                    self.rcv_nxt = self.rcv_nxt.wrapping_add(1);
                    self.state = State::TimeWait;
                    self.timewait_ticks = TIME_WAIT_TICKS;
                    let n = self.emit(ACK, &[], out, false);
                    return (Event::Closed, n);
                }
                (Event::None, None)
            }
            State::TimeWait => {
                if (seg.flags & FIN) != 0 {
                    let n = self.emit(ACK, &[], out, false);
                    self.timewait_ticks = TIME_WAIT_TICKS;
                    return (Event::None, n);
                }
                (Event::None, None)
            }
            State::LastAck => {
                if (seg.flags & ACK) != 0 && seg.ack >= self.snd_nxt {
                    self.state = State::Closed;
                    return (Event::Closed, None);
                }
                (Event::None, None)
            }
            State::Closed => (Event::None, None),
        }
    }

    /// Send application data while Established; advances snd_nxt.
    pub fn send_data(&mut self, data: &[u8], out: &mut [u8]) -> Option<usize> {
        if self.state != State::Established {
            return None;
        }
        let n = self.emit(PSH | ACK, data, out, true)?;
        self.snd_nxt = self.snd_nxt.wrapping_add(data.len() as u32);
        Some(n)
    }

    /// Active close (ESTABLISHED -> FIN_WAIT_1, CLOSE_WAIT -> LAST_ACK).
    pub fn close(&mut self, out: &mut [u8]) -> Option<usize> {
        match self.state {
            State::Established => {
                let n = self.emit(FIN | ACK, &[], out, true)?;
                self.snd_nxt = self.snd_nxt.wrapping_add(1);
                self.state = State::FinWait1;
                Some(n)
            }
            State::CloseWait => {
                let n = self.emit(FIN | ACK, &[], out, true)?;
                self.snd_nxt = self.snd_nxt.wrapping_add(1);
                self.state = State::LastAck;
                Some(n)
            }
            _ => None,
        }
    }

    /// Retransmit oldest unacked segment on timeout; closes on too many retries.
    pub fn on_timeout(&mut self, out: &mut [u8]) -> Option<usize> {
        if self.state == State::TimeWait {
            if self.timewait_ticks > 0 {
                self.timewait_ticks -= 1;
            }
            if self.timewait_ticks == 0 {
                self.state = State::Closed;
            }
            return None;
        }
        if self.snd_una == self.snd_nxt || self.retries >= MAX_RETRIES {
            return None;
        }
        self.retries += 1;
        if self.last_tx_len > out.len() {
            return None;
        }
        out[..self.last_tx_len].copy_from_slice(&self.last_tx[..self.last_tx_len]);
        Some(self.last_tx_len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tcp_handshake_data_and_active_close() {
        let client_ip = Ipv4Addr::new(192, 168, 1, 50);
        let server_ip = Ipv4Addr::new(192, 168, 1, 1);
        let mut tx = [0u8; 512];
        let mut tx2 = [0u8; 512];
        let mut rx = [0u8; 512];

        // Client sends SYN (seq 1000)
        let (mut conn, syn_n) = TcpConnection::connect(client_ip, 49152, server_ip, 80, 1000, &mut tx).unwrap();
        assert_eq!(conn.state, State::SynSent);
        let (syn, _) = TcpSegment::parse(client_ip, server_ip, &tx[..syn_n]).unwrap();
        assert_eq!(syn.flags, SYN);
        assert_eq!(syn.seq, 1000);

        // Server replies SYN+ACK (seq 5000, ack 1001)
        let synack = TcpSegment { src_port: 80, dst_port: 49152, seq: 5000, ack: 1001, flags: SYN | ACK, window: 4096 };
        let sn = synack.build(server_ip, client_ip, &[], &mut tx2).unwrap();
        let (sseg, sd) = TcpSegment::parse(client_ip, server_ip, &tx2[..sn]).unwrap();
        let (ev, ack_n) = conn.on_segment(&sseg, sd, &mut tx, &mut rx);
        assert_eq!(ev, Event::Connected);
        assert_eq!(conn.state, State::Established);
        let (ack_seg, _) = TcpSegment::parse(client_ip, server_ip, &tx[..ack_n.unwrap()]).unwrap();
        assert_eq!(ack_seg.flags, ACK);
        assert_eq!(ack_seg.ack, 5001);
        assert_eq!(ack_seg.seq, 1001);

        // Client sends "GET" (3 bytes)
        let d_n = conn.send_data(b"GET", &mut tx).unwrap();
        assert_eq!(conn.snd_nxt, 1004);
        let (dseg, ddata) = TcpSegment::parse(client_ip, server_ip, &tx[..d_n]).unwrap();
        assert_eq!(ddata, b"GET");
        assert_eq!(dseg.flags, PSH | ACK);

        // Timeout retransmits the data segment before ACK arrives
        let mut tx3 = [0u8; 512];
        let r_n = conn.on_timeout(&mut tx3).unwrap();
        assert_eq!(&tx3[..r_n], &tx[..d_n]);
        // Server ACKs data
        let sack = TcpSegment { src_port: 80, dst_port: 49152, seq: 5001, ack: 1004, flags: ACK, window: 4096 };
        let skn = sack.build(server_ip, client_ip, &[], &mut tx2).unwrap();
        let (skseg, skd) = TcpSegment::parse(client_ip, server_ip, &tx2[..skn]).unwrap();
        conn.on_segment(&skseg, skd, &mut tx, &mut rx);
        assert_eq!(conn.snd_una, 1004);

        // Server sends "OK" (2 bytes)
        let okseg = TcpSegment { src_port: 80, dst_port: 49152, seq: 5001, ack: 1004, flags: PSH | ACK, window: 4096 };
        let okn = okseg.build(server_ip, client_ip, b"OK", &mut tx2).unwrap();
        let (oseg, od) = TcpSegment::parse(client_ip, server_ip, &tx2[..okn]).unwrap();
        let (ev, _) = conn.on_segment(&oseg, od, &mut tx, &mut rx);
        assert_eq!(ev, Event::Data(2));
        assert_eq!(&rx[..2], b"OK");

        // Active close: FIN -> peer ACK + FIN -> TIME_WAIT -> tick to CLOSED
        let fn_n = conn.close(&mut tx).unwrap();
        assert_eq!(conn.state, State::FinWait1);
        let (fseg, _) = TcpSegment::parse(client_ip, server_ip, &tx[..fn_n]).unwrap();
        assert_eq!(fseg.flags, FIN | ACK);

        let both_fin = TcpSegment { src_port: 80, dst_port: 49152, seq: 5003, ack: 1005, flags: FIN | ACK, window: 4096 };
        let bfn = both_fin.build(server_ip, client_ip, &[], &mut tx2).unwrap();
        let (bfseg, bfd) = TcpSegment::parse(client_ip, server_ip, &tx2[..bfn]).unwrap();
        let (ev, _) = conn.on_segment(&bfseg, bfd, &mut tx, &mut rx);
        assert_eq!(conn.state, State::TimeWait);
        assert_eq!(ev, Event::Closed);
        for _ in 0..=TIME_WAIT_TICKS {
            conn.on_timeout(&mut tx);
        }
        assert_eq!(conn.state, State::Closed);

    }

    #[test]
    fn tcp_passive_close_and_bad_checksum() {
        let cip = Ipv4Addr::new(10, 0, 0, 2);
        let sip = Ipv4Addr::new(10, 0, 0, 1);
        let mut tx = [0u8; 256];
        let mut tx2 = [0u8; 256];
        let mut rx = [0u8; 256];
        let (mut conn, _) = TcpConnection::connect(cip, 50000, sip, 8080, 10, &mut tx).unwrap();
        let synack = TcpSegment { src_port: 8080, dst_port: 50000, seq: 100, ack: 11, flags: SYN | ACK, window: 2048 };
        let sn = synack.build(sip, cip, &[], &mut tx2).unwrap();
        let (sseg, sd) = TcpSegment::parse(cip, sip, &tx2[..sn]).unwrap();
        conn.on_segment(&sseg, sd, &mut tx, &mut rx);

        // Peer FIN
        let fin = TcpSegment { src_port: 8080, dst_port: 50000, seq: 101, ack: 11, flags: FIN | ACK, window: 2048 };
        let fn_ = fin.build(sip, cip, &[], &mut tx2).unwrap();
        let (fseg, fd) = TcpSegment::parse(cip, sip, &tx2[..fn_]).unwrap();
        conn.on_segment(&fseg, fd, &mut tx, &mut rx);
        assert_eq!(conn.state, State::CloseWait);

        // Our close -> LAST_ACK -> ACK -> CLOSED
        conn.close(&mut tx).unwrap();
        assert_eq!(conn.state, State::LastAck);
        let ack = TcpSegment { src_port: 8080, dst_port: 50000, seq: 102, ack: conn.snd_nxt, flags: ACK, window: 2048 };
        let an = ack.build(sip, cip, &[], &mut tx2).unwrap();
        let (aseg, ad) = TcpSegment::parse(cip, sip, &tx2[..an]).unwrap();
        let (ev, _) = conn.on_segment(&aseg, ad, &mut tx, &mut rx);
        assert_eq!(ev, Event::Closed);
        assert_eq!(conn.state, State::Closed);

        // Corrupted segment rejected by checksum
        tx2[13] ^= 0x01;
        assert_eq!(TcpSegment::parse(cip, sip, &tx2[..an]), Err(Error::BadChecksum));
    }
}
