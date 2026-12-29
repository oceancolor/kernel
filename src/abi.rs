//! Structured agent tool-call ABI (line-oriented, zero-allocation, strict).
//!
//! Wire format (host/LLM -> kernel): `C:<cap_id>:<op>:<arg>\n`
//!   op = R (read), W (write), X (configure)
//! Kernel -> host: `OK:<u32>\n` or `ER:<CODE>\n`
//!
//! The caller identity is NEVER taken from the wire; it comes from the
//! scheduler so an agent cannot impersonate another task's capabilities.

use crate::broker::{Error as BrokerError, Op};

pub const MAX_FRAME: usize = 32;
pub const MAX_RESPONSE: usize = 24;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Call {
    pub cap_id: u16,
    pub op: Op,
    pub arg: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ParseError {
    TooLong,
    Malformed,
    BadCap,
    UnknownOp,
    BadArg,
}

pub fn parse_call(frame: &[u8]) -> Result<Call, ParseError> {
    if frame.len() > MAX_FRAME || frame.last() != Some(&b'\n') {
        return Err(ParseError::TooLong);
    }
    let body = &frame[..frame.len() - 1];
    if body.len() < 7 || body[0] != b'C' || body[1] != b':' {
        return Err(ParseError::Malformed);
    }
    let mut fields = body[2..].split(|&b| b == b':');
    let cap = fields.next().ok_or(ParseError::Malformed)?;
    let op = fields.next().ok_or(ParseError::Malformed)?;
    let arg = fields.next().ok_or(ParseError::Malformed)?;
    if fields.next().is_some() {
        return Err(ParseError::Malformed);
    }
    let cap_id = parse_u32(cap).ok_or(ParseError::BadCap)?;
    if cap_id == 0 || cap_id > u16::MAX as u32 {
        return Err(ParseError::BadCap);
    }
    let op = match op {
        b"R" => Op::Read,
        b"W" => Op::Write,
        b"X" => Op::Configure,
        _ => return Err(ParseError::UnknownOp),
    };
    let arg = parse_u32(arg).ok_or(ParseError::BadArg)?;
    Ok(Call { cap_id: cap_id as u16, op, arg })
}

fn parse_u32(s: &[u8]) -> Option<u32> {
    if s.is_empty() || s.len() > 10 {
        return None;
    }
    let mut v = 0u32;
    for &b in s {
        if !b.is_ascii_digit() {
            return None;
        }
        v = v.checked_mul(10)?.checked_add((b - b'0') as u32)?;
    }
    Some(v)
}

pub fn encode_response(result: Result<u32, BrokerError>, out: &mut [u8; MAX_RESPONSE]) -> &str {
    let mut n;
    match result {
        Ok(v) => {
            out[..3].copy_from_slice(b"OK:");
            n = 3;
            n += write_u32(v, &mut out[n..]);
        }
        Err(e) => {
            out[..3].copy_from_slice(b"ER:");
            n = 3;
            let code: &[u8] = match e {
                BrokerError::InvalidCap => b"CAP",
                BrokerError::Denied => b"DENY",
                BrokerError::RateLimited => b"RATE",
                BrokerError::BadArg => b"ARG",
                BrokerError::Unsupported => b"UNSUP",
                BrokerError::DryRun => b"DRY",
                BrokerError::InUse => b"INUSE",
            };
            out[n..n + code.len()].copy_from_slice(code);
            n += code.len();
        }
    }
    out[n] = b'\n';
    n += 1;
    core::str::from_utf8(&out[..n]).unwrap()
}

pub fn encode_parse_error(_e: ParseError, out: &mut [u8; MAX_RESPONSE]) -> &str {
    out[..9].copy_from_slice(b"ER:FRAME\n");
    core::str::from_utf8(&out[..9]).unwrap()
}

fn write_u32(mut v: u32, out: &mut [u8]) -> usize {
    let mut buf = [0u8; 10];
    let mut i = buf.len();
    if v == 0 {
        out[0] = b'0';
        return 1;
    }
    while v > 0 {
        i -= 1;
        buf[i] = b'0' + (v % 10) as u8;
        v /= 10;
    }
    let n = buf.len() - i;
    out[..n].copy_from_slice(&buf[i..]);
    n
}

/// Runtime invariant check, runnable both on the host and on the target.
pub fn selftest() -> bool {
    if parse_call(b"C:1:R:0\n") != Ok(Call { cap_id: 1, op: Op::Read, arg: 0 })
        || parse_call(b"C:65535:W:4294967295\n")
            != Ok(Call { cap_id: 65535, op: Op::Write, arg: u32::MAX })
        || parse_call(b"C:7:X:12\n") != Ok(Call { cap_id: 7, op: Op::Configure, arg: 12 })
    {
        return false;
    }
    let bad = [
        &b"C:1:R:0"[..],
        &b"X:1:R:0\n"[..],
        &b"C:0:R:0\n"[..],
        &b"C:65536:R:0\n"[..],
        &b"C:1:Z:0\n"[..],
        &b"C:1:R:-1\n"[..],
        &b"C:1:R:4294967296\n"[..],
        &b"C:1:R:0:extra\n"[..],
        &[b'C'; MAX_FRAME + 1][..],
    ];
    if bad.iter().any(|f| parse_call(f).is_ok()) {
        return false;
    }
    let mut out = [0u8; MAX_RESPONSE];
    if encode_response(Ok(0), &mut out) != "OK:0\n"
        || encode_response(Ok(4294967295), &mut out) != "OK:4294967295\n"
        || encode_response(Err(BrokerError::Denied), &mut out) != "ER:DENY\n"
        || encode_response(Err(BrokerError::RateLimited), &mut out) != "ER:RATE\n"
        || encode_response(Err(BrokerError::Unsupported), &mut out) != "ER:UNSUP\n"
        || encode_response(Err(BrokerError::InUse), &mut out) != "ER:INUSE\n"
        || encode_parse_error(ParseError::Malformed, &mut out) != "ER:FRAME\n"
    {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_frame_parsing_and_encoding() {
        assert!(selftest());
    }
}
