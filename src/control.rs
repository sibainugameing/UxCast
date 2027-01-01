//! HLS再生の操作API(HTTP/RTSP)。mpvへはIPCソケットで指示する。
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

fn mpv(sock: &Path, command: &str) -> io::Result<String> {
    let mut s = UnixStream::connect(sock)?;
    s.set_read_timeout(Some(Duration::from_secs(2)))?;
    writeln!(s, "{{\"command\":[{command}]}}")?;
    for line in BufReader::new(s).lines() {
        let line = line?;
        if line.contains("\"error\":") {
            return Ok(line);
        }
    }
    Err(io::ErrorKind::UnexpectedEof.into())
}

fn number(sock: &Path, property: &str) -> f64 {
    let reply = mpv(sock, &format!("\"get_property\",\"{property}\"")).unwrap_or_default();
    reply
        .split_once("\"data\":")
        .and_then(|(_, v)| v.split([',', '}']).next()?.parse().ok())
        .unwrap_or(0.0)
}

/// http(s)だけを許可し、JSONを壊す文字は拒否する。
fn safe_url(url: &str) -> bool {
    (url.starts_with("http://") || url.starts_with("https://"))
        && !url.chars().any(|c| c.is_control() || c == '"' || c == '\\')
}

fn param(query: &str, key: &str) -> Option<f64> {
    query
        .split('&')
        .find_map(|p| p.strip_prefix(key)?.strip_prefix('='))?
        .parse()
        .ok()
        .filter(|v: &f64| v.is_finite() && *v >= 0.0)
}

fn route(sock: &Path, method: &str, target: &str, body: &str) -> io::Result<(u16, String)> {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let field = |k: &str| body.lines().find_map(|l| l.strip_prefix(k)).map(str::trim);
    let reply = match (method, path) {
        ("POST", "/play") => {
            let Some(url) = field("Content-Location:").filter(|u| safe_url(u)) else {
                return Ok((400, String::new()));
            };
            // Start-Positionは全体に対する割合(0〜1)
            let start = field("Start-Position:")
                .and_then(|v| v.parse::<f64>().ok())
                .filter(|v| (0.0..1.0).contains(v))
                .unwrap_or(0.0);
            mpv(sock, &format!("\"set_property\",\"start\",\"{}%\"", start * 100.0))?;
            mpv(sock, "\"set_property\",\"pause\",false")?;
            mpv(sock, &format!("\"loadfile\",\"{url}\""))?
        }
        ("POST", "/rate") => match param(query, "value") {
            Some(v) => mpv(sock, &format!("\"set_property\",\"pause\",{}", v == 0.0))?,
            None => return Ok((400, String::new())),
        },
        ("POST", "/scrub") => match param(query, "position") {
            Some(v) => mpv(sock, &format!("\"seek\",{v},\"absolute\""))?,
            None => return Ok((400, String::new())),
        },
        ("GET", "/scrub") => {
            let text = format!(
                "duration: {:.6}\nposition: {:.6}\n",
                number(sock, "duration"),
                number(sock, "time-pos")
            );
            return Ok((200, text));
        }
        ("POST", "/stop") => mpv(sock, "\"stop\"")?,
        _ => return Ok((404, String::new())),
    };
    let ok = reply.contains("\"error\":\"success\"");
    Ok((if ok { 200 } else { 500 }, String::new()))
}

fn handle(stream: TcpStream, sock: &Path, token: Option<&str>) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut out = stream.try_clone()?;
    // 1接続あたりの受信量に上限
    let mut r = BufReader::new(stream.take(64 * 1024));
    loop {
        let mut request = String::new();
        if r.read_line(&mut request)? == 0 {
            return Ok(());
        }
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
        let proto = if words.next() == Some("RTSP/1.0") { "RTSP/1.0" } else { "HTTP/1.1" };
        let (code, text) = if auth {
            route(sock, method, target, &String::from_utf8_lossy(&body))
                .unwrap_or((503, String::new()))
        } else {
            (401, String::new())
        };
        let seq = cseq.map_or(String::new(), |c| format!("CSeq: {c}\r\n"));
        write!(
            out,
            "{proto} {code} {}\r\n{seq}Content-Type: text/parameters\r\nContent-Length: {}\r\n\r\n{text}",
            if code == 200 { "OK" } else { "Error" },
            text.len()
        )?;
    }
}

pub fn serve(listener: TcpListener, sock: &Path, token: Option<String>) {
    for stream in listener.incoming() {
        if let Err(e) = stream.and_then(|s| handle(s, sock, token.as_deref())) {
            eprintln!("control: {e}");
        }
    }
}
