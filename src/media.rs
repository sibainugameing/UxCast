//! RTPの受信・解析はFFmpeg(ffplay)に任せ、ここでは起動と終了だけを管理する。
use crate::{command, var, Shared};
use std::env;
use std::io::{self, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::Ordering;
use std::thread::sleep;
use std::time::{Duration, Instant};

const VIDEO_SDP: &str = "v=0\no=- 0 0 IN IP4 127.0.0.1\ns=UxCast\nc=IN IP4 127.0.0.1\nt=0 0\n\
m=video 5000 RTP/AVP 96\na=rtpmap:96 H264/90000\na=fmtp:96 packetization-mode=1\n";
const AUDIO_SDP: &str = "v=0\no=- 0 0 IN IP4 127.0.0.1\ns=UxCast\nc=IN IP4 127.0.0.1\nt=0 0\n\
m=audio 5002 RTP/AVP 96\na=rtpmap:96 L16/44100/2\n";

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

/// RTPを待ち受けるFFplay。最初の映像が届くまでウィンドウは表示されない。
struct Player(Child);

impl Player {
    fn spawn(video: bool) -> io::Result<Self> {
        let mut c = ffplay();
        // SDPは標準入力で渡すので一時ファイルは作らない
        c.args(["-protocol_whitelist", "pipe,udp,rtp"]);
        c.args(["-buffer_size", "4194304", "-reorder_queue_size", "0"]);
        // nobufferは解析中のパケット(唯一のキーフレーム)を捨てるので使わない
        c.args(["-flags", "low_delay", "-probesize", "32"]);
        c.args(["-analyzeduration", "0", "-sync", "ext"]);
        if video {
            // setpts=0: 届いた順にすぐ表示し、遅れを溜めない
            c.args(["-fs", "-window_title", "UxCast", "-an", "-vf", "setpts=0"]);
        } else {
            c.arg("-nodisp");
        }
        c.args(var("UXCAST_FFPLAY_ARGS", "").split_whitespace());
        let mut child = c.args(["-f", "sdp", "-i", "pipe:0"]).stdin(Stdio::piped()).spawn()?;
        let sdp = if video { VIDEO_SDP } else { AUDIO_SDP };
        // 書き終えたら閉じる。失敗した子は下のDropが回収する
        let stdin = child.stdin.take();
        let player = Player(child);
        if let Some(mut pipe) = stdin {
            pipe.write_all(sdp.as_bytes())?;
        }
        Ok(player)
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// 待ち受けを常に1つ保つ。切断されたら作り直して画面を隠す。
pub fn supervise(video: bool, shared: &Shared) {
    let mut player: Option<Player> = None;
    let mut started: Option<Instant> = None;
    let mut connected = false;
    loop {
        let active = shared.active.load(Ordering::SeqCst);
        if connected && !active {
            player = None;
            started = None;
        }
        connected = active;

        if let Some(p) = &mut player {
            if !matches!(p.0.try_wait(), Ok(None)) {
                player = None;
                // 映像は途中から再開できないので再接続させる
                if video && active {
                    shared.reset.store(true, Ordering::SeqCst);
                }
            }
        }
        if player.is_none() && started.map_or(true, |t| t.elapsed() >= Duration::from_secs(1)) {
            started = Some(Instant::now());
            match Player::spawn(video) {
                Ok(p) => player = Some(p),
                Err(e) => eprintln!("ffplay: {e}"),
            }
        }
        sleep(Duration::from_millis(100));
    }
}
