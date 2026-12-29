//! Minimal HTTP/1.1 client on top of the TCP state machine (`tcp.rs`).
//!
//! Supports GET/POST/etc. request construction and incremental parsing of
//! `Content-Length`, `Transfer-Encoding: chunked` and close-delimited bodies.
//! All buffers are fixed-size (`no_std`, no heap).

use super::ipv4::Ipv4Addr;
use super::tcp::{Event, TcpConnection, TcpSegment};

const MAX_HEAD: usize = 768;
const MAX_RAW: usize = 4096;
const MAX_BODY: usize = 4096;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    InvalidRequest,
    HeaderTooBig,
    MalformedStatus,
    MalformedHeader,
    BadChunk,
    BodyTooBig,
    ConnectionClosed,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct HttpHead {
    pub status: u16,
    pub body_start: usize,
    pub content_length: Option<usize>,
    pub chunked: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Progress {
    TcpConnecting,
    RequestSent,
    Receiving,
    Done,
    Failed(Error),
}

fn find_subslice(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

fn eq_ignore_case(a: &[u8], b: &[u8]) -> bool {
    a.eq_ignore_ascii_case(b)
}

pub fn build_request(
    method: &str,
    host: &str,
    port: u16,
    path: &str,
    body: &[u8],
    out: &mut [u8],
) -> Result<usize, Error> {
    if !method.bytes().all(|c| c.is_ascii_uppercase() || c == b'-') || method.is_empty() {
        return Err(Error::InvalidRequest);
    }
    if path.is_empty() || !path.starts_with('/') || path.bytes().any(|c| c < 0x20 || c >= 0x7f) {
        return Err(Error::InvalidRequest);
    }
    if host.is_empty() || !host.is_ascii() || host.bytes().any(|c| c < 0x20 || c >= 0x7f) {
        return Err(Error::InvalidRequest);
    }
    let include_cl = !body.is_empty() || method == "POST" || method == "PUT";

    let mut pos = 0usize;
    let mut push = |bytes: &[u8], out: &mut [u8]| -> Result<(), Error> {
        if pos + bytes.len() > out.len() {
            return Err(Error::InvalidRequest);
        }
        out[pos..pos + bytes.len()].copy_from_slice(bytes);
        pos += bytes.len();
        Ok(())
    };
    push(method.as_bytes(), out)?;
    push(b" ", out)?;
    push(path.as_bytes(), out)?;
    push(b" HTTP/1.1\r\nHost: ", out)?;
    push(host.as_bytes(), out)?;
    if port != 80 {
        let mut digits = [0u8; 5];
        let mut n = port;
        let mut idx = 5;
        loop {
            idx -= 1;
            digits[idx] = b'0' + (n % 10) as u8;
            n /= 10;
            if n == 0 {
                break;
            }
        }
        push(b":", out)?;
        push(&digits[idx..], out)?;
    }
    push(b"\r\nConnection: close\r\n", out)?;
    if include_cl {
        let mut digits = [0u8; 10];
        let mut n = body.len() as u32;
        let mut idx = 10;
        loop {
            idx -= 1;
            digits[idx] = b'0' + (n % 10) as u8;
            n /= 10;
            if n == 0 {
                break;
            }
        }
        push(b"Content-Length: ", out)?;
        push(&digits[idx..], out)?;
        push(b"\r\n", out)?;
    }
    push(b"\r\n", out)?;
    push(body, out)?;
    Ok(pos)
}

/// Parse response status line + headers if `\r\n\r\n` is present.
pub fn parse_head(buf: &[u8]) -> Result<Option<HttpHead>, Error> {
    let Some(end) = find_subslice(buf, b"\r\n\r\n") else {
        if buf.len() > MAX_HEAD {
            return Err(Error::HeaderTooBig);
        }
        return Ok(None);
    };
    let head = &buf[..end];
    // Status line: HTTP/1.x SP status
    if head.len() < 12 || &head[..5] != b"HTTP/" {
        return Err(Error::MalformedStatus);
    }
    let line_end = find_subslice(head, b"\r\n").unwrap_or(head.len());
    let status_line = &head[..line_end];
    if status_line.len() < 12 || status_line[8] != b' ' {
        return Err(Error::MalformedStatus);
    }
    let s = &status_line[9..12];
    if !s.iter().all(|c| c.is_ascii_digit()) {
        return Err(Error::MalformedStatus);
    }
    let status = ((s[0] - b'0') as u16) * 100 + ((s[1] - b'0') as u16) * 10 + (s[2] - b'0') as u16;

    let mut content_length = None;
    let mut chunked = false;
    let mut pos = line_end;
    if pos < head.len() {
        pos = (line_end + 2).min(head.len());
    }
    while pos < head.len() {
        let rest = &head[pos..];
        let l_end = find_subslice(rest, b"\r\n").unwrap_or(rest.len());
        let line = &rest[..l_end];
        if let Some(colon) = line.iter().position(|b| *b == b':') {
            let key = &line[..colon];
            let val = &line[colon + 1..];
            let val_trimmed = trim_ascii(val);
            if eq_ignore_case(key, b"content-length") {
                let s = core::str::from_utf8(val_trimmed).map_err(|_| Error::MalformedHeader)?;
                let n: usize = s.parse().map_err(|_| Error::MalformedHeader)?;
                content_length = Some(n);
            } else if eq_ignore_case(key, b"transfer-encoding") {
                if val_trimmed.windows(7).any(|w| eq_ignore_case(w, b"chunked")) {
                    chunked = true;
                }
            }
        }
        if l_end == rest.len() {
            break;
        }
        pos += l_end + 2;
    }
    Ok(Some(HttpHead {
        status,
        body_start: end + 4,
        content_length,
        chunked,
    }))
}

fn trim_ascii(mut s: &[u8]) -> &[u8] {
    while let Some((first, rest)) = s.split_first() {
        if first.is_ascii_whitespace() {
            s = rest;
        } else {
            break;
        }
    }
    while let Some((last, rest)) = s.split_last() {
        if last.is_ascii_whitespace() {
            s = rest;
        } else {
            break;
        }
    }
    s
}

/// Decode chunked transfer encoding from `raw` into `out`.
/// Returns Some(decoded_len) only when the 0-size terminating chunk is seen.
fn decode_chunked(raw: &[u8], out: &mut [u8]) -> Result<Option<usize>, Error> {
    let mut pos = 0usize;
    let mut written = 0usize;
    loop {
        let Some(l_end) = find_subslice(&raw[pos..], b"\r\n") else { return Ok(None) };
        let size_line = &raw[pos..pos + l_end];
        // Ignore chunk extensions after ';'
        let hex_part = match size_line.iter().position(|b| *b == b';') {
            Some(semi) => &size_line[..semi],
            None => size_line,
        };
        let hex_str = trim_ascii(hex_part);
        if hex_str.is_empty() || hex_str.len() > 8 || !hex_str.iter().all(|c| c.is_ascii_hexdigit()) {
            return Err(Error::BadChunk);
        }
        let hex_str = core::str::from_utf8(hex_str).map_err(|_| Error::BadChunk)?;
        let size = usize::from_str_radix(hex_str, 16).map_err(|_| Error::BadChunk)?;
        pos += l_end + 2;
        if size == 0 {
            // Optional trailer lines ending with blank line (or immediate CRLF).
            if pos + 2 <= raw.len() && &raw[pos..pos + 2] == b"\r\n" {
                return Ok(Some(written));
            }
            if find_subslice(&raw[pos..], b"\r\n\r\n").is_some() {
                return Ok(Some(written));
            }
            return Ok(None);
        }
        if pos + size + 2 > raw.len() {
            return Ok(None); // incomplete chunk data
        }
        if written + size > out.len() {
            return Err(Error::BodyTooBig);
        }
        out[written..written + size].copy_from_slice(&raw[pos..pos + size]);
        written += size;
        pos += size;
        if &raw[pos..pos + 2] != b"\r\n" {
            return Err(Error::BadChunk);
        }
        pos += 2;
    }
}

/// Full HTTP session binding request/response parsing to a `TcpConnection`.
pub struct HttpSession {
    pub conn: TcpConnection,
    pub head: Option<HttpHead>,
    req: [u8; 1024],
    req_len: usize,
    raw: [u8; MAX_RAW],
    raw_len: usize,
    body: [u8; MAX_BODY],
    body_len: usize,
    pub done: bool,
}

impl HttpSession {
    pub fn start(
        local_ip: Ipv4Addr,
        local_port: u16,
        remote_ip: Ipv4Addr,
        remote_port: u16,
        iss: u32,
        method: &str,
        host: &str,
        path: &str,
        out_syn: &mut [u8],
    ) -> Result<Self, Error> {
        let mut tmp = [0u8; 1024];
        let req_len = build_request(method, host, remote_port, path, &[], &mut tmp)?;
        let (conn, _syn_n) = TcpConnection::connect(local_ip, local_port, remote_ip, remote_port, iss, out_syn)
            .ok_or(Error::ConnectionClosed)?;
        Ok(Self {
            conn,
            head: None,
            req: {
                let mut r = [0u8; 1024];
                r[..req_len].copy_from_slice(&tmp[..req_len]);
                r
            },
            req_len,
            raw: [0u8; MAX_RAW],
            raw_len: 0,
            body: [0u8; MAX_BODY],
            body_len: 0,
            done: false,
        })
    }

    /// Body bytes once `done` is true (or partial body while receiving).
    pub fn body(&self) -> &[u8] {
        &self.body[..self.body_len]
    }

    pub fn status(&self) -> Option<u16> {
        self.head.map(|h| h.status)
    }

    fn try_complete(&mut self, tcp_closed: bool) -> Result<bool, Error> {
        let Some(h) = self.head else { return Ok(false) };
        let raw_body = &self.raw[h.body_start..self.raw_len];
        if h.chunked {
            if let Some(n) = decode_chunked(raw_body, &mut self.body)? {
                self.body_len = n;
                self.done = true;
                return Ok(true);
            }
            return Ok(false);
        }
        if let Some(cl) = h.content_length {
            if raw_body.len() >= cl {
                if cl > self.body.len() {
                    return Err(Error::BodyTooBig);
                }
                self.body[..cl].copy_from_slice(&raw_body[..cl]);
                self.body_len = cl;
                self.done = true;
                return Ok(true);
            }
            return Ok(false);
        }
        // Close-delimited body
        if tcp_closed {
            self.body_len = raw_body.len().min(self.body.len());
            self.body[..self.body_len].copy_from_slice(&raw_body[..self.body_len]);
            self.done = true;
            return Ok(true);
        }
        Ok(false)
    }

    /// Feed an incoming TCP segment; writes any response segment into `out`.
    pub fn on_segment(&mut self, seg: &TcpSegment, data: &[u8], out: &mut [u8]) -> Progress {
        // Peek close state before on_segment mutates it
        let will_close_on_rst = (seg.flags & super::tcp::RST) != 0;
        let (ev, tx_n) = self.conn.on_segment(seg, data, out, &mut self.raw[self.raw_len..]);
        if self.raw_len + 0 > self.raw.len() {
            return Progress::Failed(Error::BodyTooBig);
        }
        if let Event::Data(n) = ev {
            self.raw_len += n;
            if self.head.is_none() {
                match parse_head(&self.raw[..self.raw_len]) {
                    Ok(Some(h)) => self.head = Some(h),
                    Ok(None) => {}
                    Err(e) => {
                        self.done = false;
                        return Progress::Failed(e);
                    }
                }
            }
            if self.head.is_some() {
                match self.try_complete(false) {
                    Ok(true) => return Progress::Done,
                    Err(e) => return Progress::Failed(e),
                    _ => {}
                }
            }
            return Progress::Receiving;
        }
        if self.done {
            return Progress::Done;
        }
        match self.conn.state {
            crate::net::tcp::State::Established => {
                if let Event::Connected = ev {
                    return match self.conn.send_data(&self.req[..self.req_len], out) {
                        Some(_n) => {
                            // send_data already wrote into out; ignore ack from on_segment
                            let _ = tx_n;
                            Progress::RequestSent
                        }
                        None => Progress::Failed(Error::ConnectionClosed),
                    };
                }
                Progress::TcpConnecting
            }
            super::tcp::State::Closed if self.raw_len > 0 || will_close_on_rst => {
                // Peer closed TCP: try EOF-delimited completion
                let was_closewait = self.conn.state == super::tcp::State::CloseWait;
                if !will_close_on_rst {
                    match self.try_complete(true) {
                        Ok(true) => return Progress::Done,
                        Ok(false) => {}
                        Err(e) => return Progress::Failed(e),
                    }
                }
                let _ = was_closewait;
                Progress::Failed(Error::ConnectionClosed)
            }
            super::tcp::State::CloseWait => {
                match self.try_complete(true) {
                    Ok(true) => Progress::Done,
                    Ok(false) => Progress::Failed(Error::ConnectionClosed),
                    Err(e) => Progress::Failed(e),
                }
            }
            _ => Progress::TcpConnecting,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::ipv4::{Ipv4Header, PROTO_TCP};

    fn make_client_session() -> (HttpSession, Ipv4Addr, Ipv4Addr, [u8; 256]) {
        let cip = Ipv4Addr::new(192, 168, 1, 2);
        let sip = Ipv4Addr::new(192, 168, 1, 1);
        let mut syn_out = [0u8; 256];
        let s = HttpSession::start(cip, 50000, sip, 80, 1000, "GET", "example.com", "/api/v1/status", &mut syn_out).unwrap();
        (s, cip, sip, syn_out)
    }

    fn server_seg(sip: Ipv4Addr, cip: Ipv4Addr, seq: u32, ack: u32, flags: u8, payload: &[u8]) -> Vec<u8> {
        let mut buf = vec![0u8; 1024];
        let n = TcpSegment { src_port: 80, dst_port: 50000, seq, ack, flags, window: 4096 }
            .build(sip, cip, payload, &mut buf).unwrap();
        buf.truncate(n);
        buf
    }

    fn feed(sess: &mut HttpSession, cip: Ipv4Addr, sip: Ipv4Addr, bytes: &[u8]) -> Progress {
        let (seg, pl) = TcpSegment::parse(sip, cip, bytes).unwrap();
        let mut out = [0u8; 1024];
        sess.on_segment(&seg, pl, &mut out)
    }

    #[test]
    fn http_request_builder_variants() {
        let mut b = [0u8; 512];
        let n = build_request("GET", "example.com", 80, "/", &[], &mut b).unwrap();
        assert_eq!(&b[..n], b"GET / HTTP/1.1\r\nHost: example.com\r\nConnection: close\r\n\r\n");
        let n = build_request("GET", "example.com", 8080, "/x?a=1", &[], &mut b).unwrap();
        assert!(core::str::from_utf8(&b[..n]).unwrap().contains("Host: example.com:8080\r\n"));
        assert!(build_request("get", "example.com", 80, "/", &[], &mut b).is_err());
        assert!(build_request("GET", "example.com", 80, "no-slash", &[], &mut b).is_err());
    }

    #[test]
    fn http_content_length_in_two_segments_and_chunked_and_eof() {
        // --- Content-Length delivered in two TCP segments ---
        let (mut sess, cip, sip, _) = make_client_session();
        let synack = server_seg(sip, cip, 5000, 1001, super::super::tcp::SYN | super::super::tcp::ACK, &[]);
        assert_eq!(feed(&mut sess, cip, sip, &synack), Progress::RequestSent);
        assert_eq!(sess.conn.state, crate::net::tcp::State::Established);

        // Client request payload was put in `out` by send_data inside on_segment;
        // verify via conn.snd_nxt advance.
        assert!(sess.conn.snd_nxt > 1001);

        let body_text = b"{\"ok\":true}";
        let full = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            body_text.len()
        );
        let part1 = format!("{full}{}", &core::str::from_utf8(body_text).unwrap()[..4]);
        let part2 = &core::str::from_utf8(body_text).unwrap()[4..];

        let s1 = server_seg(sip, cip, 5001, sess.conn.snd_nxt, super::super::tcp::PSH | super::super::tcp::ACK, part1.as_bytes());
        assert_eq!(feed(&mut sess, cip, sip, &s1), Progress::Receiving);
        assert!(!sess.done);

        let s2 = server_seg(sip, cip, 5001 + part1.len() as u32, sess.conn.snd_nxt, super::super::tcp::PSH | super::super::tcp::ACK, part2.as_bytes());
        assert_eq!(feed(&mut sess, cip, sip, &s2), Progress::Done);
        assert_eq!(sess.status(), Some(200));
        assert_eq!(sess.body(), body_text);

        // --- Chunked encoding ---
        let (mut cs, cip2, sip2, _) = make_client_session();
        let sa = server_seg(sip2, cip2, 9000, 1001, super::super::tcp::SYN | super::super::tcp::ACK, &[]);
        assert_eq!(feed(&mut cs, cip2, sip2, &sa), Progress::RequestSent);
        let chunked_body = b"5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        let head = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
        let mut all = head.to_vec();
        all.extend_from_slice(chunked_body);
        let s = server_seg(sip2, cip2, 9001, cs.conn.snd_nxt, super::super::tcp::PSH | super::super::tcp::ACK, &all);
        assert_eq!(feed(&mut cs, cip2, sip2, &s), Progress::Done);
        assert_eq!(cs.body(), b"hello world");

        // --- EOF-delimited response (no Content-Length) closed with FIN ---
        let (mut es, cip3, sip3, _) = make_client_session();
        let sa = server_seg(sip3, cip3, 700, 1001, super::super::tcp::SYN | super::super::tcp::ACK, &[]);
        feed(&mut es, cip3, sip3, &sa);
        let e_head = b"HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\nnot found";
        let s = server_seg(sip3, cip3, 701, es.conn.snd_nxt, super::super::tcp::PSH | super::super::tcp::ACK, e_head);
        feed(&mut es, cip3, sip3, &s);
        assert!(!es.done);
        let fin = server_seg(sip3, cip3, 701 + e_head.len() as u32, es.conn.snd_nxt, super::super::tcp::FIN | super::super::tcp::ACK, &[]);
        let pr = feed(&mut es, cip3, sip3, &fin);
        assert_eq!(pr, Progress::Done);
        assert_eq!(es.status(), Some(404));
        assert_eq!(es.body(), b"not found");
    }

    #[test]
    fn dns_then_http_end_to_end() {
        use crate::net::dns::{build_query, parse_a_response};
        // 1. Build DNS query for example.com, then simulate resolver reply.
        let mut q = [0u8; 256];
        let qn = build_query(0x4242, "example.com", crate::net::dns::QTYPE_A, &mut q).unwrap();
        assert!(qn > 20);
        // Resolver response: header + question (pointer 0xC00C) + one A record.
        let mut resp = Vec::new();
        resp.extend_from_slice(&0x4242u16.to_be_bytes());
        resp.extend_from_slice(&0x8180u16.to_be_bytes());
        resp.extend_from_slice(&1u16.to_be_bytes());
        resp.extend_from_slice(&1u16.to_be_bytes());
        resp.extend_from_slice(&0u16.to_be_bytes());
        resp.extend_from_slice(&0u16.to_be_bytes());
        resp.extend_from_slice(&[7, b'e', b'x', b'a', b'm', b'p', b'l', b'e', 3, b'c', b'o', b'm', 0]); // "example.com" at offset 12
        resp.extend_from_slice(&[0, 1, 0, 1]); // QTYPE A, QCLASS IN
        resp.extend_from_slice(&0xc00cu16.to_be_bytes());
        resp.extend_from_slice(&[0, 1, 0, 1]); // TYPE A, CLASS IN
        resp.extend_from_slice(&60u32.to_be_bytes());
        resp.extend_from_slice(&4u16.to_be_bytes());
        resp.extend_from_slice(&[93, 184, 216, 34]);
        let ans = parse_a_response(&resp, 0x4242).unwrap();
        let server_ip = ans.first().unwrap();
        assert_eq!(server_ip, Ipv4Addr::new(93, 184, 216, 34));

        // 2. Open HTTP session to resolved IP.
        let cip = Ipv4Addr::new(192, 168, 1, 5);
        let mut syn_buf = [0u8; 256];
        let mut sess = HttpSession::start(cip, 41000, server_ip, 80, 42, "GET", "example.com", "/hello", &mut syn_buf).unwrap();
        // Note dst_port in server_seg helper is fixed 50000; craft custom segment instead.
        let mut sbuf = [0u8; 512];
        let n = TcpSegment { src_port: 80, dst_port: 41000, seq: 100, ack: 43, flags: crate::net::tcp::SYN | crate::net::tcp::ACK, window: 4096 }.build(server_ip, cip, &[], &mut sbuf).unwrap();
        assert_eq!(feed(&mut sess, cip, server_ip, &sbuf[..n]), Progress::RequestSent);
        assert_eq!(sess.conn.remote_port, 80);

        let payload = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello";
        let n = TcpSegment { src_port: 80, dst_port: 41000, seq: 101, ack: sess.conn.snd_nxt, flags: crate::net::tcp::PSH | crate::net::tcp::ACK, window: 4096 }.build(server_ip, cip, payload, &mut sbuf).unwrap();
        assert_eq!(feed(&mut sess, cip, server_ip, &sbuf[..n]), Progress::Done);
        assert_eq!(sess.body(), b"hello");
    }
}
