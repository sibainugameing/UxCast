//! ペアリング後の要求。URL再生をHLS再生につなぐ。映像/音声ストリームは非対応
use crate::bplist::{encode, get_str, has_key, Value};
use crate::hls::Playback;
use std::io;
use std::net::TcpListener;

/// 接続ごとの状態。切断で再生も止まる
#[derive(Default)]
pub struct Session {
    events: Option<TcpListener>,
    playback: Option<Playback>,
}

pub struct Reply {
    pub status: &'static str,
    pub body: Vec<u8>,
}

fn reply(status: &'static str) -> Reply {
    Reply { status, body: Vec::new() }
}

fn content_location(body: &[u8]) -> Option<&str> {
    get_str(body, "Content-Location").or_else(|| {
        std::str::from_utf8(body)
            .ok()?
            .lines()
            .find_map(|l| l.strip_prefix("Content-Location:"))
            .map(str::trim)
    })
}

impl Session {
    pub fn handle(&mut self, method: &str, path: &str, body: &[u8]) -> io::Result<Reply> {
        Ok(match (method, path.split('?').next().unwrap_or(path)) {
            // ミラーや音声のストリーム要求は受けない
            ("SETUP", _) if has_key(body, "streams") => reply("501 Not Implemented"),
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
                        ("eventPort", Value::Int(port.into())),
                        ("timingPort", Value::Int(0)),
                    ])),
                }
            }
            ("RECORD", _) => reply("200 OK"),
            ("POST", "/play") => match content_location(body) {
                Some(url) => {
                    self.playback = None; // 前の再生を先に止める
                    match Playback::url(url) {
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
                reply("200 OK")
            }
            _ => reply("501 Not Implemented"),
        })
    }
}
