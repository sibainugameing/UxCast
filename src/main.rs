//! UxCast: UxPlay(通信・復号)の出力を受け、FFplayで全画面表示する。
mod control;
mod media;

use std::collections::HashSet;
use std::env;
use std::fs;
use std::io;
use std::net::{TcpListener, UdpSocket};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

pub fn var(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.into())
}

/// 親が終了したら子も終了するコマンドを作る(util-linuxのsetpriv)。
pub fn command(program: &str) -> Command {
    let mut c = Command::new("setpriv");
    c.args(["--pdeathsig", "KILL", "--", program]);
    c
}

#[derive(Default)]
pub struct Shared {
    /// iPhoneが接続中
    pub active: AtomicBool,
    /// 再接続が必要(UxPlayを再起動する)
    pub reset: AtomicBool,
}

/// /proc/net/tcp の内容に、指定ソケットの確立済み接続があるか。
fn established(table: &str, inodes: &HashSet<String>) -> bool {
    table.lines().skip(1).any(|line| {
        let f: Vec<&str> = line.split_whitespace().collect();
        f.len() > 9 && f[3] == "01" && inodes.contains(f[9])
    })
}

fn connected(pid: u32) -> bool {
    let Ok(fds) = fs::read_dir(format!("/proc/{pid}/fd")) else { return false };
    let inodes: HashSet<String> = fds
        .flatten()
        .filter_map(|e| fs::read_link(e.path()).ok())
        .filter_map(|l| Some(l.to_str()?.strip_prefix("socket:[")?.strip_suffix(']')?.to_string()))
        .collect();
    ["/proc/net/tcp", "/proc/net/tcp6"]
        .iter()
        .any(|p| fs::read_to_string(p).is_ok_and(|t| established(&t, &inodes)))
}

fn main() -> io::Result<()> {
    let shared = Arc::new(Shared::default());

    // 操作API。トークン未設定ならこのPC内からのみ
    let token = env::var("UXCAST_TOKEN").ok().filter(|t| !t.is_empty());
    let host = if token.is_some() { "0.0.0.0" } else { "127.0.0.1" };
    let listener = TcpListener::bind((host, 7200))?;
    thread::spawn(move || control::serve(listener, token));

    let video = UdpSocket::bind("127.0.0.1:5000")?;
    let audio = UdpSocket::bind("127.0.0.1:5002")?;
    for (socket, is_video) in [(video, true), (audio, false)] {
        let s = shared.clone();
        thread::spawn(move || {
            if let Err(e) = media::receive(socket, is_video, &s) {
                eprintln!("receiver: {e}");
                std::process::exit(1);
            }
        });
    }

    let mut uxplay = command(&var("UXCAST_UXPLAY", "uxplay"));
    uxplay
        .args(["-n", "UxCast"])
        .args(["-vrtp", "config-interval=1 ! udpsink host=127.0.0.1 port=5000"])
        .args(["-artp", "pt=96 ! udpsink host=127.0.0.1 port=5002"])
        .args(env::args().skip(1));

    let mut child: Option<Child> = None;
    let mut started: Option<Instant> = None;
    let mut seen = Instant::now();
    loop {
        if let Some(c) = &mut child {
            let reset = shared.reset.swap(false, Ordering::SeqCst);
            if reset {
                let _ = c.kill();
                let _ = c.wait();
                child = None;
            } else if let Some(status) = c.try_wait()? {
                eprintln!("uxplay exited: {status}");
                child = None;
            } else if connected(c.id()) {
                seen = Instant::now();
                shared.active.store(true, Ordering::SeqCst);
            } else if seen.elapsed() > Duration::from_secs(2) {
                shared.active.store(false, Ordering::SeqCst);
            }
        }
        if child.is_none() {
            shared.active.store(false, Ordering::SeqCst);
            // 起動間隔は2秒以上
            if started.map_or(true, |t| t.elapsed() >= Duration::from_secs(2)) {
                started = Some(Instant::now());
                match uxplay.spawn() {
                    Ok(c) => child = Some(c),
                    Err(e) => eprintln!("uxplay: {e}"),
                }
            }
        }
        sleep(Duration::from_millis(200));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_established_socket() {
        let table = "header\n 0: A:1 B:2 01 0:0 0:0 0 1000 0 4242 1\n";
        let mine = HashSet::from(["4242".to_string()]);
        assert!(established(table, &mine));
        assert!(!established(&table.replace(" 01 ", " 0A "), &mine));
    }
}
