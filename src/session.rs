//! ペアリング後の要求。URL再生と、リアルタイムALAC音声に対応。映像ストリームは非対応
use crate::audio::AudioStream;
use crate::bplist::{decode, encode, get_str, Value};
use crate::hls::Playback;
use std::io;
use std::net::TcpListener;

/// 接続ごとの状態。切断で再生も止まる
#[derive(Default)]
pub struct Session {
    events: Option<TcpListener>,
    playback: Option<Playback>,
    audio: Option<AudioStream>,
}

pub struct Reply {
    pub status: &'static str,
    pub body: Vec<u8>,
}

fn reply(status: &'static str) -> Reply {
    Reply { status, body: Vec::new() }
}

fn content_location(body: &[u8]) -> Option<String> {
    get_str(body, "Content-Location").or_else(|| {
        std::str::from_utf8(body)
            .ok()?
            .lines()
            .find_map(|l| l.strip_prefix("Content-Location:"))
            .map(|u| u.trim().to_string())
    })
}

fn int(v: &Value, key: &str) -> Option<u64> {
    match v.get(key) {
        Some(Value::Int(n)) => Some(*n),
        _ => None,
    }
}

impl Session {
    /// 鍵(shk)は暗号化された制御通信で届く。それ以外の鍵の入手経路は持たない
    fn setup_stream(&mut self, streams: &Value) -> io::Result<Reply> {
        let Value::Array(list) = streams else {
            return Ok(reply("400 Bad Request"));
        };
        let [s] = list.as_slice() else {
            return Ok(reply("501 Not Implemented"));
        };
        let (kind, codec) = (int(s, "type"), int(s, "ct"));
        let spf = int(s, "spf").unwrap_or(352);
        // type 96 = リアルタイム音声, ct 2 = ALAC
        if kind != Some(96) || codec != Some(2) || spf != 352 {
            eprintln!("unsupported stream: type={kind:?} ct={codec:?} spf={spf}");
            return Ok(reply("501 Not Implemented"));
        }
        let Some(Value::Data(shk)) = s.get("shk") else {
            return Ok(reply("400 Bad Request"));
        };
        let Ok(key) = <[u8; 32]>::try_from(shk.as_slice()) else {
            return Ok(reply("400 Bad Request"));
        };
        self.audio = None;
        let audio = AudioStream::start(key)?;
        let stream = Value::Dict(vec![
            ("type".into(), Value::Int(96)),
            ("dataPort".into(), Value::Int(audio.data_port.into())),
            ("controlPort".into(), Value::Int(audio.control_port.into())),
        ]);
        self.audio = Some(audio);
        Ok(Reply {
            status: "200 OK",
            body: encode(&Value::Dict(vec![("streams".into(), Value::Array(vec![stream]))])),
        })
    }

    pub fn handle(
        &mut self,
        method: &str,
        path: &str,
        body: &[u8],
        encrypted: bool,
    ) -> io::Result<Reply> {
        if method == "SETUP" {
            if let Some(streams) = decode(body).as_ref().and_then(|v| v.get("streams")) {
                return if encrypted {
                    self.setup_stream(streams)
                } else {
                    Ok(reply("501 Not Implemented"))
                };
            }
        }
        Ok(match (method, path.split('?').next().unwrap_or(path)) {
            ("SETUP", _) => {
                // 相手が接続できるよう待受だけ用意する (イベントは送らない)
                let listener = match self.events.take() {
                    Some(l) => l,
                    None => TcpListener::bind("0.0.0.0:0")?,
                };
                let port = listener.local_addr()?.port();
                self.events = Some(listener);
                Reply {
                    status: "200 OK",
                    body: encode(&Value::Dict(vec![
                        ("eventPort".into(), Value::Int(port.into())),
                        ("timingPort".into(), Value::Int(0)),
                    ])),
                }
            }
            ("RECORD", _) => reply("200 OK"),
            // 生存確認のみ
            ("POST", "/feedback") => reply("200 OK"),
            ("POST", "/play") => match content_location(body) {
                Some(url) => {
                    self.playback = None; // 前の再生を先に止める
                    match Playback::url(&url) {
                        Ok(p) => {
                            self.playback = Some(p);
                            reply("200 OK")
                        }
                        Err(e) => {
                            eprintln!("play: {e}");
                            reply("400 Bad Request")
                        }
                    }
                }
                None => reply("400 Bad Request"),
            },
            ("POST", "/stop") | ("TEARDOWN", _) => {
                self.playback = None;
                self.audio = None;
                reply("200 OK")
            }
            _ => reply("501 Not Implemented"),
        })
    }
}
