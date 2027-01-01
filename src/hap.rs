//! AirPlay 2の一時ペアリング (HAP: SRP-6a) と制御通信の暗号化。PINは固定の3939
use crate::pairing::random;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::ChaCha20Poly1305;
use hkdf::Hkdf;
use num_bigint::BigUint;
use sha2::{Digest, Sha512};
use std::io::{self, Read, Write};

const USER: &str = "Pair-Setup";
const PIN: &str = "3939";
const N_LEN: usize = 384;
const STATE: u8 = 6;

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

fn hash(parts: &[&[u8]]) -> [u8; 64] {
    let mut h = Sha512::new();
    for p in parts {
        h.update(p);
    }
    h.finalize().into()
}

fn pad(n: &BigUint) -> Vec<u8> {
    let b = n.to_bytes_be();
    let mut out = vec![0; N_LEN.saturating_sub(b.len())];
    out.extend_from_slice(&b);
    out
}

fn tlv_get(mut d: &[u8], tag: u8) -> Option<Vec<u8>> {
    let mut out = None;
    while let [t, len, rest @ ..] = d {
        let v = rest.get(..usize::from(*len))?;
        if *t == tag {
            out.get_or_insert_with(Vec::new).extend_from_slice(v);
        }
        d = &rest[v.len()..];
    }
    out
}

fn tlv_put(out: &mut Vec<u8>, tag: u8, value: &[u8]) {
    for c in value.chunks(255) {
        out.extend_from_slice(&[tag, c.len() as u8]);
        out.extend_from_slice(c);
    }
}

struct Srp {
    n: BigUint,
    v: BigUint,
    b: BigUint,
    public: BigUint,
    salt: [u8; 16],
}

impl Srp {
    fn new() -> io::Result<Self> {
        let n = BigUint::parse_bytes(include_str!("prime.hex").trim().as_bytes(), 16)
            .ok_or_else(|| bad("bad prime"))?;
        let g = BigUint::from(5u8);
        let mut salt = [0; 16];
        salt.copy_from_slice(&random()?[..16]);
        let inner = hash(&[USER.as_bytes(), b":", PIN.as_bytes()]);
        let x = BigUint::from_bytes_be(&hash(&[&salt, &inner]));
        let v = g.modpow(&x, &n);
        let k = BigUint::from_bytes_be(&hash(&[&pad(&n), &pad(&g)]));
        let b = BigUint::from_bytes_be(&random()?);
        let public = (k * &v + g.modpow(&b, &n)) % &n;
        Ok(Self { n, v, b, public, salt })
    }

    /// 成功すれば (サーバー証明, 共有鍵)
    fn verify(&self, a: &[u8], proof: &[u8]) -> io::Result<([u8; 64], [u8; 64])> {
        let a = BigUint::from_bytes_be(a);
        if a.bits() > 3072 || &a % &self.n == BigUint::default() {
            return Err(bad("invalid client key"));
        }
        let u = BigUint::from_bytes_be(&hash(&[&pad(&a), &pad(&self.public)]));
        let s = (&a * self.v.modpow(&u, &self.n)).modpow(&self.b, &self.n);
        let key = hash(&[&s.to_bytes_be()]);
        let mut group = hash(&[&self.n.to_bytes_be()]);
        for (x, y) in group.iter_mut().zip(hash(&[&[5]])) {
            *x ^= y;
        }
        let a = a.to_bytes_be();
        let expected = hash(&[
            &group,
            &hash(&[USER.as_bytes()]),
            &self.salt,
            &a,
            &self.public.to_bytes_be(),
            &key,
        ]);
        if proof.len() != 64 || proof.iter().zip(expected).fold(0, |d, (x, y)| d | (x ^ y)) != 0 {
            return Err(bad("wrong proof"));
        }
        Ok((hash(&[&a, proof, &key]), key))
    }
}

/// 接続ごとのpair-setup。失敗は接続内で1回まで
#[derive(Default)]
pub struct Setup(Option<Srp>);

impl Setup {
    /// 戻り値は応答と、完了時の共有鍵
    pub fn step(&mut self, body: &[u8]) -> io::Result<(Vec<u8>, Option<[u8; 64]>)> {
        let mut out = Vec::new();
        match tlv_get(body, STATE).as_deref() {
            Some([1]) => {
                let srp = Srp::new()?;
                tlv_put(&mut out, STATE, &[2]);
                tlv_put(&mut out, 2, &srp.salt);
                tlv_put(&mut out, 3, &pad(&srp.public));
                self.0 = Some(srp);
                Ok((out, None))
            }
            Some([3]) => {
                let srp = self.0.take().ok_or_else(|| bad("out of order"))?;
                let a = tlv_get(body, 3).ok_or_else(|| bad("no key"))?;
                let proof = tlv_get(body, 4).ok_or_else(|| bad("no proof"))?;
                let (reply, key) = srp.verify(&a, &proof)?;
                tlv_put(&mut out, STATE, &[4]);
                tlv_put(&mut out, 4, &reply);
                Ok((out, Some(key)))
            }
            _ => Err(bad("unsupported pair-setup")),
        }
    }
}

struct Direction {
    cipher: ChaCha20Poly1305,
    counter: u64,
}

impl Direction {
    fn new(key: &[u8], info: &str) -> io::Result<Self> {
        let mut out = [0u8; 32];
        Hkdf::<Sha512>::new(Some(b"Control-Salt"), key)
            .expand(info.as_bytes(), &mut out)
            .map_err(|_| bad("hkdf"))?;
        Ok(Self { cipher: ChaCha20Poly1305::new(&out.into()), counter: 0 })
    }

    fn nonce(&mut self) -> [u8; 12] {
        let mut n = [0; 12];
        n[4..].copy_from_slice(&self.counter.to_le_bytes());
        self.counter += 1;
        n
    }
}

/// 平文で始まり、enable後は [長さ2byte][暗号文][tag16byte] の列になる
pub struct Channel<S> {
    inner: S,
    keys: Option<(Direction, Direction)>,
    plain: Vec<u8>,
}

impl<S: Read + Write> Channel<S> {
    pub fn new(inner: S) -> Self {
        Self { inner, keys: None, plain: Vec::new() }
    }

    pub fn inner(&self) -> &S {
        &self.inner
    }

    pub fn enable(&mut self, key: &[u8]) -> io::Result<()> {
        self.keys = Some((
            Direction::new(key, "Control-Write-Encryption-Key")?, // 相手の送信
            Direction::new(key, "Control-Read-Encryption-Key")?,  // 相手の受信
        ));
        Ok(())
    }
}

impl<S: Read + Write> Read for Channel<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let Some((rx, _)) = &mut self.keys else {
            return self.inner.read(buf);
        };
        if self.plain.is_empty() {
            let mut len = [0u8; 2];
            if self.inner.read(&mut len[..1])? == 0 {
                return Ok(0);
            }
            self.inner.read_exact(&mut len[1..])?;
            let n = usize::from(u16::from_le_bytes(len));
            if n == 0 || n > 1024 {
                return Err(bad("bad frame length"));
            }
            let mut data = vec![0; n + 16];
            self.inner.read_exact(&mut data)?;
            let nonce = rx.nonce();
            self.plain = rx
                .cipher
                .decrypt(&nonce.into(), Payload { msg: &data, aad: &len })
                .map_err(|_| bad("decrypt failed"))?;
        }
        let n = buf.len().min(self.plain.len());
        buf[..n].copy_from_slice(&self.plain[..n]);
        self.plain.drain(..n);
        Ok(n)
    }
}

impl<S: Read + Write> Write for Channel<S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let Some((_, tx)) = &mut self.keys else {
            return self.inner.write(buf);
        };
        let mut out = Vec::with_capacity(buf.len() + 64);
        for chunk in buf.chunks(1024) {
            let len = (chunk.len() as u16).to_le_bytes();
            let nonce = tx.nonce();
            let sealed = tx
                .cipher
                .encrypt(&nonce.into(), Payload { msg: chunk, aad: &len })
                .map_err(|_| bad("encrypt failed"))?;
            out.extend_from_slice(&len);
            out.extend_from_slice(&sealed);
        }
        self.inner.write_all(&out)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tlv_fragments() {
        let mut d = Vec::new();
        tlv_put(&mut d, 3, &[7; 384]);
        assert_eq!(tlv_get(&d, 3).unwrap(), vec![7; 384]);
        assert!(tlv_get(&[3, 9, 0], 3).is_none());
    }

    #[test]
    fn rejects_wrong_proof_and_order() {
        let mut s = Setup::default();
        assert!(s.step(&[6, 1, 3]).is_err());
        s.step(&[6, 1, 1]).unwrap();
        assert!(s.step(&[6, 1, 3, 3, 1, 9, 4, 1, 0]).is_err());
    }
}
