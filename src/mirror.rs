use crate::video::Player;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::mpsc::{sync_channel, SyncSender, TrySendError};
use std::thread;
use std::time::{Duration, Instant};

const MAX_PAYLOAD: usize = 4 << 20;
const QUEUE: usize = 4;
const STALL: Duration = Duration::from_secs(1);
pub const START: [u8; 4] = [0, 0, 0, 1];
pub const VIDEO: u16 = 0;
pub const CONFIG: u16 = 1;

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

/// 128バイトヘッダ: [0..4]=長さ(LE), [4..6]=種別(LE)
pub fn write_packet(w: &mut impl Write, kind: u16, body: &[u8]) -> io::Result<()> {
    if body.len() > MAX_PAYLOAD {
        return Err(bad("payload too large"));
    }
    let mut h = [0u8; 128];
    h[..4].copy_from_slice(&(body.len() as u32).to_le_bytes());
    h[4..6].copy_from_slice(&kind.to_le_bytes());
    w.write_all(&h)?;
    w.write_all(body)
}

/// パケット境界で切断された場合はNone
fn read_packet(r: &mut impl Read) -> io::Result<Option<(u16, Vec<u8>)>> {
    let mut h = [0u8; 128];
    if r.read(&mut h[..1])? == 0 {
        return Ok(None);
    }
    r.read_exact(&mut h[1..])?;
    let len = u32::from_le_bytes([h[0], h[1], h[2], h[3]]) as usize;
    if len > MAX_PAYLOAD {
        return Err(bad("payload too large"));
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body)?;
    Ok(Some((u16::from_le_bytes([h[4], h[5]]), body)))
}

fn take<'a>(d: &mut &'a [u8], n: usize) -> io::Result<&'a [u8]> {
    if n > d.len() {
        return Err(bad("truncated"));
    }
    let (a, b) = d.split_at(n);
    *d = b;
    Ok(a)
}

/// 長さ前置(4byte BE)のNAL列をAnnex-Bへ
fn avcc_to_annexb(mut d: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(d.len());
    while !d.is_empty() {
        let n = take(&mut d, 4)?;
        let n = u32::from_be_bytes([n[0], n[1], n[2], n[3]]) as usize;
        out.extend_from_slice(&START);
        out.extend_from_slice(take(&mut d, n)?);
    }
    Ok(out)
}

/// avcCレコードからSPS/PPSを取り出す
fn config_to_annexb(mut d: &[u8]) -> io::Result<Vec<u8>> {
    take(&mut d, 5)?;
    let mut out = Vec::new();
    for mask in [0x1f, 0xff] {
        let count = take(&mut d, 1)?[0] & mask;
        for _ in 0..count {
            let n = take(&mut d, 2)?;
            let n = u16::from_be_bytes([n[0], n[1]]) as usize;
            out.extend_from_slice(&START);
            out.extend_from_slice(take(&mut d, n)?);
        }
    }
    Ok(out)
}

/// 一時的な詰まりは待ち、STALLを超えたら異常とみなす
fn push(tx: &SyncSender<Vec<u8>>, mut frame: Vec<u8>) -> io::Result<()> {
    let deadline = Instant::now() + STALL;
    loop {
        match tx.try_send(frame) {
            Ok(()) => return Ok(()),
            Err(TrySendError::Disconnected(_)) => return Err(bad("player exited")),
            Err(TrySendError::Full(_)) if Instant::now() >= deadline => {
                return Err(bad("decoder stalled"))
            }
            Err(TrySendError::Full(f)) => frame = f,
        }
        thread::sleep(Duration::from_millis(2));
    }
}

/// 平文ストリーム専用。実機の暗号化映像は扱えない。戻り値は映像系パケット数
pub fn serve(mut stream: TcpStream, decoder: &str) -> io::Result<u64> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let (player, mut stdin) = Player::spawn(decoder)?;
    let (tx, rx) = sync_channel::<Vec<u8>>(QUEUE);
    let writer = thread::spawn(move || -> io::Result<()> {
        for frame in rx {
            stdin.write_all(&frame)?;
        }
        Ok(())
    });
    let mut count = 0;
    let result = loop {
        let frame = match read_packet(&mut stream) {
            Ok(Some((VIDEO, body))) => avcc_to_annexb(&body),
            Ok(Some((CONFIG, body))) => config_to_annexb(&body),
            Ok(Some(_)) => continue,
            Ok(None) => break Ok(()),
            Err(e) => break Err(e),
        };
        // 圧縮フレームは間引くと壊れるため、詰まったら切断して遅延蓄積を断つ
        if let Err(e) = frame.and_then(|f| push(&tx, f)) {
            break Err(e);
        }
        count += 1;
    };
    drop(tx);
    let deadline = Instant::now() + STALL;
    while !writer.is_finished() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    let finished = if writer.is_finished() && result.is_ok() {
        // stdinは閉じているので、残りを表示して終了するのを待つ
        let _ = writer.join();
        player.finish()
    } else {
        drop(player); // 停止中の書き込みを解除する
        let _ = writer.join();
        Ok(())
    };
    result.and(finished).map(|()| count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_nals() {
        let out = avcc_to_annexb(&[0, 0, 0, 2, 0x65, 0xaa]).unwrap();
        assert_eq!(out, [0, 0, 0, 1, 0x65, 0xaa]);
    }

    #[test]
    fn converts_config() {
        let c = [1, 0x64, 0, 0x28, 0xff, 0xe1, 0, 1, 0x67, 1, 0, 1, 0x68];
        assert_eq!(config_to_annexb(&c).unwrap(), [0, 0, 0, 1, 0x67, 0, 0, 0, 1, 0x68]);
    }

    #[test]
    fn packet_roundtrip() {
        let mut buf = Vec::new();
        write_packet(&mut buf, CONFIG, b"abc").unwrap();
        let mut r = &buf[..];
        assert_eq!(read_packet(&mut r).unwrap(), Some((CONFIG, b"abc".to_vec())));
        assert_eq!(read_packet(&mut r).unwrap(), None);
    }

    #[test]
    fn detects_stall() {
        let (tx, _rx) = sync_channel(1);
        push(&tx, vec![1]).unwrap();
        assert!(push(&tx, vec![2]).is_err());
    }

    #[test]
    fn rejects_broken_input() {
        assert!(avcc_to_annexb(&[0xff; 6]).is_err());
        assert!(config_to_annexb(&[1, 2]).is_err());
        assert!(read_packet(&mut &[0u8; 5][..]).is_err());
        let mut huge = [0u8; 128];
        huge[..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(read_packet(&mut &huge[..]).is_err());
    }
}
