//! AirPlay 2リアルタイム音声: UDP受信 → ChaCha20-Poly1305復号 → ALAC復号 → GStreamer
//! 鍵は引数で受け取り、入手方法には依存しない。PTP同期は未対応
use alac::{Decoder, StreamInfo};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::ChaCha20Poly1305;
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::net::UdpSocket;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

const FRAMES: usize = 352;
/// 欠落を待つ上限 (約130ms)
const DEPTH: usize = 16;
const MAX_GAP: u64 = 100;

/// 順序を直し、欠落は無音で埋める。保持数は常にDEPTH以下
#[derive(Default)]
struct Jitter {
    next: Option<u64>,
    held: BTreeMap<u64, Vec<i16>>,
}

impl Jitter {
    fn push(&mut self, seq: u16, pcm: Vec<i16>, out: &mut Vec<i16>) {
        let next = *self.next.get_or_insert(u64::from(seq) + 65536);
        let delta = seq.wrapping_sub(next as u16) as i16;
        if delta < 0 {
            return; // 遅着・重複
        }
        self.held.insert(next + delta as u64, pcm);
        while let Some((&first, _)) = self.held.first_key_value() {
            let mut next = self.next.unwrap_or(first);
            if first != next {
                if self.held.len() <= DEPTH && first - next <= MAX_GAP {
                    break;
                }
                if first - next <= MAX_GAP {
                    out.resize(out.len() + (first - next) as usize * FRAMES * 2, 0);
                }
                next = first;
            }
            if let Some(p) = self.held.remove(&next) {
                out.extend_from_slice(&p);
            }
            self.next = Some(next + 1);
        }
    }
}

fn decrypt(cipher: &ChaCha20Poly1305, p: &[u8]) -> Option<(u16, Vec<u8>)> {
    // RTPヘッダ12 + 暗号文とタグ + nonce 8
    if p.len() < 12 + 16 + 8 {
        return None;
    }
    let (body, tail) = p.split_at(p.len() - 8);
    let mut nonce = [0u8; 12];
    nonce[4..].copy_from_slice(tail);
    let plain = cipher
        .decrypt(&nonce.into(), Payload { msg: &body[12..], aad: &body[4..12] })
        .ok()?;
    Some((u16::from_be_bytes([p[2], p[3]]), plain))
}

pub struct AudioStream {
    pub data_port: u16,
    pub control_port: u16,
    _control: UdpSocket,
    stop: Arc<AtomicBool>,
    child: Child,
    worker: Option<JoinHandle<()>>,
}

impl AudioStream {
    pub fn start(key: [u8; 32]) -> io::Result<Self> {
        let data = UdpSocket::bind("0.0.0.0:0")?;
        data.set_read_timeout(Some(Duration::from_millis(200)))?;
        let control = UdpSocket::bind("0.0.0.0:0")?;
        let info = StreamInfo::from_sdp_format_parameters("352 0 16 40 10 14 2 255 0 0 44100")
            .map_err(|_| io::Error::other("invalid ALAC parameters"))?;
        let sink = std::env::var("AIRPLAY_AUDIOSINK").unwrap_or_else(|_| "autoaudiosink".into());
        let pipeline = format!(
            "fdsrc fd=0 ! rawaudioparse use-sink-caps=false format=pcm pcm-format=s16le \
             sample-rate=44100 num-channels=2 ! audioconvert ! audioresample ! {sink}"
        );
        let mut child = Command::new("gst-launch-1.0")
            .arg("-q")
            .args(pipeline.split_whitespace())
            .stdin(Stdio::piped())
            .spawn()?;
        let mut stdin = child.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
        let (data_port, control_port) = (data.local_addr()?.port(), control.local_addr()?.port());
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let worker = thread::spawn(move || {
            let cipher = ChaCha20Poly1305::new(&key.into());
            let mut decoder = Decoder::new(info);
            let mut samples = vec![0i16; FRAMES * 2];
            let mut jitter = Jitter::default();
            let mut packet = [0u8; 4096];
            let (mut received, mut rejected) = (0u64, 0u64);
            while !stopped.load(Ordering::Relaxed) {
                let n = match data.recv(&mut packet) {
                    Ok(n) => n,
                    Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => continue,
                    Err(e) => {
                        eprintln!("audio recv: {e}");
                        break;
                    }
                };
                let decoded = decrypt(&cipher, &packet[..n]).and_then(|(seq, plain)| {
                    let pcm = decoder.decode_packet(&plain, &mut samples).ok()?;
                    Some((seq, pcm.to_vec()))
                });
                let Some((seq, pcm)) = decoded else {
                    rejected += 1;
                    if rejected.is_power_of_two() {
                        eprintln!("audio: {rejected} packets rejected (decrypt/decode)");
                    }
                    continue;
                };
                received += 1;
                let mut out = Vec::new();
                jitter.push(seq, pcm, &mut out);
                let bytes: Vec<u8> = out.iter().flat_map(|s| s.to_le_bytes()).collect();
                if let Err(e) = stdin.write_all(&bytes) {
                    eprintln!("audio output: {e}");
                    break;
                }
            }
            eprintln!("audio end: {received} packets, {rejected} rejected");
        });
        Ok(Self { data_port, control_port, _control: control, stop, child, worker: Some(worker) })
    }
}

impl Drop for AudioStream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // 受信ループの終了を待ち、出力が詰まっていれば強制終了する
        thread::sleep(Duration::from_millis(300));
        if self.worker.as_ref().is_some_and(|w| !w.is_finished()) {
            let _ = self.child.kill();
        }
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
        // stdinは閉じたので、残りの出力を少し待つ
        for _ in 0..50 {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reorders_and_fills_loss() {
        let mut j = Jitter::default();
        let mut out = Vec::new();
        let p = |v| vec![v; FRAMES * 2];
        j.push(65535, p(1), &mut out);
        j.push(1, p(3), &mut out); // 0より先に届く (番号は一周)
        j.push(0, p(2), &mut out);
        assert_eq!(out.len(), 3 * FRAMES * 2);
        assert_eq!(out[FRAMES * 2], 2);
        out.clear();
        for s in 3..=19 {
            j.push(s, p(9), &mut out); // 2は欠落
        }
        assert_eq!(out.len(), 18 * FRAMES * 2);
        assert_eq!(out[0], 0);
        assert!(j.held.is_empty());
    }

    #[test]
    fn rejects_short_or_forged() {
        let c = ChaCha20Poly1305::new(&[1; 32].into());
        assert!(decrypt(&c, &[0; 10]).is_none());
        assert!(decrypt(&c, &[0; 64]).is_none());
    }
}
