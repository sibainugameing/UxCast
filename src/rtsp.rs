//! AirPlayの制御接続。/info、ペアリング、URL再生に対応
use crate::bplist::{encode, Value};
use crate::hap::{Channel, Setup};
use crate::pairing::{random, Verify};
use crate::session::Session;
use ed25519_dalek::SigningKey;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Duration;

const ID: &str = "02:00:00:00:00:01";
const FEATURES: u64 = 0x5A7FFEE6;
const MAX_CLIENTS: usize = 8;

static ADVERTISED: OnceLock<u64> = OnceLock::new();

fn features() -> u64 {
    *ADVERTISED.get().unwrap_or(&FEATURES)
}

fn info(pk: &[u8; 32]) -> Vec<u8> {
    use Value::{Array, Data, Dict, Int, Str};
    let display = Dict(vec![
        ("uuid".into(), Str("e0ff8a27-6738-3d56-8a16-cc53aacee925".into())),
        ("width".into(), Int(1920)),
        ("height".into(), Int(1080)),
        ("widthPixels".into(), Int(1920)),
        ("heightPixels".into(), Int(1080)),
        ("maxFPS".into(), Int(60)),
        ("features".into(), Int(14)),
    ]);
    encode(&Dict(vec![
        ("deviceID".into(), Str(ID.into())),
        ("macAddress".into(), Str(ID.into())),
        ("name".into(), Str("airplay-rs".into())),
        ("model".into(), Str("AppleTV3,2".into())),
        ("sourceVersion".into(), Str("220.68".into())),
        ("features".into(), Int(features())),
        ("statusFlags".into(), Int(4)),
        ("vv".into(), Int(2)),
        ("pk".into(), Data(pk.to_vec())),
        ("displays".into(), Array(vec![display])),
    ]))
}

/// shairport-sync相当の音声専用ビット (参照実装の公開値。当方では実機未確認)
pub const AUDIO_FEATURES: u64 = 0x0001_C340_405D_4A00;

pub fn probe(default_features: u64) -> io::Result<()> {
    // 起動時に一度だけ決め、以後の/infoと広告で同じ値を使う
    let _ = ADVERTISED.set(
        std::env::var("AIRPLAY_FEATURES")
            .ok()
            .and_then(|v| u64::from_str_radix(v.trim_start_matches("0x"), 16).ok())
            .unwrap_or(default_features),
    );
    let listener = TcpListener::bind("0.0.0.0:7000")?;
    // 起動ごとに新しい識別鍵
    let id = Arc::new(SigningKey::from_bytes(&random()?));
    let pk: String = id.verifying_key().as_bytes().iter().map(|b| format!("{b:02x}")).collect();
    let mdns = Command::new("avahi-publish-service")
        .args(["airplay-rs", "_airplay._tcp", "7000"])
        .arg(format!("deviceid={ID}"))
        .arg(format!("features=0x{:X},0x{:X}", features() & 0xffff_ffff, features() >> 32))
        .args(["model=AppleTV3,2", "srcvers=220.68"])
        .arg(format!("pk={pk}"))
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
        let id = Arc::clone(&id);
        thread::spawn(move || {
            let _guard = guard;
            if let Err(e) = handle(stream, &id) {
                eprintln!("rtsp: {e}");
            }
        });
    }
    Ok(())
}

fn handle(s: TcpStream, id: &SigningKey) -> io::Result<()> {
    let mut verify = Verify::default();
    s.set_read_timeout(Some(Duration::from_secs(10)))?;
    s.set_write_timeout(Some(Duration::from_secs(10)))?;
    let mut setup = Setup::default();
    let mut session = Session::default();
    let mut encrypted = false;
    let mut r = BufReader::new(Channel::new(s));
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
        let mut request = vec![0; len as usize];
        r.read_exact(&mut request)?;
        println!("{} ({len} bytes)", head.escape_debug());
        let mut words = head.split_whitespace();
        let mut session_key = None;
        let (status, kind, body) = match (words.next(), words.next()) {
            (Some("GET"), Some("/info")) => (
                "200 OK",
                "application/x-apple-binary-plist",
                info(id.verifying_key().as_bytes()),
            ),
            (Some("POST"), Some("/pair-setup")) if request.len() == 32 => (
                "200 OK",
                "application/octet-stream",
                id.verifying_key().as_bytes().to_vec(),
            ),
            (Some("POST"), Some("/pair-setup")) => match setup.step(&request) {
                Ok((b, key)) => {
                    session_key = key;
                    ("200 OK", "application/octet-stream", b)
                }
                Err(e) => {
                    eprintln!("pairing: {e}");
                    // TLV: state=4, error=認証失敗
                    ("200 OK", "application/octet-stream", vec![6, 1, 4, 7, 1, 2])
                }
            },
            (Some("POST"), Some("/pair-verify")) => match verify.step(id, &request) {
                Ok(b) => {
                    if verify.done {
                        println!("pairing complete");
                    }
                    ("200 OK", "application/octet-stream", b)
                }
                Err(e) => {
                    eprintln!("pairing: {e}");
                    ("470 Connection Authorization Required", "application/octet-stream", Vec::new())
                }
            },
            (_, Some("/fp-setup")) => {
                println!("FairPlay is not supported; session cannot continue");
                ("501 Not Implemented", "application/octet-stream", Vec::new())
            }
            // ペアリング済みの接続だけが操作できる
            (Some(method), Some(path)) if encrypted || verify.done => {
                let r = session.handle(method, path, &request, encrypted)?;
                (r.status, "application/x-apple-binary-plist", r.body)
            }
            _ => ("470 Connection Authorization Required", "application/octet-stream", Vec::new()),
        };
        // 1回で送り、細切れの送信を避ける
        // 要求と同じプロトコル名で返す (/playはHTTP/1.1で届く場合がある)
        let proto = if head.ends_with("HTTP/1.1") { "HTTP/1.1" } else { "RTSP/1.0" };
        let mut response = format!(
            "{proto} {status}\r\nCSeq: {cseq}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        response.extend_from_slice(&body);
        r.get_mut().write_all(&response)?;
        // この応答までは平文。以後は暗号化する
        if let Some(key) = session_key {
            r.get_mut().enable(&key)?;
            encrypted = true;
            // 再生中は要求が途切れるので、無通信の許容を延ばす
            r.get_ref().inner().set_read_timeout(Some(Duration::from_secs(3600)))?;
            println!("encrypted control channel enabled");
        }
    }
}
