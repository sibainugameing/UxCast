//! /info応答に必要な範囲だけのバイナリplist出力 (文字列はASCII、256要素未満)

use std::borrow::Cow;

pub enum Value {
    Int(u64),
    Str(Cow<'static, str>),
    Other,
    Data(Vec<u8>),
    Array(Vec<Value>),
    Dict(Vec<(Cow<'static, str>, Value)>),
}

fn marker(out: &mut Vec<u8>, kind: u8, len: usize) {
    if len < 15 {
        out.push(kind | len as u8);
    } else {
        out.extend_from_slice(&[kind | 15, 0x11]);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    }
}

fn add(v: &Value, objs: &mut Vec<Vec<u8>>) -> u8 {
    let id = objs.len();
    objs.push(Vec::new());
    let mut o = Vec::new();
    match v {
        Value::Int(n) => {
            o.push(0x13);
            o.extend_from_slice(&n.to_be_bytes());
        }
        Value::Str(s) => {
            marker(&mut o, 0x50, s.len());
            o.extend_from_slice(s.as_bytes());
        }
        Value::Other => o.push(0), // null
        Value::Data(d) => {
            marker(&mut o, 0x40, d.len());
            o.extend_from_slice(d);
        }
        Value::Array(a) => {
            marker(&mut o, 0xa0, a.len());
            for x in a {
                o.push(add(x, objs));
            }
        }
        Value::Dict(d) => {
            marker(&mut o, 0xd0, d.len());
            for (k, _) in d {
                o.push(add(&Value::Str(k.clone()), objs));
            }
            for (_, x) in d {
                o.push(add(x, objs));
            }
        }
    }
    objs[id] = o;
    u8::try_from(id).expect("too many plist objects")
}

pub fn encode(root: &Value) -> Vec<u8> {
    let mut objs = Vec::new();
    add(root, &mut objs);
    let mut out = b"bplist00".to_vec();
    let mut offsets = Vec::new();
    for o in &objs {
        offsets.push(out.len() as u32);
        out.extend_from_slice(o);
    }
    let table = out.len() as u64;
    for off in offsets {
        out.extend_from_slice(&off.to_be_bytes());
    }
    out.extend_from_slice(&[0, 0, 0, 0, 0, 0, 4, 1]); // offset=4byte, ref=1byte
    for n in [objs.len() as u64, 0, table] {
        out.extend_from_slice(&n.to_be_bytes());
    }
    out
}

fn be(b: &[u8]) -> usize {
    b.iter().fold(0usize, |n, &x| n.saturating_mul(256).saturating_add(x.into()))
}

/// (種別, 長さ, 本体の開始位置)
fn header(d: &[u8], at: usize) -> Option<(u8, usize, usize)> {
    let m = *d.get(at)?;
    let (kind, low) = (m >> 4, usize::from(m & 15));
    if low != 15 {
        return Some((kind, low, at + 1));
    }
    let size = 1usize << (d.get(at + 1)? & 3);
    let start = at + 2;
    Some((kind, be(d.get(start..start + size)?), start + size))
}

/// 深さと総要素数を制限して復号する。未対応の型はOther
pub fn decode(d: &[u8]) -> Option<Value> {
    let t = d.get(d.len().checked_sub(32)?..)?;
    let (osize, rsize) = (usize::from(t[6]), usize::from(t[7]));
    if !d.starts_with(b"bplist00") || !(1..=8).contains(&osize) || !(1..=2).contains(&rsize) {
        return None;
    }
    let (count, root, table) = (be(&t[8..16]), be(&t[16..24]), be(&t[24..32]));
    let r = Reader { d, osize, rsize, count, table };
    r.object(root, 0, &mut 512)
}

struct Reader<'a> {
    d: &'a [u8],
    osize: usize,
    rsize: usize,
    count: usize,
    table: usize,
}

impl Reader<'_> {
    fn object(&self, i: usize, depth: u8, budget: &mut u16) -> Option<Value> {
        if i >= self.count || depth > 6 {
            return None;
        }
        *budget = budget.checked_sub(1)?;
        let at = self.table.checked_add(i.checked_mul(self.osize)?)?;
        let at = be(self.d.get(at..at.checked_add(self.osize)?)?);
        let (kind, n, start) = header(self.d, at)?;
        let bytes = |len: usize| self.d.get(start..start.checked_add(len)?);
        let child = |k: usize, budget: &mut u16| {
            let from = start.checked_add(k.checked_mul(self.rsize)?)?;
            let id = be(self.d.get(from..from.checked_add(self.rsize)?)?);
            self.object(id, depth + 1, budget)
        };
        Some(match kind {
            1 => Value::Int(be(bytes(1usize << (n & 3))?) as u64),
            4 => Value::Data(bytes(n)?.to_vec()),
            5 => Value::Str(String::from_utf8(bytes(n)?.to_vec()).ok()?.into()),
            0xa if n <= 64 => {
                Value::Array((0..n).map(|k| child(k, budget)).collect::<Option<_>>()?)
            }
            0xd if n <= 128 => {
                let mut out = Vec::new();
                for k in 0..n {
                    let Value::Str(key) = child(k, budget)? else {
                        return None;
                    };
                    out.push((key, child(n + k, budget)?));
                }
                Value::Dict(out)
            }
            _ => Value::Other,
        })
    }
}

impl Value {
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Dict(d) => d.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
}

pub fn get_str(d: &[u8], key: &str) -> Option<String> {
    match decode(d)?.get(key)? {
        Value::Str(s) => Some(s.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_strings_and_survives_garbage() {
        let d = encode(&Value::Dict(vec![
            ("n".into(), Value::Int(1)),
            ("Content-Location".into(), Value::Str("http://example.com/a.m3u8".into())),
        ]));
        assert_eq!(get_str(&d, "Content-Location"), Some("http://example.com/a.m3u8".to_string()));
        assert_eq!(get_str(&d, "n"), None);
        for i in 0..d.len() {
            let _ = get_str(&d[..i], "n");
            let mut broken = d.clone();
            broken[i] = 0xff;
            let _ = get_str(&broken, "Content-Location");
        }
    }
}
