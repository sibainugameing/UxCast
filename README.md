# UxCast
    iPhone → UxPlay(通信・復号) → RTP → FFplay(全画面、受信と解析はFFmpeg) ※UxCastが起動と終了を管理
    URL(.m3u8) → UxCastの操作API(:7200) → FFplay

必要(Linux): Rust、ffmpeg(ffplay, ffprobe)、UxPlay 1.73以降、avahi-daemon、util-linux

    cargo test
    UXCAST_TOKEN=長い合言葉 cargo run --release     # 引数はuxplayへ渡る

FFplayは常に待ち受ける。待機中はウィンドウなし。映像が届くと全画面、切断の約2秒後に閉じる。

## HLS操作
    H='X-Token: 長い合言葉'; U=http://受信機のIP:7200
    curl -H "$H" --data-binary 'Content-Location: https://example.com/a.m3u8' $U/play
    curl -H "$H" -X POST "$U/rate?value=0"        # 一時停止(1で再開)
    curl -H "$H" -X POST "$U/scrub?position=60"
    curl -H "$H" $U/scrub
    curl -H "$H" -X POST $U/stop

## 環境変数
UXCAST_UXPLAY / UXCAST_FFPLAY: 実行ファイル。UXCAST_FFPLAY_ARGS: FFplayへの追加引数

## 制限
- 表示はsetpts=0でタイムスタンプを使わず即時出力
- H.264のみ。ハードウェアデコードは標準では未使用
- 映像と音声の厳密な同期なし
- HLSの再生位置は経過時間からの推定。シークは再読込
- iPhoneのAirPlayボタンは操作APIに届かない(`-- -hls` ならUxPlay側で再生)
- DRM(FairPlay Streaming)非対応
- 通信は暗号化なし。信頼できるLANで使う
