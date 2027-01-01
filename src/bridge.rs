//! 独自受信が完成するまでのつなぎ: UxPlayの監視起動
use crate::video::{detect_decoder, sink};
use std::io;
use std::process::Command;
use std::thread::sleep;
use std::time::{Duration, Instant};

pub fn run(name: &str) -> io::Result<()> {
    let (decoder, sink) = (detect_decoder(), sink());
    let mut wait = 1;
    loop {
        let start = Instant::now();
        eprintln!("starting uxplay: decoder={decoder}, sink={sink}");
        let status = Command::new("uxplay")
            .args(["-n", name, "-nh", "-nohold", "-vsync", "no", "-p"])
            .args(["-vd", &decoder, "-vs", &sink])
            .status()
            .map_err(|e| io::Error::new(e.kind(), format!("cannot start uxplay: {e}")))?;
        if status.success() {
            return Ok(());
        }
        if start.elapsed() > Duration::from_secs(60) {
            wait = 1;
        }
        eprintln!("uxplay exited ({status}); restart in {wait}s");
        sleep(Duration::from_secs(wait));
        wait = (wait * 2).min(30);
    }
}
