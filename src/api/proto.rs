//! Tiny protobuf wire-format reader/writer. No .proto files needed:
//! we only touch a handful of known field numbers.

use std::collections::HashMap;

#[derive(Debug, Clone)]
pub enum Value {
    Varint(u64),
    Fixed64(u64),
    Bytes(Vec<u8>),
    Fixed32(u32),
}

/// Last value seen for each field number (protobuf "last one wins").
pub type Fields = HashMap<u32, Value>;

fn read_varint(data: &[u8], pos: &mut usize) -> Option<u64> {
    let mut result = 0u64;
    let mut shift = 0;
    loop {
        let b = *data.get(*pos)?;
        *pos += 1;
        result |= ((b & 0x7f) as u64) << shift;
        if b & 0x80 == 0 {
            return Some(result);
        }
        shift += 7;
        if shift > 63 {
            return None;
        }
    }
}

pub fn decode(data: &[u8]) -> Fields {
    let mut out = Fields::new();
    let mut pos = 0;
    while pos < data.len() {
        let Some(tag) = read_varint(data, &mut pos) else { break };
        let field = (tag >> 3) as u32;
        let value = match tag & 7 {
            0 => match read_varint(data, &mut pos) {
                Some(v) => Value::Varint(v),
                None => break,
            },
            1 => {
                let Some(b) = data.get(pos..pos + 8) else { break };
                pos += 8;
                Value::Fixed64(u64::from_le_bytes(b.try_into().unwrap()))
            }
            2 => {
                let Some(len) = read_varint(data, &mut pos) else { break };
                let len = len as usize;
                let Some(b) = data.get(pos..pos + len) else { break };
                pos += len;
                Value::Bytes(b.to_vec())
            }
            5 => {
                let Some(b) = data.get(pos..pos + 4) else { break };
                pos += 4;
                Value::Fixed32(u32::from_le_bytes(b.try_into().unwrap()))
            }
            _ => break, // groups / unknown: stop parsing
        };
        out.insert(field, value);
    }
    out
}

pub trait FieldsExt {
    fn f64(&self, n: u32) -> Option<f64>;
    fn int(&self, n: u32) -> Option<i64>;
    fn msg(&self, n: u32) -> Option<Fields>;
}

impl FieldsExt for Fields {
    /// Reads a double or float field (whichever wire type the server used).
    fn f64(&self, n: u32) -> Option<f64> {
        match self.get(&n)? {
            Value::Fixed64(v) => Some(f64::from_bits(*v)),
            Value::Fixed32(v) => Some(f32::from_bits(*v) as f64),
            Value::Varint(v) => Some(*v as f64),
            _ => None,
        }
    }
    fn int(&self, n: u32) -> Option<i64> {
        match self.get(&n)? {
            Value::Varint(v) => Some(*v as i64),
            _ => None,
        }
    }
    fn msg(&self, n: u32) -> Option<Fields> {
        match self.get(&n)? {
            Value::Bytes(b) => Some(decode(b)),
            _ => None,
        }
    }
}

fn write_varint(out: &mut Vec<u8>, mut v: u64) {
    while v > 0x7f {
        out.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Encodes a message containing only string fields.
pub fn encode_strings(fields: &[(u32, &str)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (num, s) in fields {
        write_varint(&mut out, ((*num as u64) << 3) | 2);
        write_varint(&mut out, s.len() as u64);
        out.extend_from_slice(s.as_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_string() {
        let b = encode_strings(&[(2, "YSMYKEAE0RB000001")]);
        let f = decode(&b);
        match f.get(&2) {
            Some(Value::Bytes(v)) => assert_eq!(v, b"YSMYKEAE0RB000001"),
            _ => panic!(),
        }
    }

    #[test]
    fn double_and_enum() {
        // field 2 double 81.5, field 38 varint 2
        let mut b = vec![(2 << 3) | 1];
        b.extend_from_slice(&81.5f64.to_le_bytes());
        write_varint(&mut b, (38 << 3) as u64);
        b.push(2);
        let f = decode(&b);
        assert_eq!(f.f64(2), Some(81.5));
        assert_eq!(f.int(38), Some(2));
    }
}
