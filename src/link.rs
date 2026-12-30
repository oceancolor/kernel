//! Board-to-board link layer between main core (custom kernel) and net core (ESP-IDF).
//!
//! Wire format (little-endian):
//!   magic: 0xA5 0x5A (2B)
//!   header: ver:u8, ch:u8, seq:u8, len:u16 LE (5B) + hdr_chk:u8 (1B, xor of prev 5 bytes)
//!   payload: len bytes (0..=MAX_PAYLOAD)
//!   crc16: CRC-16/CCITT-FALSE over `header + payload`, 2B LE
//!
//! Streaming decoder tolerates garbage bytes, false magic prefixes, bad CRCs
//! and oversized frames, resynchronizing on the next valid frame.

#![allow(dead_code)]

pub const MAGIC0: u8 = 0xA5;
pub const MAGIC1: u8 = 0x5A;
pub const VERSION: u8 = 1;
pub const MAX_PAYLOAD: usize = 512;
pub const OVERHEAD: usize = 2 + 6 + 2; // magic + header(6) + crc

pub const CH_CTRL: u8 = 0;      // JSON / tool calls / status responses
pub const CH_AUDIO_UP: u8 = 1;  // microphone encoded audio -> net core
pub const CH_AUDIO_DOWN: u8 = 2; // TTS / audio from net core -> speaker
pub const CH_DIAG: u8 = 3;      // heartbeat / link diagnostics

/// CRC-16/CCITT-FALSE (poly=0x1021, init=0xFFFF, no reflection, no xorout).
pub fn crc16_ccitt(data: &[u8]) -> u16 {
    let mut crc: u16 = 0xffff;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            if crc & 0x8000 != 0 {
                crc = (crc << 1) ^ 0x1021;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

#[derive(Clone)]
pub struct Frame {
    pub channel: u8,
    pub seq: u8,
    pub len: usize,
    pub data: [u8; MAX_PAYLOAD],
}

impl Frame {
    pub fn new(channel: u8, seq: u8, payload: &[u8]) -> Option<Self> {
        if payload.len() > MAX_PAYLOAD || channel > CH_DIAG {
            return None;
        }
        let mut f = Self { channel, seq, len: payload.len(), data: [0; MAX_PAYLOAD] };
        f.data[..payload.len()].copy_from_slice(payload);
        Some(f)
    }

    pub fn encode(&self, out: &mut [u8]) -> Option<usize> {
        let total = OVERHEAD + self.len;
        if out.len() < total || self.len > MAX_PAYLOAD {
            return None;
        }
        out[0] = MAGIC0;
        out[1] = MAGIC1;
        out[2] = VERSION;
        out[3] = self.channel;
        out[4] = self.seq;
        out[5..7].copy_from_slice(&(self.len as u16).to_le_bytes());
        out[7] = out[2] ^ out[3] ^ out[4] ^ out[5] ^ out[6] ^ 0xFF; // hdr_chk
        out[8..8 + self.len].copy_from_slice(&self.data[..self.len]);
        let crc = crc16_ccitt(&out[2..8 + self.len]);
        out[8 + self.len..10 + self.len].copy_from_slice(&crc.to_le_bytes());
        Some(total)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Sync0,
    Sync1,
    Header(usize),
    Payload(usize),
    Crc0,
    Crc1,
}

pub struct LinkDecoder {
    state: State,
    header: [u8; 6],
    data: [u8; MAX_PAYLOAD],
    expected_len: usize,
    crc1: u8,
    pub frames_ok: u32,
    pub crc_errors: u32,
    pub dropped: u32,
}

impl LinkDecoder {
    pub const fn new() -> Self {
        Self {
            state: State::Sync0,
            header: [0; 6],
            data: [0; MAX_PAYLOAD],
            expected_len: 0,
            crc1: 0,
            frames_ok: 0,
            crc_errors: 0,
            dropped: 0,
        }
    }

    fn resync(&mut self, b: u8) -> State {
        self.dropped = self.dropped.wrapping_add(1);
        if b == MAGIC0 {
            State::Sync1
        } else {
            State::Sync0
        }
    }

    pub fn push_byte(&mut self, b: u8) -> Option<Frame> {
        match self.state {
            State::Sync0 => {
                if b == MAGIC0 {
                    self.state = State::Sync1;
                }
                None
            }
            State::Sync1 => {
                if b == MAGIC1 {
                    self.header = [0; 6];
                    self.state = State::Header(0);
                } else if b != MAGIC0 {
                    self.state = State::Sync0;
                }
                None
            }
            State::Header(idx) => {
                self.header[idx] = b;
                if idx == 5 {
                    let ver = self.header[0];
                    let ch = self.header[1];
                    let len = u16::from_le_bytes([self.header[3], self.header[4]]) as usize;
                    let chk_ok = self.header[5] == (self.header[0] ^ self.header[1] ^ self.header[2] ^ self.header[3] ^ self.header[4] ^ 0xFF);
                    if !chk_ok || ver != VERSION || ch > CH_DIAG || len > MAX_PAYLOAD {
                        // Replay any trailing bytes that might contain the next frame's magic.
                        let mut keep: [u8; 5] = [0; 5];
                        let mut kn = 0usize;
                        // Find latest MAGIC0 after position 0
                        let mut last_m = None;
                        for i in 1..6 {
                            if self.header[i] == MAGIC0 { last_m = Some(i); }
                        }
                        if let Some(m) = last_m {
                            for j in m + 1..6 { keep[kn] = self.header[j]; kn += 1; }
                            self.state = State::Sync1;
                        } else {
                            self.state = if b == MAGIC0 { State::Sync1 } else { State::Sync0 };
                        }
                        self.dropped = self.dropped.wrapping_add(1);
                        let mut out_f = None;
                        for j in 0..kn {
                            if let Some(f) = self.push_byte(keep[j]) { out_f = Some(f); }
                        }
                        return out_f;
                    }
                    self.expected_len = len;
                    self.state = if len == 0 { State::Crc0 } else { State::Payload(0) };
                } else {
                    self.state = State::Header(idx + 1);
                }
                None
            }
            State::Payload(idx) => {
                self.data[idx] = b;
                if idx + 1 >= self.expected_len {
                    self.state = State::Crc0;
                } else {
                    self.state = State::Payload(idx + 1);
                }
                None
            }
            State::Crc0 => {
                self.crc1 = b;
                self.state = State::Crc1;
                None
            }
            State::Crc1 => {
                let recv_crc = u16::from_le_bytes([self.crc1, b]);
                self.state = State::Sync0;
                // Compute CRC over header (5B) + payload without extra allocation:
                // combine incrementally via two-step helper.
                let crc_hdr = crc16_ccitt(&self.header);
                let crc = crc16_update(crc_hdr, &self.data[..self.expected_len]);
                if crc != recv_crc {
                    self.crc_errors = self.crc_errors.wrapping_add(1);
                    self.dropped = self.dropped.wrapping_add(1);
                    return None;
                }
                self.frames_ok = self.frames_ok.wrapping_add(1);
                let mut out = Frame { channel: self.header[1], seq: self.header[2], len: self.expected_len, data: [0; MAX_PAYLOAD] };
                out.data[..self.expected_len].copy_from_slice(&self.data[..self.expected_len]);
                Some(out)
            }
        }
    }

    pub fn push_slice(&mut self, bytes: &[u8], out: &mut [Frame]) -> usize {
        let mut n = 0usize;
        for &b in bytes {
            if let Some(f) = self.push_byte(b) {
                if n < out.len() {
                    out[n] = f;
                    n += 1;
                }
            }
        }
        n
    }
}

fn crc16_update(mut crc: u16, data: &[u8]) -> u16 {
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            if crc & 0x8000 != 0 {
                crc = (crc << 1) ^ 0x1021;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

/// Sequence continuity tracker for detecting lost packets on a channel.
pub struct SeqTracker {
    last: Option<u8>,
    pub total_lost: u32,
}

impl SeqTracker {
    pub const fn new() -> Self {
        Self { last: None, total_lost: 0 }
    }

    /// Returns number of packets lost before this sequence number.
    pub fn observe(&mut self, seq: u8) -> u32 {
        let lost = match self.last {
            None => 0,
            Some(prev) => seq.wrapping_sub(prev).wrapping_sub(1) as u32,
        };
        // Ignore exact duplicates (loss == 255 wrap artifacts from reordered packets)
        if lost > 128 {
            return 0;
        }
        self.last = Some(seq);
        self.total_lost = self.total_lost.wrapping_add(lost);
        lost
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::Broker;
    use crate::cap::{Perm, Resource};
    use std::vec;
    use std::vec::Vec;

    #[test]
    fn crc16_known_vector() {
        assert_eq!(crc16_ccitt(b"123456789"), 0x29b1);
        assert_eq!(crc16_ccitt(b""), 0xffff);
    }

    #[test]
    fn roundtrip_and_byte_by_byte_streaming_with_noise() {
        let f0 = Frame::new(CH_CTRL, 1, b"{\"cap\":3,\"op\":\"W\",\"arg\":50}").unwrap();
        let f1 = Frame::new(CH_AUDIO_UP, 2, &[0xab; 512]).unwrap();
        let f2 = Frame::new(CH_DIAG, 3, &[]).unwrap();

        let mut stream = Vec::new();
        // Leading garbage including partial magic
        stream.extend_from_slice(&[0x00, 0xa5, 0xa5, 0x5a, 0x99, 0xff]);
        for f in [&f0, &f1, &f2] {
            let mut buf = [0u8; OVERHEAD + MAX_PAYLOAD];
            let n = f.encode(&mut buf).unwrap();
            stream.extend_from_slice(&buf[..n]);
            stream.push(0x55); // inter-packet noise byte
        }

        let mut dec = LinkDecoder::new();
        let mut got = Vec::new();
        for &b in &stream {
            if let Some(f) = dec.push_byte(b) {
                got.push(f);
            }
        }
        assert_eq!(got.len(), 3);
        assert_eq!(got[0].data[..got[0].len], *b"{\"cap\":3,\"op\":\"W\",\"arg\":50}");
        assert_eq!(got[1].len, 512);
        assert_eq!(got[2].len, 0);
        assert_eq!(dec.frames_ok, 3);
    }

    #[test]
    fn bad_crc_oversize_and_corrupt_resync() {
        let good = Frame::new(CH_AUDIO_DOWN, 10, b"audio-packet").unwrap();
        let mut bad_bytes = [0u8; 64];
        let bn = good.encode(&mut bad_bytes).unwrap();
        bad_bytes[8] ^= 0x01; // corrupt payload without fixing CRC

        let mut dec = LinkDecoder::new();
        let mut frames = [const { Frame { channel: 0, seq: 0, len: 0, data: [0; MAX_PAYLOAD] } }; 4];
        let n_bad = dec.push_slice(&bad_bytes[..bn], &mut frames);
        assert_eq!(n_bad, 0);
        assert_eq!(dec.crc_errors, 1);

        // Oversized length header (len=60000) must be rejected immediately, not hang buffer
        // Header after magic: ver=1, ch=0, seq=5, len_lo=0x60(96), len_hi=0xea -> len>512
        let mut hdr = [MAGIC0, MAGIC1, VERSION, CH_CTRL, 5, 0x60, 0xea, 0];
        hdr[7] = VERSION ^ CH_CTRL ^ 5 ^ 0x60 ^ 0xea ^ 0xFF;
        let mut dec2 = LinkDecoder::new();
        for &b in &hdr {
            assert!(dec2.push_byte(b).is_none());
        }
        // Now valid frame right after -> resyncs and decodes
        let mut gbuf = [0u8; 64];
        let gn = good.encode(&mut gbuf).unwrap();
        assert_eq!(dec2.push_slice(&gbuf[..gn], &mut frames), 1);
        assert_eq!(frames[0].seq, 10);

        // Seq tracker loss accounting
        let mut st = SeqTracker::new();
        assert_eq!(st.observe(5), 0);
        assert_eq!(st.observe(6), 0);
        assert_eq!(st.observe(10), 3); // 7,8,9 lost
        assert_eq!(st.observe(0), 0); // backward jump treated as reorder, not loss
        assert_eq!(st.observe(1), 0);
    }

    #[test]
    fn end_to_end_wire_json_to_broker() {
        // Net core -> main core: framed JSON tool calls, sent with split chunks + noise.
        let payload = br#"{"think":"turn on left LED half brightness","actions":[{"cap":3,"op":"W","arg":50},{"cap":99,"op":"W","arg":1}]}"#;
        let f = Frame::new(CH_CTRL, 9, payload).unwrap();
        let mut wire = [0u8; OVERHEAD + 512];
        let n = f.encode(&mut wire).unwrap();

        let mut dec = LinkDecoder::new();
        let mut decoded = None;
        // feed first 7 bytes then remaining bytes separately (partial packet arrival)
        for &b in wire[..7].iter() {
            assert!(dec.push_byte(b).is_none());
        }
        for &b in wire[7..n].iter() {
            if let Some(fr) = dec.push_byte(b) { decoded = Some(fr); }
        }
        let frame = decoded.expect("frame decoded after split stream");
        assert_eq!(frame.channel, CH_CTRL);

        let mut actions = [crate::action::default_action(); crate::action::MAX_STEPS];
        let cnt = crate::toolcall::parse_tool_json(&frame.data[..frame.len], &mut actions).unwrap();
        assert_eq!(cnt, 2);

        let mut b = Broker::new();
        let all = (Perm::Read as u8) | (Perm::Write as u8) | (Perm::Configure as u8);
        // Seed same cap IDs as kernel_main: 1=Gpio, 2=Uart, 3=Pwm(0).
        b.grant(Resource::Gpio(3), 0, all).unwrap();
        b.grant(Resource::Uart(0), 0, Perm::Write as u8).unwrap();
        b.grant(Resource::Pwm(0), 0, all).unwrap();
        assert_eq!(actions[0].cap, 3);
        let (ok, err) = crate::toolcall::execute_now(&actions[..cnt], &mut b, 0);
        assert_eq!((ok, err), (1, 1)); // cap 3 PWM duty 50 OK, cap 99 invalid rejected
    }
}