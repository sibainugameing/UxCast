# UxCast
- ミラーリング: UxPlay(通信・復号) → RTP → mpv
- HLS: HTTP/RTSPの操作API(:7100) → mpv
DRM(FairPlay Streaming)の動画は非対応。

必要: Rust、UxPlay 1.73以降、mpv、avahi-daemon

    UXCAST_TOKEN=長い合言葉 cargo run --release

## HLSの操作
    H='X-Token: 長い合言葉'; U=http://受信機のIP:7100
    curl -H "$H" --data-binary 'Content-Location: https://example.com/a.m3u8' $U/play
    curl -H "$H" -X POST "$U/rate?value=0"       # 一時停止(1で再開)
    curl -H "$H" -X POST "$U/scrub?position=60"  # 60秒へ
    curl -H "$H" $U/scrub                        # 再生位置
    curl -H "$H" -X POST $U/stop

通信は暗号化されないので、信頼できるLANでのみ使う。

## iPhoneのAirPlayボタン
このAPIはAirPlayとして検出されない(ペアリング未実装)。
YouTubeのAirPlay動画は `cargo run --release -- -hls` でUxPlayに任せる。
この場合の描画はUxPlayのGStreamer。
