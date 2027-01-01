# airplay-rs v0.2 (Linux)

**独自実装では実機(iPhone/Mac)のミラーリングはまだできません。** 実機には `uxplay` サブコマンドを使ってください。

## 準備 (Debian/Ubuntu)
    sudo apt install cargo uxplay avahi-daemon avahi-utils gstreamer1.0-tools \
      gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-libav

## 使い方
    cargo build --release
    ./target/release/airplay-rs uxplay MyPC       # 実機用
    ./target/release/airplay-rs mirror            # 端末1
    ./target/release/airplay-rs send a.h264 127.0.0.1:7100 30   # 端末2
    cargo test && ./e2e.sh
    PCM_OUT=/tmp/a.pcm ./interop_hap.py  # AIRPLAY_AUDIOSINK="filesink location=/tmp/a.pcm" で probe 起動中に

環境変数: `AIRPLAY_DECODER`, `AIRPLAY_SINK`, `AIRPLAY_LISTEN`
表示に失敗する場合は `AIRPLAY_DECODER=decodebin` を試してください。

## HLS
    ./target/release/airplay-rs hls https://example.com/live.m3u8
    ./target/release/airplay-rs hls-server
    # URLを渡す
    curl -H 'Content-Type: text/parameters' --data-binary 'Content-Location: https://example.com/live.m3u8' http://127.0.0.1:7200/play
    # マニフェスト本文を渡す (参照は絶対URLのみ)
    curl -H 'Content-Type: application/vnd.apple.mpegurl' --data-binary @live.m3u8 http://127.0.0.1:7200/play
    curl -X POST http://127.0.0.1:7200/stop

`gst-play-1.0` (gstreamer1.0-plugins-base-apps) が必要です。200は受付を意味し、再生の失敗はサーバー側のログに出ます。本文は64KiBまでです。DRM付き配信と、iPhoneからの直接キャストは非対応です。
待受先は `AIRPLAY_HLS_LISTEN` で変えられますが、認証がないためLAN公開は信頼できる環境に限ってください。

## 状況
| 項目 | 状態 |
|---|---|
| 平文H.264の受信・デコード・表示 | 実装 (画面なしで確認) |
| 古いフレームの破棄、停止検出 | 実装 |
| HWデコーダ自動選択 | 実装 (実HWは未確認) |
| UxPlayの監視起動 | 実装 (実機は未確認) |
| /info | 実装 (実機は未確認) |
| ペアリング (PINなし旧方式) | 実装 (実機は未確認) |
| AirPlay 2一時ペアリング (PIN 3939)、制御通信の暗号化 | 実装 (実機は未確認) |
| URL再生 (SETUP, /play, /stop) | 実装 (実機は未確認) |
| AirPlay 2リアルタイムALAC音声 (`audio`) | 実験的。テストクライアントで確認、実機は未確認 |
| AACバッファ音声、PTP同期、音量操作 | 未実装 |
| 映像ストリーム、fp-setup | 未実装 |
| FairPlay、実機映像の復号 | 未実装 (対象外) |
| 音声、映像同期 | 独自実装は未対応 |

`uxplay` は `-vsync no` を使うため、音と映像がずれる場合があります。
異常終了は再起動しますが、固まった状態は検出できません。
