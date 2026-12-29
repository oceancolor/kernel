//! DNS message encode/decode and minimal A-record resolver (RFC 1035).

use super::ipv4::Ipv4Addr;

pub const QTYPE_A: u16 = 1;
pub const QCLASS_IN: u16 = 1;
pub const DNS_PORT: u16 = 53;

const TYPE_CNAME: u16 = 5;
const TYPE_A: u16 = 1;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    TooShort,
    BadId,
    NotResponse,
    Rcode(u8),
    BadName,
    BadPacket,
    BufferTooSmall,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DnsAnswer {
    pub count: usize, // number of A records stored in `addrs`
    pub addrs: [Ipv4Addr; 4],
    pub ttl: u32,
}

impl DnsAnswer {
    pub fn first(&self) -> Option<Ipv4Addr> {
        if self.count > 0 {
            Some(self.addrs[0])
        } else {
            None
        }
    }
}

/// Encode a dotted hostname into uncompressed DNS labels.
fn encode_name(name: &str, out: &mut [u8]) -> Result<usize, Error> {
    if name.is_empty() || name.len() > 253 || !name.is_ascii() {
        return Err(Error::BadName);
    }
    let mut pos = 0usize;
    for label in name.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(Error::BadName);
        }
        if label.starts_with('-') || label.ends_with('-')
            || !label.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        {
            return Err(Error::BadName);
        }
        if pos + 1 + label.len() > out.len() {
            return Err(Error::BufferTooSmall);
        }
        out[pos] = label.len() as u8;
        out[pos + 1..pos + 1 + label.len()].copy_from_slice(label.as_bytes());
        pos += 1 + label.len();
    }
    if pos >= out.len() {
        return Err(Error::BufferTooSmall);
    }
    out[pos] = 0; // root label
    Ok(pos + 1)
}

/// Decode a possibly-compressed domain name into `out` (ASCII with dots).
/// Returns the offset immediately AFTER the name's first occurrence in `buf`.
pub fn read_name(buf: &[u8], start: usize, out: &mut [u8]) -> Result<usize, Error> {
    if start >= buf.len() {
        return Err(Error::BadName);
    }
    let mut pos = start;
    let mut end_off = None;
    let mut out_pos = 0usize;
    let mut jumps = 0;
    loop {
        if pos >= buf.len() {
            return Err(Error::BadName);
        }
        let len = buf[pos] as usize;
        if len & 0xc0 == 0xc0 {
            if pos + 1 >= buf.len() {
                return Err(Error::BadName);
            }
            let ptr = ((len & 0x3f) << 8) | buf[pos + 1] as usize;
            if ptr >= buf.len() {
                return Err(Error::BadName);
            }
            if end_off.is_none() {
                end_off = Some(pos + 2);
            }
            jumps += 1;
            if jumps > 16 {
                return Err(Error::BadName); // pointer loop protection
            }
            pos = ptr;
            continue;
        }
        if len == 0 {
            if out_pos == 0 {
                // root name only valid for non-question names; allow empty
            } else {
                out_pos -= 1; // drop trailing dot
            }
            return Ok(end_off.unwrap_or(pos + 1));
        }
        if len > 63 || pos + 1 + len > buf.len() || out_pos + len + 1 > out.len() {
            return Err(Error::BadName);
        }
        if out_pos != 0 {
            out[out_pos] = b'.';
            out_pos += 1;
        }
        out[out_pos..out_pos + len].copy_from_slice(&buf[pos + 1..pos + 1 + len]);
        out_pos += len;
        pos += 1 + len;
    }
}

/// Build a standard recursive A query (QDCOUNT=1).
pub fn build_query(id: u16, hostname: &str, qtype: u16, out: &mut [u8]) -> Result<usize, Error> {
    let mut labels = [0u8; 256];
    let n = encode_name(hostname, &mut labels)?;
    if out.len() < 12 + n + 4 {
        return Err(Error::BufferTooSmall);
    }
    out[..12].fill(0);
    out[0..2].copy_from_slice(&id.to_be_bytes());
    out[2..4].copy_from_slice(&0x0100u16.to_be_bytes()); // QR=0, RD=1
    out[4..6].copy_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
    out[12..12 + n].copy_from_slice(&labels[..n]);
    let pos = 12 + n;
    out[pos..pos + 2].copy_from_slice(&qtype.to_be_bytes());
    out[pos + 2..pos + 4].copy_from_slice(&QCLASS_IN.to_be_bytes());
    Ok(pos + 4)
}

/// Parse a DNS response for `expected_id` (A query) and extract A records.
pub fn parse_a_response(buf: &[u8], expected_id: u16) -> Result<DnsAnswer, Error> {
    if buf.len() < 12 {
        return Err(Error::TooShort);
    }
    let id = u16::from_be_bytes([buf[0], buf[1]]);
    if id != expected_id {
        return Err(Error::BadId);
    }
    let flags = u16::from_be_bytes([buf[2], buf[3]]);
    if (flags & 0x8000) == 0 {
        return Err(Error::NotResponse);
    }
    let rcode = (flags & 0x000f) as u8;
    if rcode != 0 {
        return Err(Error::Rcode(rcode));
    }
    let qdcount = u16::from_be_bytes([buf[4], buf[5]]) as usize;
    let ancount = u16::from_be_bytes([buf[6], buf[7]]) as usize;
    if qdcount == 0 || ancount == 0 {
        return Err(Error::BadPacket);
    }

    let mut scratch = [0u8; 260];
    let mut pos = 12;
    for _ in 0..qdcount {
        let next = read_name(buf, pos, &mut scratch)?;
        if next + 4 > buf.len() {
            return Err(Error::BadPacket);
        }
        pos = next + 4; // QTYPE + QCLASS
    }

    let mut answer = DnsAnswer { count: 0, addrs: [Ipv4Addr::UNSPECIFIED; 4], ttl: 0 };
    for _ in 0..ancount {
        let next = read_name(buf, pos, &mut scratch)?;
        if next + 10 > buf.len() {
            return Err(Error::BadPacket);
        }
        let rtype = u16::from_be_bytes([buf[next], buf[next + 1]]);
        let _rclass = u16::from_be_bytes([buf[next + 2], buf[next + 3]]);
        let ttl = u32::from_be_bytes([buf[next + 4], buf[next + 5], buf[next + 6], buf[next + 7]]);
        let rdlen = u16::from_be_bytes([buf[next + 8], buf[next + 9]]) as usize;
        let rdata_start = next + 10;
        if rdata_start + rdlen > buf.len() {
            return Err(Error::BadPacket);
        }
        if rtype == TYPE_A && rdlen == 4 {
            if answer.count < 4 {
                answer.addrs[answer.count] =
                    Ipv4Addr([buf[rdata_start], buf[rdata_start + 1], buf[rdata_start + 2], buf[rdata_start + 3]]);
                answer.count += 1;
                answer.ttl = ttl;
            }
        } else if rtype == TYPE_CNAME {
            // Skip CNAME target (already accounted in rdlen); A records follow.
        }
        pos = rdata_start + rdlen;
    }
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_labels(name: &str, out: &mut Vec<u8>) {
        for l in name.split('.') {
            out.push(l.len() as u8);
            out.extend_from_slice(l.as_bytes());
        }
        out.push(0);
    }

    #[test]
    fn dns_query_and_compressed_response() {
        let mut q = [0u8; 512];
        let _qn = build_query(0x1234, "www.example.com", QTYPE_A, &mut q).unwrap();
        assert_eq!(&q[0..2], &[0x12, 0x34]);
        assert_eq!(q[12], 3);
        assert_eq!(&q[13..16], b"www");

        // Build a compressed response: header + question + CNAME + A + A
        let mut r = Vec::new();
        r.extend_from_slice(&0x1234u16.to_be_bytes());
        r.extend_from_slice(&0x8180u16.to_be_bytes()); // QR=1, RD=1, RA=1, RCODE=0
        r.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT
        r.extend_from_slice(&3u16.to_be_bytes()); // ANCOUNT=3
        r.extend_from_slice(&0u16.to_be_bytes());
        r.extend_from_slice(&0u16.to_be_bytes());

        // Question: copy labels from query
        push_labels("www.example.com", &mut r);
        r.extend_from_slice(&QTYPE_A.to_be_bytes());
        r.extend_from_slice(&QCLASS_IN.to_be_bytes());

        // Answer 1: CNAME "alias" pointing to "www.example.com" (name ptr to 0xC00C)
        r.extend_from_slice(&0xc00cu16.to_be_bytes());
        r.extend_from_slice(&TYPE_CNAME.to_be_bytes());
        r.extend_from_slice(&QCLASS_IN.to_be_bytes());
        r.extend_from_slice(&300u32.to_be_bytes());
        // CNAME rdata: "cdn.example.com"
        let mut cname = Vec::new();
        push_labels("cdn", &mut cname);
        cname.extend_from_slice(&0xc010u16.to_be_bytes()); // pointer to "example" label at offset 12+4=16 (0x10)
        let rd_off = r.len();
        r.extend_from_slice(&(cname.len() as u16).to_be_bytes());
        r.extend_from_slice(&cname);

        // Answer 2: A for CNAME target using pointer to rdata name
        r.extend_from_slice(&((0xc000 | rd_off) as u16).to_be_bytes());
        r.extend_from_slice(&TYPE_A.to_be_bytes());
        r.extend_from_slice(&QCLASS_IN.to_be_bytes());
        r.extend_from_slice(&300u32.to_be_bytes());
        r.extend_from_slice(&4u16.to_be_bytes());
        r.extend_from_slice(&[93, 184, 216, 34]);

        // Answer 3: second A with compression pointer to 0xC00C
        r.extend_from_slice(&0xc00cu16.to_be_bytes());
        r.extend_from_slice(&TYPE_A.to_be_bytes());
        r.extend_from_slice(&QCLASS_IN.to_be_bytes());
        r.extend_from_slice(&300u32.to_be_bytes());
        r.extend_from_slice(&4u16.to_be_bytes());
        r.extend_from_slice(&[93, 184, 216, 35]);

        let ans = parse_a_response(&r, 0x1234).unwrap();
        assert_eq!(ans.count, 2);
        assert_eq!(ans.ttl, 300);
        assert_eq!(ans.first(), Some(Ipv4Addr::new(93, 184, 216, 34)));
        assert_eq!(ans.addrs[1], Ipv4Addr::new(93, 184, 216, 35));
        let mut namebuf = [0u8; 260];
        // Decompress CNAME name pointer (0xC00C -> offset 12)
        let next = read_name(&r, 12, &mut namebuf).unwrap();
        assert_eq!(&namebuf[..15], b"www.example.com");
        assert_eq!(next, 29);
    }

    #[test]
    fn dns_rejects_bad_id_nxdomain_and_pointer_loops() {
        let mut q = [0u8; 512];
        let qn = build_query(7, "example.org", QTYPE_A, &mut q).unwrap();
        let mut resp = q[..qn].to_vec();
        resp[2] = 0x81;
        resp[3] = 3; // RCODE = NXDOMAIN
        assert_eq!(parse_a_response(&resp, 7), Err(Error::Rcode(3)));
        assert_eq!(parse_a_response(&resp, 8), Err(Error::BadId));

        // Self-pointing compression pointer -> rejected without infinite loop
        // Offset 12 contains a pointer to itself (0xC00C).
        let mut loop_msg = vec![0u8; 12];
        loop_msg.extend_from_slice(&0xc00cu16.to_be_bytes());
        let mut namebuf = [0u8; 260];
        assert_eq!(read_name(&loop_msg, 12, &mut namebuf), Err(Error::BadName));

        // Invalid hostname queries rejected
        assert!(build_query(1, "", QTYPE_A, &mut q).is_err());
        assert!(build_query(1, "bad..name", QTYPE_A, &mut q).is_err());
        assert!(build_query(1, "bad name.com", QTYPE_A, &mut q).is_err());
        assert!(build_query(1, "ex_ample!.com", QTYPE_A, &mut q).is_err());
    }
}
