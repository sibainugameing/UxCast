//! RTPをRustで分解し、FFplayの標準入力へ渡す。
use crate::{command, var, Shared};
use std::env;
use std::io::{self, ErrorKind, Write};
use std::net::UdpSocket;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{sync_channel, SyncSender};
use std::thread;
use std::time::Duration;

const MAX_NAL: usize = 4 << 20;
const START: [u8; 4] = [0, 0, 0, 1];

/// FFplay共通の起動設定。デスクトップが無ければKMSへ直接出力する。
pub fn ffplay() -> Command {
    let mut c = command(&var("UXCAST_FFPLAY", "ffplay"));
    c.args(["-hide_banner", "-loglevel", "error", "-autoexit"]);
    if env::var_os("DISPLAY").is_none()
        && env::var_os("WAYLAND_DISPLAY").is_none()
        && env::var_os("SDL_VIDEODRIVER").is_none()
    {
        c.env("SDL_VIDEODRIVER", "kmsdrm");
    }
    c
}

/// RTPヘッダを除いて (連番, ペイロード) を返す。
fn rtp(p: &[u8]) -> Option<(u16, &[u8])> {
    if p.len() < 12 || p[0] >> 6 != 2 {
        return None;
    }
    let mut start = 12 + 4 * usize::from(p[0] & 15);
    if p[0] & 0x10 != 0 {
        let e = p.get(start..start + 4)?;
        start += 4 + 4 * usize::from(u16::from_be_bytes([e[2], e[3]]));
    }
    let mut end = p.len();
    if p[0] & 0x20 != 0 {
        end = end.checked_sub(usize::from(p[end - 1]))?;
    }
    Some((u16::from_be_bytes([p[2], p[3]]), p.get(start..end)?))
}

/// H.264のRTPペイロード(RFC 6184)をAnnex BのNALに戻す。
#[derive(Default)]
struct Depay {
    partial: Vec<u8>,
    next: Option<u16>,
}

impl Depay {
    fn push(&mut self, seq: u16, p: &[u8], out: &mut Vec<Vec<u8>>) {
        if self.next.is_some_and(|n| n != seq) {
            self.partial.clear(); // 欠けたNALは捨てる
        }
        self.next = Some(seq.wrapping_add(1));
        let Some(&first) = p.first() else { return };
        match first & 31 {
            1..=23 => out.push([&START[..], p].concat()),
            24 => {
                let mut rest = &p[1..];
                while rest.len() >= 2 {
                    let n = usize::from(u16::from_be_bytes([rest[0], rest[1]]));
                    let Some(nal) = rest.get(2..2 + n) else { break };
                    out.push([&START[..], nal].concat());
                    rest = &rest[2 + n..];
                }
            }
            28 if p.len() > 2 => {
                if p[1] & 0x80 != 0 {
                    self.partial = START.to_vec();
                    self.partial.push((first & 0xe0) | (p[1] & 31));
                } else if self.partial.is_empty() {
                    return;
                }
                self.partial.extend_from_slice(&p[2..]);
                if self.partial.len() > MAX_NAL {
                    self.partial.clear();
                } else if p[1] & 0x40 != 0 {
                    out.push(std::mem::take(&mut self.partial));
                }
            }
            _ => {}
        }
    }
}

struct Player {
    child: Child,
    queue: SyncSender<Vec<u8>>,
}

impl Player {
    fn spawn(video: bool) -> io::Result<Self> {
        let mut c = ffplay();
        c.args(["-fflags", "nobuffer", "-flags", "low_delay", "-probesize", "32"]);
        c.args(["-analyzeduration", "0", "-sync", "ext"]);
        if video {
            // setpts=0: 届いた順にすぐ表示し、遅れを溜めない
            c.args(["-fs", "-window_title", "UxCast", "-an", "-vf", "setpts=0", "-f", "h264"]);
        } else {
            c.args(["-nodisp", "-f", "s16be", "-ar", "44100", "-ch_layout", "stereo"]);
        }
        c.args(var("UXCAST_FFPLAY_ARGS", "").split_whitespace());
        let mut child = c.args(["-i", "pipe:0"]).stdin(Stdio::piped()).spawn()?;
        let mut stdin = child.stdin.take().ok_or(ErrorKind::BrokenPipe)?;
        // 上限付きキュー。受信側は待たされない
        let (queue, rx) = sync_channel::<Vec<u8>>(256);
        thread::spawn(move || {
            for data in rx {
                if stdin.write_all(&data).is_err() {
                    break;
                }
            }
        });
        Ok(Player { child, queue })
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn receive(socket: UdpSocket, video: bool, shared: &Shared) -> io::Result<()> {
    socket.set_read_timeout(Some(Duration::from_millis(200)))?;
    let mut buf = vec![0u8; 65536];
    let mut player: Option<Player> = None;
    let mut depay = Depay::default();
    let mut connected = false;
    let mut out = Vec::new();
    loop {
        let len = match socket.recv(&mut buf) {
            Ok(n) => n,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => 0,
            Err(e) => return Err(e),
        };
        // 切断されたらFFplayを終了して画面を隠す
        let active = shared.active.load(Ordering::SeqCst);
        if connected && !active {
            player = None;
            depay = Depay::default();
        }
        connected = active;
        if let Some(p) = &mut player {
            if p.child.try_wait()?.is_some() {
                player = None;
                // 映像は途中から再開できないので再接続させる
                if video && active {
                    shared.reset.store(true, Ordering::SeqCst);
                }
            }
        }
        let Some((seq, payload)) = rtp(&buf[..len]) else { continue };
        if video {
            depay.push(seq, payload, &mut out);
        } else {
            out.push(payload.to_vec());
        }
        for data in out.drain(..) {
            // 映像はSPS(種別7)から始める
            if player.is_none() && (!video || data.get(4).is_some_and(|b| b & 31 == 7)) {
                match Player::spawn(video) {
                    Ok(p) => player = Some(p),
                    Err(e) => eprintln!("ffplay: {e}"),
                }
            }
            if let Some(p) = &player {
                let _ = p.queue.try_send(data); // 満杯なら捨てる
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_broken_rtp() {
        assert!(rtp(&[0x80; 5]).is_none());
        let mut p = [0u8; 13];
        p[0] = 0xa0;
        p[12] = 200; // 長すぎるパディング
        assert!(rtp(&p).is_none());
    }

    #[test]
    fn joins_fragments_and_drops_gaps() {
        let (mut d, mut out) = (Depay::default(), Vec::new());
        d.push(1, &[0x7c, 0x85, 1], &mut out);
        d.push(2, &[0x7c, 0x45, 2], &mut out);
        assert_eq!(out, vec![vec![0, 0, 0, 1, 0x65, 1, 2]]);
        out.clear();
        d.push(3, &[0x7c, 0x85, 1], &mut out);
        d.push(5, &[0x7c, 0x45, 2], &mut out);
        assert!(out.is_empty());
        d.push(6, &[24, 0, 2, 0x67, 9, 0, 9], &mut out);
        assert_eq!(out, vec![vec![0, 0, 0, 1, 0x67, 9]]);
    }
}
