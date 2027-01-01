//! HLSの操作API(HTTP/RTSP)。FFplayは外部操作できないため状態をここで持つ。
use crate::media::ffplay;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Hls {
    child: Child,
    url: String,
    duration: f64,
    /// 停止中でない区間より前の再生位置
    base: f64,
    /// 再生中なら再開した時刻
    since: Option<Instant>,
}

impl Hls {
    fn open(url: String, duration: f64, at: f64) -> io::Result<Self> {
        let mut c = ffplay();
        c.args(["-fs", "-window_title", "UxCast", "-protocol_whitelist"]);
        c.args(["http,https,tcp,tls,crypto,hls", "-ss", &at.to_string(), "-i", &url]);
        let child = c.stdin(Stdio::null()).spawn()?;
        Ok(Hls { child, url, duration, base: at, since: Some(Instant::now()) })
    }

    /// 経過時間からの推定値
    fn position(&self) -> f64 {
        let p = self.base + self.since.map_or(0.0, |t| t.elapsed().as_secs_f64());
        if self.duration > 0.0 { p.min(self.duration) } else { p }
    }

    fn signal(&self, name: &str) -> io::Result<()> {
        Command::new("kill").args([name, &self.child.id().to_string()]).status().map(drop)
    }

    fn pause(&mut self, pause: bool) -> io::Result<()> {
        if pause && self.since.is_some() {
            self.signal("-STOP")?;
            self.base = self.position();
            self.since = None;
        } else if !pause && self.since.is_none() {
            self.signal("-CONT")?;
            self.since = Some(Instant::now());
        }
        Ok(())
    }
}

impl Drop for Hls {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn probe(url: &str) -> f64 {
    Command::new("ffprobe")
        .args(["-v", "error", "-rw_timeout", "5000000", "-show_entries", "format=duration"])
        .args(["-of", "csv=p=0", url])
        .output()
        .ok()
        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse().ok())
        .unwrap_or(0.0)
}

fn param(query: &str, key: &str) -> Option<f64> {
    query
        .split('&')
        .find_map(|p| p.strip_prefix(key)?.strip_prefix('='))?
        .parse()
        .ok()
        .filter(|v: &f64| v.is_finite() && *v >= 0.0)
}

fn route(state: &mut Option<Hls>, method: &str, target: &str, body: &str) -> io::Result<(u16, String)> {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let field = |k: &str| body.lines().find_map(|l| l.strip_prefix(k)).map(str::trim);
    // 再生が終わっていれば破棄
    if let Some(h) = state {
        if h.child.try_wait()?.is_some() {
            *state = None;
        }
    }
    match (method, path) {
        ("POST", "/play") => {
            let web = |u: &&str| u.starts_with("http://") || u.starts_with("https://");
            let Some(url) = field("Content-Location:").filter(web) else {
                return Ok((400, String::new()));
            };
            let duration = probe(url);
            // Start-Positionは全体に対する割合(0〜1)
            let start = field("Start-Position:")
                .and_then(|v| v.parse::<f64>().ok())
                .filter(|v| (0.0..1.0).contains(v))
                .unwrap_or(0.0);
            *state = None;
            *state = Some(Hls::open(url.to_string(), duration, start * duration)?);
        }
        ("POST", "/stop") => *state = None,
        ("GET", "/scrub") => {
            let (d, p) = state.as_ref().map_or((0.0, 0.0), |h| (h.duration, h.position()));
            return Ok((200, format!("duration: {d:.6}\nposition: {p:.6}\n")));
        }
        ("POST", "/rate") => match (param(query, "value"), state.as_mut()) {
            (Some(v), Some(h)) => h.pause(v == 0.0)?,
            _ => return Ok((400, String::new())),
        },
        ("POST", "/scrub") => match (param(query, "position"), state.take()) {
            (Some(at), Some(old)) => {
                let (url, duration, paused) = (old.url.clone(), old.duration, old.since.is_none());
                drop(old);
                let mut new = Hls::open(url, duration, at)?;
                if paused {
                    // 画面を出してから止める
                    std::thread::sleep(Duration::from_secs(1));
                    new.pause(true)?;
                    new.base = at;
                }
                *state = Some(new);
            }
            (_, old) => {
                *state = old;
                return Ok((400, String::new()));
            }
        },
        _ => return Ok((404, String::new())),
    }
    Ok((200, String::new()))
}

fn handle(stream: TcpStream, state: &mut Option<Hls>, token: Option<&str>) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut out = stream.try_clone()?;
    // 1接続あたりの受信量に上限
    let mut r = BufReader::new(stream.take(64 * 1024));
    let mut request = String::new();
    r.read_line(&mut request)?;
    let (mut len, mut cseq, mut auth) = (0usize, None, token.is_none());
    loop {
        let mut line = String::new();
        if r.read_line(&mut line)? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if line.trim().is_empty() {
            break;
        }
        let Some((k, v)) = line.split_once(':') else { continue };
        let v = v.trim();
        if k.eq_ignore_ascii_case("content-length") {
            len = v.parse().map_err(|_| io::ErrorKind::InvalidData)?;
        } else if k.eq_ignore_ascii_case("cseq") {
            cseq = Some(v.to_string());
        } else if k.eq_ignore_ascii_case("x-token") {
            auth |= Some(v) == token;
        }
    }
    if len > 8192 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body)?;
    let mut words = request.split_whitespace();
    let (method, target) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
    let rtsp = words.next() == Some("RTSP/1.0");
    let (code, text) = if auth {
        route(state, method, target, &String::from_utf8_lossy(&body)).unwrap_or_else(|e| {
            eprintln!("hls: {e}");
            (500, String::new())
        })
    } else {
        (401, String::new())
    };
    let proto = if rtsp { "RTSP/1.0" } else { "HTTP/1.1" };
    let seq = cseq.map_or(String::new(), |c| format!("CSeq: {c}\r\n"));
    let close = if rtsp { "" } else { "Connection: close\r\n" };
    write!(
        out,
        "{proto} {code} {}\r\n{seq}{close}Content-Type: text/parameters\r\nContent-Length: {}\r\n\r\n{text}",
        if code == 200 { "OK" } else { "Error" },
        text.len()
    )
}

/// 1接続1要求。順に処理するので状態の競合がない。
pub fn serve(listener: TcpListener, token: Option<String>) {
    let mut state = None;
    for stream in listener.incoming() {
        if let Err(e) = stream.and_then(|s| handle(s, &mut state, token.as_deref())) {
            eprintln!("control: {e}");
        }
    }
}
