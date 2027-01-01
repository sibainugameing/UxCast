//! Annex-Bファイルの再生とテスト送信
use crate::mirror::{write_packet, CONFIG, START, VIDEO};
use crate::video::{detect_decoder, Player};
use std::fs::File;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::thread::sleep;
use std::time::{Duration, Instant};

const MAX_FILE: u64 = 256 << 20;

fn nals(d: &[u8]) -> Vec<&[u8]> {
    let starts: Vec<usize> = d
        .windows(3)
        .enumerate()
        .filter(|(_, w)| *w == [0, 0, 1])
        .map(|(i, _)| i + 3)
        .collect();
    starts
        .iter()
        .enumerate()
        .map(|(i, &s)| {
            let mut e = starts.get(i + 1).map_or(d.len(), |n| n - 3);
            while e > s && d[e - 1] == 0 {
                e -= 1;
            }
            &d[s..e]
        })
        .filter(|n| !n.is_empty())
        .collect()
}

/// 1フレーム単位にまとめる (複数スライス対応)
fn frames(d: &[u8]) -> Vec<Vec<&[u8]>> {
    let mut out: Vec<Vec<&[u8]>> = Vec::new();
    let mut pending = Vec::new();
    for n in nals(d) {
        if !(1..=5).contains(&(n[0] & 0x1f)) {
            pending.push(n);
            continue;
        }
        // first_mb_in_slice != 0 なら直前フレームの続き
        let continuation = n.get(1).is_some_and(|b| b & 0x80 == 0);
        match out.last_mut() {
            Some(last) if continuation => last.push(n),
            _ => {
                pending.push(n);
                out.push(std::mem::take(&mut pending));
            }
        }
    }
    out
}

fn load(path: &str) -> io::Result<Vec<u8>> {
    let mut d = Vec::new();
    File::open(path)?.take(MAX_FILE + 1).read_to_end(&mut d)?;
    if d.len() as u64 > MAX_FILE {
        return Err(io::Error::other("file larger than 256 MiB"));
    }
    if frames(&d).is_empty() {
        return Err(io::Error::other("no H.264 Annex-B frames found"));
    }
    Ok(d)
}

fn pace(start: Instant, index: usize, fps: u32) {
    let due = start + Duration::from_secs_f64(index as f64 / f64::from(fps));
    sleep(due.saturating_duration_since(Instant::now()));
}

pub fn replay(path: &str, fps: u32) -> io::Result<()> {
    let data = load(path)?;
    let (player, mut stdin) = Player::spawn(&detect_decoder())?;
    let start = Instant::now();
    for (i, frame) in frames(&data).iter().enumerate() {
        pace(start, i, fps);
        for n in frame {
            stdin.write_all(&START)?;
            stdin.write_all(n)?;
        }
    }
    drop(stdin);
    player.finish()
}

fn avcc_config(sps: &[u8], pps: &[u8]) -> io::Result<Vec<u8>> {
    if sps.len() < 4 || sps.len() > 0xffff || pps.len() > 0xffff {
        return Err(io::Error::other("invalid SPS/PPS"));
    }
    let mut c = vec![1, sps[1], sps[2], sps[3], 0xff, 0xe1];
    c.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    c.extend_from_slice(sps);
    c.push(1);
    c.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    c.extend_from_slice(pps);
    Ok(c)
}

pub fn send(path: &str, addr: &str, fps: u32) -> io::Result<()> {
    let data = load(path)?;
    let mut s = TcpStream::connect(addr)?;
    s.set_write_timeout(Some(Duration::from_secs(5)))?;
    let (mut sps, mut pps, mut sent): (&[u8], &[u8], Vec<u8>) = (&[], &[], Vec::new());
    let start = Instant::now();
    for (i, frame) in frames(&data).iter().enumerate() {
        pace(start, i, fps);
        let mut body = Vec::new();
        for &n in frame {
            match n[0] & 0x1f {
                7 => sps = n,
                8 => pps = n,
                _ => {
                    body.extend_from_slice(&(n.len() as u32).to_be_bytes());
                    body.extend_from_slice(n);
                }
            }
        }
        if !sps.is_empty() && !pps.is_empty() {
            let config = avcc_config(sps, pps)?;
            if config != sent {
                write_packet(&mut s, CONFIG, &config)?;
                sent = config;
            }
        }
        write_packet(&mut s, VIDEO, &body)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_frames_and_slices() {
        let d = [
            0, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 2, 0, 0, 1, 0x65, 0x80, // frame 1
            0, 0, 1, 0x65, 0x40, // 同じフレームの第2スライス
            0, 0, 0, 1, 0x41, 0x80, // frame 2
        ];
        let f = frames(&d);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].len(), 4);
        assert_eq!(f[1], vec![&[0x41u8, 0x80][..]]);
    }

    #[test]
    fn garbage_has_no_frames() {
        assert!(frames(&[1, 2, 3]).is_empty());
        assert!(frames(&[0, 0, 1]).is_empty());
    }
}
