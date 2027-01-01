//! 調査用: 端末の要求を記録し、/infoにだけ応答する
use crate::bplist::{encode, Value};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

const ID: &str = "02:00:00:00:00:01";
const FEATURES: u64 = 0x5A7FFEE6;
const MAX_CLIENTS: usize = 8;

fn info() -> Vec<u8> {
    use Value::{Array, Dict, Int, Str};
    let display = Dict(vec![
        ("uuid", Str("e0ff8a27-6738-3d56-8a16-cc53aacee925")),
        ("width", Int(1920)),
        ("height", Int(1080)),
        ("widthPixels", Int(1920)),
        ("heightPixels", Int(1080)),
        ("maxFPS", Int(60)),
        ("features", Int(14)),
    ]);
    encode(&Dict(vec![
        ("deviceID", Str(ID)),
        ("macAddress", Str(ID)),
        ("name", Str("airplay-rs")),
        ("model", Str("AppleTV3,2")),
        ("sourceVersion", Str("220.68")),
        ("features", Int(FEATURES)),
        ("statusFlags", Int(4)),
        ("vv", Int(2)),
        ("displays", Array(vec![display])),
    ]))
}

pub fn probe() -> io::Result<()> {
    let listener = TcpListener::bind("0.0.0.0:7000")?;
    let mdns = Command::new("avahi-publish-service")
        .args(["airplay-rs", "_airplay._tcp", "7000"])
        .arg(format!("deviceid={ID}"))
        .arg(format!("features=0x{FEATURES:X}"))
        .args(["model=AppleTV3,2", "srcvers=220.68"])
        .spawn();
    match mdns {
        Ok(mut child) => {
            // 終了を回収し、広告が止まったら知らせる
            thread::spawn(move || {
                let _ = child.wait();
                eprintln!("warning: mDNS advertisement stopped (is avahi-daemon running?)");
            });
        }
        Err(e) => eprintln!("warning: mDNS disabled: {e}"),
    }
    let clients = Arc::new(());
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(s) => s,
            Err(e) => {
                eprintln!("accept: {e}");
                thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        if Arc::strong_count(&clients) > MAX_CLIENTS {
            continue; // 接続は破棄される
        }
        let guard = Arc::clone(&clients);
        thread::spawn(move || {
            let _guard = guard;
            if let Err(e) = handle(stream) {
                eprintln!("rtsp: {e}");
            }
        });
    }
    Ok(())
}

fn handle(mut s: TcpStream) -> io::Result<()> {
    s.set_read_timeout(Some(Duration::from_secs(10)))?;
    s.set_write_timeout(Some(Duration::from_secs(10)))?;
    let mut r = BufReader::new(s.try_clone()?);
    loop {
        let (mut head, mut cseq, mut len) = (String::new(), 0u32, 0u64);
        for lines in 0.. {
            let mut line = String::new();
            if (&mut r).take(4096).read_line(&mut line)? == 0 {
                return Ok(());
            }
            if lines > 64 || !line.ends_with('\n') {
                return Err(io::Error::other("header too large"));
            }
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if head.is_empty() {
                head = line.to_string();
            } else if let Some((k, v)) = line.split_once(':') {
                if k.eq_ignore_ascii_case("cseq") {
                    cseq = v.trim().parse().unwrap_or(0);
                } else if k.eq_ignore_ascii_case("content-length") {
                    len = v.trim().parse().unwrap_or(u64::MAX);
                }
            }
        }
        if len > 65536 {
            return Err(io::Error::other("body too large"));
        }
        io::copy(&mut (&mut r).take(len), &mut io::sink())?;
        println!("{} ({len} bytes)", head.escape_debug());
        let (status, body) = if head.starts_with("GET /info ") {
            ("200 OK", info())
        } else {
            ("501 Not Implemented", Vec::new())
        };
        write!(
            s,
            "RTSP/1.0 {status}\r\nCSeq: {cseq}\r\nContent-Type: application/x-apple-binary-plist\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )?;
        s.write_all(&body)?;
    }
}
