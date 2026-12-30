//! JSON tool-call parser -> capability-checked action list (`action::Action`).
//!
//! Accepts what LLMs commonly emit:
//!   1. A single object:  {"cap":3,"op":"W","arg":50,"delay":6}
//!   2. A JSON array:     [{"cap":3,...}, {"cap":6,...}]
//!   3. A wrapper object: {"think":"...","actions":[...]} (or "tool_calls")
//!   4. Markdown fenced:  ```json { ... } ``` or surrounding prose
//!
//! No heap, no alloc: strings are compared in-place (unescaping only common
//! escapes in-place into a small scratch key buffer). All capability checks
//! are left to `Broker` / `PlanRunner` (this module never touches hardware).

#![allow(dead_code)]

use crate::action::{Action, MAX_STEPS};
use crate::broker::{Broker, Op};

const DEFAULT_DELAY_TICKS: u32 = 4;
const TICK_MS: u32 = 16; // ~16 ms per broker tick on target

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ParseError {
    Empty,
    NoJsonFound,
    Malformed,
    MissingField(&'static str),
    InvalidField(&'static str),
    TooManySteps,
    TrailingIncomplete,
}

struct Cursor<'a> {
    s: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.s.len() && self.s[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.s.get(self.pos).copied()
    }

    fn eat(&mut self, b: u8) -> bool {
        if self.peek() == Some(b) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    /// Parse a JSON string token and return its raw (possibly escaped) slice.
    fn parse_string_raw(&mut self) -> Result<&'a [u8], ParseError> {
        if !self.eat(b'"') {
            return Err(ParseError::Malformed);
        }
        let start = self.pos;
        while self.pos < self.s.len() {
            let c = self.s[self.pos];
            if c == b'\\' {
                self.pos += 2; // skip escape + escaped char (utf8 safe enough for keys)
                continue;
            }
            if c == b'"' {
                let slice = &self.s[start..self.pos];
                self.pos += 1;
                return Ok(slice);
            }
            self.pos += 1;
        }
        Err(ParseError::Malformed)
    }

    fn str_equals(raw: &[u8], key: &str) -> bool {
        if !raw.contains(&b'\\') {
            return raw == key.as_bytes();
        }
        // Handle simple \uXXXX only for ASCII letters / basic escapes
        let mut kpos = 0usize;
        let kb = key.as_bytes();
        let mut i = 0usize;
        while i < raw.len() {
            if kpos >= kb.len() {
                return false;
            }
            if raw[i] == b'\\' && i + 1 < raw.len() {
                match raw[i + 1] {
                    b'"' if kb[kpos] == b'"' => { i += 2; kpos += 1; }
                    b'\\' if kb[kpos] == b'\\' => { i += 2; kpos += 1; }
                    _ => return false,
                }
            } else {
                if raw[i] != kb[kpos] {
                    return false;
                }
                i += 1;
                kpos += 1;
            }
        }
        kpos == kb.len()
    }

    fn parse_u32(&mut self) -> Result<u32, ParseError> {
        self.skip_ws();
        let start = self.pos;
        while self.pos < self.s.len() && self.s[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        if start == self.pos {
            return Err(ParseError::InvalidField("expected non-negative integer"));
        }
        let s = core::str::from_utf8(&self.s[start..self.pos]).map_err(|_| ParseError::Malformed)?;
        s.parse::<u32>().map_err(|_| ParseError::InvalidField("u32 overflow"))
    }

    fn skip_value(&mut self) -> Result<(), ParseError> {
        match self.peek().ok_or(ParseError::Malformed)? {
            b'"' => {
                self.parse_string_raw()?;
                Ok(())
            }
            b'{' => {
                self.pos += 1;
                if self.eat(b'}') {
                    return Ok(());
                }
                loop {
                    self.parse_string_raw()?;
                    if !self.eat(b':') {
                        return Err(ParseError::Malformed);
                    }
                    self.skip_value()?;
                    if self.eat(b'}') {
                        return Ok(());
                    }
                    if !self.eat(b',') {
                        return Err(ParseError::Malformed);
                    }
                }
            }
            b'[' => {
                self.pos += 1;
                if self.eat(b']') {
                    return Ok(());
                }
                loop {
                    self.skip_value()?;
                    if self.eat(b']') {
                        return Ok(());
                    }
                    if !self.eat(b',') {
                        return Err(ParseError::Malformed);
                    }
                }
            }
            b't' | b'f' | b'n' => {
                for word in [b"true".as_slice(), b"false".as_slice(), b"null".as_slice()] {
                    if self.pos + word.len() <= self.s.len() && &self.s[self.pos..self.pos + word.len()] == word {
                        self.pos += word.len();
                        return Ok(());
                    }
                }
                Err(ParseError::Malformed)
            }
            b'-' | b'0'..=b'9' => {
                if self.s[self.pos] == b'-' {
                    self.pos += 1;
                }
                let start = self.pos;
                while self.pos < self.s.len() && (self.s[self.pos].is_ascii_digit() || self.s[self.pos] == b'.' || self.s[self.pos] == b'e' || self.s[self.pos] == b'E' || self.s[self.pos] == b'+' || self.s[self.pos] == b'-') {
                    self.pos += 1;
                }
                if start == self.pos { Err(ParseError::Malformed) } else { Ok(()) }
            }
            _ => Err(ParseError::Malformed),
        }
    }
}

fn parse_op(raw: &[u8]) -> Result<Op, ParseError> {
    if Cursor::str_equals(raw, "W") || Cursor::str_equals(raw, "write") {
        Ok(Op::Write)
    } else if Cursor::str_equals(raw, "R") || Cursor::str_equals(raw, "read") {
        Ok(Op::Read)
    } else if Cursor::str_equals(raw, "X") || Cursor::str_equals(raw, "configure") || Cursor::str_equals(raw, "C") {
        Ok(Op::Configure)
    } else {
        Err(ParseError::InvalidField("op must be R, W or X"))
    }
}

/// Parse one `{ "cap":..., "op":..., "arg":..., "delay":... }` object into an Action.
fn parse_action_obj(c: &mut Cursor) -> Result<Action, ParseError> {
    if !c.eat(b'{') {
        return Err(ParseError::Malformed);
    }
    let mut cap: Option<u16> = None;
    let mut op: Option<Op> = None;
    let mut arg: Option<u32> = None;
    let mut delay: u32 = DEFAULT_DELAY_TICKS;

    if c.eat(b'}') {
        return Err(ParseError::MissingField("cap/op/arg"));
    }
    loop {
        let key = c.parse_string_raw()?;
        if !c.eat(b':') {
            return Err(ParseError::Malformed);
        }
        if Cursor::str_equals(key, "cap") {
            let v = c.parse_u32()?;
            if v > u16::MAX as u32 {
                return Err(ParseError::InvalidField("cap out of u16 range"));
            }
            cap = Some(v as u16);
        } else if Cursor::str_equals(key, "op") {
            let r = c.parse_string_raw()?;
            op = Some(parse_op(r)?);
        } else if Cursor::str_equals(key, "arg") {
            arg = Some(c.parse_u32()?);
        } else if Cursor::str_equals(key, "delay") || Cursor::str_equals(key, "delay_ticks") {
            delay = c.parse_u32()?.max(1);
        } else if Cursor::str_equals(key, "delay_ms") {
            let ms = c.parse_u32()?;
            delay = ((ms * 1000 + TICK_MS * 500) / (TICK_MS * 1000)).max(1);
        } else {
            c.skip_value()?; // ignore unknown keys (e.g. "think", "reason")
        }
        if c.eat(b'}') {
            break;
        }
        if !c.eat(b',') {
            return Err(ParseError::Malformed);
        }
    }

    Ok(Action {
        cap: cap.ok_or(ParseError::MissingField("cap"))?,
        op: op.ok_or(ParseError::MissingField("op"))?,
        arg: arg.ok_or(ParseError::MissingField("arg"))?,
        delay_ticks: delay,
    })
}

fn parse_array(c: &mut Cursor, out: &mut [Action; MAX_STEPS], n: &mut usize) -> Result<(), ParseError> {
    if !c.eat(b'[') {
        return Err(ParseError::Malformed);
    }
    if c.eat(b']') {
        return Ok(());
    }
    loop {
        if *n >= MAX_STEPS {
            return Err(ParseError::TooManySteps);
        }
        parse_action_obj_or_nested(c, out, n)?;
        if c.eat(b']') {
            return Ok(());
        }
        if !c.eat(b',') {
            return Err(ParseError::Malformed);
        }
    }
}

fn parse_action_obj_or_nested(c: &mut Cursor, out: &mut [Action; MAX_STEPS], n: &mut usize) -> Result<(), ParseError> {
    // Peek keys: if the object has cap/op/arg, parse as Action; otherwise parse wrapper keys for "actions"/"tool_calls".
    let saved = c.pos;
    match parse_action_obj(c) {
        Ok(a) => {
            if *n >= MAX_STEPS {
                return Err(ParseError::TooManySteps);
            }
            out[*n] = a;
            *n += 1;
            Ok(())
        }
        Err(e) => {
            c.pos = saved;
            parse_wrapper_obj(c, out, n).map_err(|_| e)
        }
    }
}

fn parse_wrapper_obj(c: &mut Cursor, out: &mut [Action; MAX_STEPS], n: &mut usize) -> Result<(), ParseError> {
    if !c.eat(b'{') {
        return Err(ParseError::Malformed);
    }
    let mut found = false;
    if c.eat(b'}') {
        return Err(ParseError::Empty);
    }
    loop {
        let key = c.parse_string_raw()?;
        if !c.eat(b':') {
            return Err(ParseError::Malformed);
        }
        if Cursor::str_equals(key, "actions") || Cursor::str_equals(key, "tool_calls") || Cursor::str_equals(key, "calls") {
            parse_array(c, out, n)?;
            found = true;
        } else {
            c.skip_value()?;
        }
        if c.eat(b'}') {
            break;
        }
        if !c.eat(b',') {
            return Err(ParseError::Malformed);
        }
    }
    if found { Ok(()) } else { Err(ParseError::Empty) }
}

/// Parse LLM text output into an action array.
/// Returns the number of parsed actions (may be 0 only if input rejected).
pub fn parse_tool_json(input: &[u8], out: &mut [Action; MAX_STEPS]) -> Result<usize, ParseError> {
    if input.is_empty() {
        return Err(ParseError::Empty);
    }
    // Locate first '[' or '{' (skips prose and ```json fences before JSON)
    let start = input.iter().position(|b| *b == b'{' || *b == b'[').ok_or(ParseError::NoJsonFound)?;
    let mut c = Cursor { s: input, pos: start };
    let mut n = 0usize;

    if c.peek() == Some(b'[') {
        parse_array(&mut c, out, &mut n)?;
    } else {
        parse_action_obj_or_nested(&mut c, out, &mut n)?;
    }
    if n == 0 {
        return Err(ParseError::Empty);
    }
    Ok(n)
}

/// Execute parsed actions immediately through the capability-checked broker
/// (ignores timing delays; use `PlanRunner` when timed pacing is required).
pub fn execute_now(
    actions: &[Action],
    broker: &mut Broker,
    caller: u8,
) -> (u32, u32) {
    let mut ok = 0u32;
    let mut err = 0u32;
    for a in actions {
        match broker.call(a.cap, caller, a.op, a.arg) {
            Ok(_) => ok += 1,
            Err(_) => err += 1,
        }
    }
    (ok, err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cap::{Perm, Resource};

    fn run_parse(s: &str) -> Result<(usize, [Action; MAX_STEPS]), ParseError> {
        let mut out = [Action { cap: 0, op: Op::Read, arg: 0, delay_ticks: 1 }; MAX_STEPS];
        let n = parse_tool_json(s.as_bytes(), &mut out)?;
        Ok((n, out))
    }

    #[test]
    fn parses_object_array_wrapper_and_markdown() {
        // Single object
        let (n, a) = run_parse(r#"{"cap":3,"op":"W","arg":50,"delay":6}"#).unwrap();
        assert_eq!(n, 1);
        assert_eq!(a[0], Action { cap: 3, op: Op::Write, arg: 50, delay_ticks: 6 });

        // Markdown fence + wrapper with think string containing braces and quotes
        let md = "当然可以！\n```json\n{\"think\":\"先闪{一下}再 \\\"亮\\\"\",\"actions\":[{\"cap\":3,\"op\":\"write\",\"arg\":100,\"delay_ms\":320},{\"cap\":6,\"op\":\"x\",\"arg\":1000}]}\n```";
        let md_ok = md.replace("\"x\"", "\"X\"");
        let (n, a) = run_parse(&md_ok).unwrap();
        assert_eq!(n, 2);
        assert_eq!(a[0].op, Op::Write);
        assert_eq!(a[0].delay_ticks, 20); // 320ms / 16ms = 20 ticks
        assert_eq!(a[1].op, Op::Configure);

        // OpenAI-ish tool_calls wrapper with extra unknown metadata keys
        let (n, _) = run_parse(r#"{"tool_calls":[{"cap":4,"op":"X","arg":7},{"cap":4,"op":"W","arg":255000,"note":"red","extra":{"a":[1,2,true]}}],"id":42}"#).unwrap();
        assert_eq!(n, 2);
    }

    #[test]
    fn rejects_malformed_and_missing_fields() {
        assert_eq!(run_parse(""), Err(ParseError::Empty));
        assert!(run_parse("没有任何 JSON").is_err());
        assert!(run_parse(r#"{"cap":3,"op":"W"}"#).is_err()); // missing arg
        assert!(run_parse(r#"{"cap":70000,"op":"W","arg":1}"#).is_err()); // cap overflow
        assert!(run_parse(r#"{"cap":3,"op":"Z","arg":1}"#).is_err()); // bad op
        assert!(run_parse(r#"{"cap":3,"op":"W","arg":"50"}"#).is_err()); // string arg rejected (strict)
        assert!(run_parse(r#"{"think":"hi"}"#).is_err()); // no actions
        assert!(run_parse("{\"cap\":3,\"op\":\"W\",\"arg\":1").is_err()); // unclosed object
    }

    #[test]
    fn parsed_tool_calls_still_respect_broker_policy() {
        let mut b = Broker::new();
        let write = Perm::Write as u8;
        let all = (Perm::Read as u8) | write | (Perm::Configure as u8);
        let pwm_cap = b.grant(Resource::Pwm(0), 0, all).unwrap();
        let gpio_cap = b.grant(Resource::Gpio(3), 0, write).unwrap(); // write-only GPIO

        // Model asks: valid PWM duty + illegal GPIO read (not granted) + nonexistent cap 99 + bad arg 200
        let json = format!(
            r#"{{"actions":[{{"cap":{pwm_cap},"op":"W","arg":75}},{{"cap":{gpio_cap},"op":"R","arg":0}},{{"cap":99,"op":"W","arg":1}},{{"cap":{pwm_cap},"op":"W","arg":200}}]}}"#
        );
        let mut buf = [Action { cap: 0, op: Op::Read, arg: 0, delay_ticks: 1 }; MAX_STEPS];
        let n = parse_tool_json(json.as_bytes(), &mut buf).unwrap();
        assert_eq!(n, 4);
        let (ok, err) = execute_now(&buf[..n], &mut b, 0);
        assert_eq!(ok, 1); // only the valid PWM write succeeded
        assert_eq!(err, 3); // policy/range protections blocked the rest
    }
}
