use std::io;
use std::process::{Child, ChildStdin, Command, Stdio};

const DECODERS: [&str; 5] = ["vah264dec", "vaapih264dec", "v4l2h264dec", "nvh264dec", "avdec_h264"];

fn exists(element: &str) -> bool {
    Command::new("gst-inspect-1.0")
        .args(["--exists", element])
        .status()
        .is_ok_and(|s| s.success())
}

/// AIRPLAY_DECODER指定を優先し、なければハードウェアから順に探す
pub fn detect_decoder() -> String {
    std::env::var("AIRPLAY_DECODER").unwrap_or_else(|_| {
        DECODERS
            .into_iter()
            .find(|d| exists(d))
            .unwrap_or("decodebin")
            .into()
    })
}

pub fn sink() -> String {
    std::env::var("AIRPLAY_SINK").unwrap_or_else(|_| "autovideosink".into())
}

/// デコードと表示はGStreamerの別プロセス
pub struct Player {
    child: Child,
}

impl Player {
    pub fn spawn(decoder: &str) -> io::Result<(Self, ChildStdin)> {
        // デコード後は最新の1枚だけを保持する
        let pipeline = format!(
            "fdsrc fd=0 ! h264parse ! {decoder} ! \
             queue max-size-buffers=1 max-size-bytes=0 max-size-time=0 leaky=downstream ! \
             videoconvert ! {} sync=false",
            sink()
        );
        let mut child = Command::new("gst-launch-1.0")
            .arg("-q")
            .args(pipeline.split_whitespace())
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|e| io::Error::new(e.kind(), format!("cannot start gst-launch-1.0: {e}")))?;
        let stdin = child.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
        Ok((Self { child }, stdin))
    }

    /// stdinを閉じた後に呼ぶ。終了しなければ強制終了する
    pub fn finish(mut self) -> io::Result<()> {
        for _ in 0..300 {
            if let Some(status) = self.child.try_wait()? {
                return if status.success() {
                    Ok(())
                } else {
                    Err(io::Error::other(format!("gstreamer failed: {status}")))
                };
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        Err(io::Error::other("gstreamer did not exit"))
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
