#![forbid(unsafe_code)]
mod audio;
mod bplist;
mod bridge;
mod hap;
mod hls;
mod mirror;
mod pairing;
mod rtsp;
mod sender;
mod session;
mod video;

use std::{env, io, net::TcpListener};

const USAGE: &str = "usage:
  airplay-rs uxplay [name]              実機用: UxPlayを低遅延設定で起動し自動再起動
  airplay-rs replay <file.h264> [fps]   デコードと表示の確認
  airplay-rs mirror                     平文ミラーストリームを受信
  airplay-rs send <file.h264> <addr> [fps]  mirrorへのテスト送信
  airplay-rs hls <url>                  HLSを再生
  airplay-rs hls-server                 POST /play でURL/マニフェストを受け取る
  airplay-rs audio                      AirPlay 2音声受信 (実験的)
  airplay-rs probe                      :7000 のRTSP要求を記録
env: AIRPLAY_DECODER, AIRPLAY_SINK, AIRPLAY_LISTEN (既定 127.0.0.1:7100)";

fn parse_fps(s: Option<&String>) -> io::Result<u32> {
    match s {
        None => Ok(30),
        Some(s) => s
            .parse()
            .ok()
            .filter(|f| (1..=240).contains(f))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "fps must be 1-240")),
    }
}

fn run(args: &[String]) -> io::Result<()> {
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    match a.as_slice() {
        ["uxplay", rest @ ..] => bridge::run(rest.first().copied().unwrap_or("airplay-rs")),
        ["replay", file, ..] => sender::replay(file, parse_fps(args.get(2))?),
        ["send", file, addr, ..] => sender::send(file, addr, parse_fps(args.get(3))?),
        ["mirror"] => {
            let addr = env::var("AIRPLAY_LISTEN").unwrap_or_else(|_| "127.0.0.1:7100".into());
            let listener = TcpListener::bind(&addr)?;
            let decoder = video::detect_decoder();
            eprintln!("listening on {addr}, decoder={decoder}");
            for stream in listener.incoming() {
                // 1接続ずつ処理。失敗しても待受は継続する
                match stream.and_then(|s| mirror::serve(s, &decoder)) {
                    Ok(n) => eprintln!("session end: {n} packets"),
                    Err(e) => eprintln!("session error: {e}"),
                }
            }
            Ok(())
        }
        ["hls", url] => hls::play(url),
        ["hls-server"] => hls::serve(),
        ["probe"] => rtsp::probe(0x5A7F_FEE6),
        ["audio"] => rtsp::probe(rtsp::AUDIO_FEATURES),
        _ => {
            eprintln!("{USAGE}");
            Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid arguments"))
        }
    }
}

fn main() -> std::process::ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}
