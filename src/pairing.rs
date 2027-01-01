//! PINなしの旧方式ペアリング (pair-setup / pair-verify)。非公開仕様の解析情報に基づく互換実装。
//! 相手の鍵の持ち主確認のみで、利用者の認可ではない (どの端末も接続できる)
use aes::cipher::{KeyIvInit, StreamCipher};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use sha2::{Digest, Sha512};
use std::{fs::File, io, io::Read};
use x25519_dalek::{PublicKey, StaticSecret};

type Aes = ctr::Ctr128BE<aes::Aes128>;

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

pub fn random() -> io::Result<[u8; 32]> {
    let mut b = [0; 32];
    File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b)
}

fn cipher(shared: &[u8]) -> Aes {
    let derive = |label: &str| {
        let h = Sha512::new().chain_update(label).chain_update(shared).finalize();
        let mut out = [0u8; 16];
        out.copy_from_slice(&h[..16]);
        out
    };
    Aes::new(&derive("Pair-Verify-AES-Key").into(), &derive("Pair-Verify-AES-IV").into())
}

struct Pending {
    cipher: Aes,
    client_key: VerifyingKey,
    message: [u8; 64],
}

/// 接続ごとの状態
#[derive(Default)]
pub struct Verify {
    pending: Option<Pending>,
    pub done: bool,
}

impl Verify {
    pub fn step(&mut self, id: &SigningKey, body: &[u8]) -> io::Result<Vec<u8>> {
        match (body.first(), body.len()) {
            (Some(1), 68) => {
                self.done = false;
                let mut client_x = [0u8; 32];
                client_x.copy_from_slice(&body[4..36]);
                let mut ed = [0u8; 32];
                ed.copy_from_slice(&body[36..]);
                let client_key = VerifyingKey::from_bytes(&ed).map_err(|_| bad("bad key"))?;
                let secret = StaticSecret::from(random()?);
                let server_x = PublicKey::from(&secret).to_bytes();
                let shared = secret.diffie_hellman(&PublicKey::from(client_x));
                if !shared.was_contributory() {
                    return Err(bad("weak key"));
                }
                let mut cipher = cipher(shared.as_bytes());
                let mut sig = id.sign(&[server_x, client_x].concat()).to_bytes();
                cipher.apply_keystream(&mut sig);
                let mut message = [0u8; 64];
                message[..32].copy_from_slice(&client_x);
                message[32..].copy_from_slice(&server_x);
                self.pending = Some(Pending { cipher, client_key, message });
                Ok([&server_x[..], &sig[..]].concat())
            }
            (Some(0), 68) => {
                // 失敗しても状態は破棄し、再利用させない
                let mut p = self.pending.take().ok_or_else(|| bad("out of order"))?;
                let mut sig = [0u8; 64];
                sig.copy_from_slice(&body[4..]);
                p.cipher.apply_keystream(&mut sig);
                p.client_key
                    .verify_strict(&p.message, &Signature::from_bytes(&sig))
                    .map_err(|_| bad("signature mismatch"))?;
                self.done = true;
                Ok(Vec::new())
            }
            _ => Err(bad("bad pair-verify")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exchange(tamper: bool) -> bool {
        let server = SigningKey::from_bytes(&[1; 32]);
        let client = SigningKey::from_bytes(&[2; 32]);
        let secret = StaticSecret::from([3; 32]);
        let client_x = PublicKey::from(&secret).to_bytes();
        let mut v = Verify::default();

        let mut m1 = vec![1, 0, 0, 0];
        m1.extend_from_slice(&client_x);
        m1.extend_from_slice(client.verifying_key().as_bytes());
        let r = v.step(&server, &m1).unwrap();

        let mut server_x = [0u8; 32];
        server_x.copy_from_slice(&r[..32]);
        let mut c = cipher(secret.diffie_hellman(&PublicKey::from(server_x)).as_bytes());
        let mut theirs = [0u8; 64];
        theirs.copy_from_slice(&r[32..]);
        c.apply_keystream(&mut theirs);
        server
            .verifying_key()
            .verify_strict(&[server_x, client_x].concat(), &Signature::from_bytes(&theirs))
            .unwrap();

        let mut mine = client.sign(&[client_x, server_x].concat()).to_bytes();
        c.apply_keystream(&mut mine);
        mine[0] ^= u8::from(tamper);
        let m2 = [&[0u8; 4][..], &mine[..]].concat();
        v.step(&server, &m2).is_ok() && v.done
    }

    #[test]
    fn pairs_and_rejects_tampering() {
        assert!(exchange(false));
        assert!(!exchange(true));
    }

    #[test]
    fn rejects_out_of_order() {
        let id = SigningKey::from_bytes(&[1; 32]);
        assert!(Verify::default().step(&id, &[0; 68]).is_err());
    }
}
