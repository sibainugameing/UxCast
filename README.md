# airrs
UxPlay(通信・復号) --RTP/localhost--> mpv(デコード・表示・音声)、全体を airrs(Rust) が監督。

必要: Rust、UxPlay 1.73以降(-vrtp/-artp対応)、mpv、avahi-daemon
(UxPlay自体は引き続きGStreamerライブラリを使う。画面描画はしない)

    cargo run --release                  # 引数はuxplayへ渡る
    AIRRS_UXPLAY=/path/to/uxplay cargo run --release
    AIRRS_MPV_ARGS="--hwdec=no --vo=x11" cargo run --release   # GPU周りで落ちる場合

SSHから本体の画面に出す: DISPLAY=:0 XAUTHORITY=~/.Xauthority を指定(環境により値は異なる)。
--vo=drm は、デスクトップが動いていないローカルコンソール向け。

制限: H.264のみ。映像と音声の厳密な同期はしない。
