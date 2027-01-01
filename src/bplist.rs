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
