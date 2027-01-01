//! HLSの再生と、URL/マニフェストを受け取る小さなHTTP API (DRMは非対応)
use crate::video::sink;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command};
use std::time::Duration;

const MAX_BODY: u64 = 64 << 10;

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg.to_string())
}

fn is_web_url(u: &str) -> bool {
    (u.starts_with("http://") || u.starts_with("https://"))
        && u.len() <= 4096
        && u.bytes().all(|b| b.is_ascii_graphic())
}

/// 手元のファイルを読ませないため、参照先は絶対http(s) URLのみ許可
fn check_manifest(m: &str) -> io::Result<()> {
    if !m.starts_with("#EXTM3U") {
        return Err(invalid("not an m3u8 manifest"));
    }
    for line in m.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let ok = if line.starts_with('#') {
            line.split("URI=").skip(1).all(|p| {
                p.strip_prefix('"')
                    .and_then(|p| p.split('"').next())
                    .is_some_and(is_web_url)
            })
        } else {
            is_web_url(line)
        };
        if !ok {
            return Err(invalid("manifest must use absolute http(s) URLs"));
        }
    }
    Ok(())
}

/// 再生中の1本。Dropで停止する
pub struct Playback {
    child: Child,
    /// POSTされたマニフェスト。GET /manifest.m3u8 で再生側へ返す
    manifest: Option<String>,
}

impl Playback {
    pub fn url(url: &str) -> io::Result<Self> {
        if !is_web_url(url) {
            return Err(invalid("http(s) URL required"));
        }
        Ok(Self { child: player(url)?, manifest: None })
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn player(uri: &str) -> io::Result<Child> {
    Command::new("gst-play-1.0")
        .arg("--no-interactive")
        .arg(format!("--videosink={}", sink()))
        .arg(uri)
        .spawn()
        .map_err(|e| io::Error::new(e.kind(), format!("cannot start gst-play-1.0: {e}")))
}

pub fn play(url: &str) -> io::Result<()> {
    if !is_web_url(url) {
        return Err(invalid("http(s) URL required"));
    }
    let status = player(url)?.wait()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("playback failed: {status}")))
    }
}

fn start(kind: &str, body: String, local: SocketAddr) -> io::Result<Playback> {
    let (uri, manifest) = if kind == "text/parameters" {
        // AirPlayの/playと同じ "Content-Location: URL" 形式
        let url = body
            .lines()
            .find_map(|l| l.strip_prefix("Content-Location:"))
            .map(str::trim)
            .filter(|u| is_web_url(u))
            .ok_or_else(|| invalid("Content-Location with http(s) URL required"))?;
        (url.to_string(), None)
    } else {
        check_manifest(&body)?;
        (format!("http://{local}/manifest.m3u8"), Some(body))
    };
    Ok(Playback { child: player(&uri)?, manifest })
}

/// DNSリバインディング対策: HostはIPかlocalhostのみ
fn is_local_name(host: &str) -> bool {
    host.parse::<SocketAddr>().is_ok()
        || host.parse::<IpAddr>().is_ok()
        || host == "localhost"
        || host.starts_with("localhost:")
}

fn handle(
    s: &TcpStream,
    current: &mut Option<Playback>,
    local: SocketAddr,
) -> io::Result<String> {
    s.set_read_timeout(Some(Duration::from_secs(3)))?;
    // ヘッダと本文の合計を制限する
    let mut r = BufReader::new(s.take(MAX_BODY + 8192));
    let mut request = String::new();
    r.read_line(&mut request)?;
    let (mut kind, mut len, mut host) = (String::new(), 0u64, String::new());
    loop {
        let mut line = String::new();
        if r.read_line(&mut line)? == 0 {
            return Err(invalid("truncated request"));
        }
        if line.trim_end().is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            let v = v.trim();
            match k.to_ascii_lowercase().as_str() {
                "content-type" => kind = v.to_ascii_lowercase(),
                "content-length" => len = v.parse().map_err(|_| invalid("bad length"))?,
                "host" => host = v.to_string(),
                _ => {}
            }
        }
    }
    if !is_local_name(&host) {
        return Err(invalid("bad Host"));
    }
    let mut parts = request.split_whitespace();
    match (parts.next(), parts.next()) {
        (Some("POST"), Some("/play")) => {
            // ブラウザが事前確認なしに送れる形式は受け付けない
            if kind != "text/parameters" && kind != "application/vnd.apple.mpegurl" {
                return Err(invalid("unsupported Content-Type"));
            }
            if len > MAX_BODY {
                return Err(invalid("body too large"));
            }
            let mut body = vec![0; len as usize];
            r.read_exact(&mut body)?;
            let body = String::from_utf8(body).map_err(|_| invalid("not UTF-8"))?;
            *current = None; // 前の再生を先に止める
            *current = Some(start(&kind, body, local)?);
            Ok(String::new())
        }
        (Some("POST"), Some("/stop")) => {
            *current = None;
            Ok(String::new())
        }
        (Some("GET"), Some("/manifest.m3u8")) => current
            .as_ref()
            .and_then(|p| p.manifest.clone())
            .ok_or_else(|| invalid("no manifest")),
        _ => Err(invalid("use POST /play or POST /stop")),
    }
}

pub fn serve() -> io::Result<()> {
    let addr = std::env::var("AIRPLAY_HLS_LISTEN").unwrap_or_else(|_| "127.0.0.1:7200".into());
    let listener = TcpListener::bind(&addr)?;
    // 再生側がマニフェストを取りに来るアドレス
    let mut local = listener.local_addr()?;
    if local.ip().is_unspecified() {
        local.set_ip(std::net::Ipv4Addr::LOCALHOST.into());
    }
    eprintln!("HLS API on http://{local}");
    let mut current = None;
    for stream in listener.incoming() {
        let mut stream = match stream {
            Ok(s) => s,
            Err(e) => {
                eprintln!("accept: {e}");
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        let (status, body) = match handle(&stream, &mut current, local) {
            Ok(body) => ("200 OK", body),
            Err(e) => {
                eprintln!("request: {e}");
                ("400 Bad Request", String::new())
            }
        };
        let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_urls() {
        assert!(is_web_url("https://example.com/a.m3u8"));
        assert!(!is_web_url("file:///etc/passwd"));
        assert!(!is_web_url("http://a b"));
    }

    #[test]
    fn validates_manifest() {
        assert!(check_manifest("#EXTM3U\n#EXTINF:1,\nhttp://h/0.ts\n").is_ok());
        assert!(check_manifest("#EXTM3U\n/etc/passwd\n").is_err());
        assert!(check_manifest("#EXTM3U\n#EXT-X-KEY:URI=\"file:///k\"\n").is_err());
        assert!(check_manifest("hello").is_err());
    }

    #[test]
    fn checks_host() {
        assert!(is_local_name("127.0.0.1:7200"));
        assert!(!is_local_name("evil.example:7200"));
    }
}
