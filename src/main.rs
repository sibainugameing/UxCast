//! UxPlay(通信・復号)と mpv(デコード・出力)を別プロセスで監督する。
mod control;

use std::env;
use std::fs;
use std::io;
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

// GStreamerの映像レンダラーは使わず、mpv(FFmpeg)でRTPを受ける。
const VIDEO_SDP: &str = "v=0\no=- 0 0 IN IP4 127.0.0.1\ns=video\nc=IN IP4 127.0.0.1\nt=0 0\n\
    m=video 5000 RTP/AVP 96\na=rtpmap:96 H264/90000\na=fmtp:96 packetization-mode=1\n";
const AUDIO_SDP: &str = "v=0\no=- 0 0 IN IP4 127.0.0.1\ns=audio\nc=IN IP4 127.0.0.1\nt=0 0\n\
    m=audio 5002 RTP/AVP 96\na=rtpmap:96 L16/44100/2\n";

fn mpv(name: &str, sdp: &str, opts: &[String]) -> io::Result<Command> {
    let dir = env::var_os("XDG_RUNTIME_DIR").map_or_else(env::temp_dir, PathBuf::from);
    let path = dir.join(format!("uxcast-{}-{name}.sdp", std::process::id()));
    fs::write(&path, sdp)?;
    let mut c = Command::new("mpv");
    c.args([
        "--no-config",
        "--no-terminal",
        "--profile=low-latency",
        "--untimed",
        "--cache=no",
        "--demuxer-lavf-o=protocol_whitelist=[file,udp,rtp],buffer_size=4194304",
    ]);
    // 後から指定した値が優先される
    c.args(opts)
        .args(var("UXCAST_MPV_ARGS", "").split_whitespace())
        .arg(path);
    Ok(c)
}

/// 落ちたら起動し直す子プロセス。Drop時に必ず停止する。
struct Service {
    name: &'static str,
    cmd: Command,
    child: Option<Child>,
    started: Option<Instant>,
}

impl Service {
    fn new(name: &'static str, cmd: Command) -> Self {
        Service { name, cmd, child: None, started: None }
    }

    fn stop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    /// 停止していたら(再)起動する。異常終了を検出したら true。
    fn tick(&mut self) -> io::Result<bool> {
        let mut died = false;
        if let Some(c) = &mut self.child {
            if let Some(status) = c.try_wait()? {
                eprintln!("{} exited: {status}", self.name);
                self.child = None;
                died = true;
            }
        }
        // 起動は2秒以上あける(暴走防止)
        let ready = self.started.map_or(true, |t| t.elapsed() >= Duration::from_secs(2));
        if self.child.is_none() && ready {
            self.child = Some(self.cmd.spawn()?);
            self.started = Some(Instant::now());
        }
        Ok(died)
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.stop();
    }
}

fn var(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.into())
}

fn main() -> io::Result<()> {
    // HLS操作API。トークン未設定ならこのPC内からのみ受け付ける
    let token = env::var("UXCAST_TOKEN").ok().filter(|t| !t.is_empty());
    let host = if token.is_some() { "0.0.0.0" } else { "127.0.0.1" };
    let listener = TcpListener::bind((host, 7100))?;
    let dir = env::var_os("XDG_RUNTIME_DIR").map_or_else(env::temp_dir, PathBuf::from);
    let sock = dir.join(format!("uxcast-{}.sock", std::process::id()));
    let mut vopts = vec!["--hwdec=auto-safe".to_string(), "--force-window=immediate".into()];
    // 画面サーバーが無い(コンソール起動)ならKMSへ直接出力
    if env::var_os("DISPLAY").is_none() && env::var_os("WAYLAND_DISPLAY").is_none() {
        vopts.push("--vo=drm".into());
    }
    let video = mpv("video", VIDEO_SDP, &vopts)?;
    let audio = mpv("audio", AUDIO_SDP, &["--no-video".to_string()])?;
    let mut uxplay = Command::new(var("UXCAST_UXPLAY", "uxplay"));
    uxplay
        .args(["-n", "UxCast"])
        .args(["-vrtp", "config-interval=1 ! udpsink host=127.0.0.1 port=5000"])
        .args(["-artp", "pt=96 ! udpsink host=127.0.0.1 port=5002"])
        .args(env::args().skip(1));

    let mut hls = Command::new("mpv");
    hls.args(["--no-config", "--no-terminal", "--idle=yes", "--ytdl=no", "--hwdec=auto-safe"])
        .arg(format!("--input-ipc-server={}", sock.display()))
        .args(var("UXCAST_MPV_ARGS", "").split_whitespace());
    if env::var_os("DISPLAY").is_none() && env::var_os("WAYLAND_DISPLAY").is_none() {
        hls.arg("--vo=drm");
    }
    let mut hls = Service::new("hls", hls);
    thread::spawn(move || control::serve(listener, &sock, token));

    // 受信側を先に起動する
    let mut video = Service::new("video", video);
    let mut audio = Service::new("audio", audio);
    let mut uxplay = Service::new("uxplay", uxplay);
    loop {
        // 映像側が落ちたらUxPlayも再起動(再接続でキーフレームから始める)
        if video.tick()? {
            uxplay.stop();
        }
        audio.tick()?;
        hls.tick()?;
        uxplay.tick()?;
        sleep(Duration::from_millis(200));
    }
}
