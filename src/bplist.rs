//! /info応答に必要な範囲だけのバイナリplist出力 (文字列はASCII、256要素未満)

pub enum Value {
    Int(u64),
    Str(&'static str),
    Data(Vec<u8>),
    Array(Vec<Value>),
    Dict(Vec<(&'static str, Value)>),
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
                o.push(add(&Value::Str(k), objs));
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

/// 最上位の辞書からキーを探し、値の位置を返す。再帰しないので深い入力でも安全
fn lookup(d: &[u8], key: &str) -> Option<usize> {
    let t = d.get(d.len().checked_sub(32)?..)?;
    let (osize, rsize) = (usize::from(t[6]), usize::from(t[7]));
    if !d.starts_with(b"bplist00") || !(1..=8).contains(&osize) || !(1..=2).contains(&rsize) {
        return None;
    }
    let (count, root, table) = (be(&t[8..16]), be(&t[16..24]), be(&t[24..32]));
    let offset = |i: usize| -> Option<usize> {
        if i >= count {
            return None;
        }
        let at = table.checked_add(i.checked_mul(osize)?)?;
        Some(be(d.get(at..at.checked_add(osize)?)?)).filter(|&o| o < d.len())
    };
    let (kind, len, body) = header(d, offset(root)?)?;
    if kind != 0xd || len > 256 {
        return None;
    }
    let object = |i: usize| offset(be(d.get(body + i * rsize..body + (i + 1) * rsize)?));
    (0..len).find_map(|i| {
        let (kind, n, start) = header(d, object(i)?)?;
        let found = kind == 5 && d.get(start..start.checked_add(n)?)? == key.as_bytes();
        found.then(|| object(len + i)).flatten()
    })
}

pub fn has_key(d: &[u8], key: &str) -> bool {
    lookup(d, key).is_some()
}

pub fn get_str<'a>(d: &'a [u8], key: &str) -> Option<&'a str> {
    let (kind, n, start) = header(d, lookup(d, key)?)?;
    if kind != 5 {
        return None;
    }
    std::str::from_utf8(d.get(start..start.checked_add(n)?)?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_strings_and_survives_garbage() {
        let d = encode(&Value::Dict(vec![
            ("n", Value::Int(1)),
            ("Content-Location", Value::Str("http://example.com/a.m3u8")),
        ]));
        assert_eq!(get_str(&d, "Content-Location"), Some("http://example.com/a.m3u8"));
        assert_eq!(get_str(&d, "n"), None);
        for i in 0..d.len() {
            let _ = get_str(&d[..i], "n");
            let mut broken = d.clone();
            broken[i] = 0xff;
            let _ = get_str(&broken, "Content-Location");
        }
    }
}
