# UbuntUtl

Ubuntu で動く、AviUtl 拡張編集風のレイヤー型動画編集ソフト(開発初期段階)。

- 言語: Rust / GUI: egui (eframe)
- プロジェクト形式 `.utl` は AviUtl の `.exo` と同じ構造(UTF-8 テキスト)
- AviUtl 向けに `.exo` をエクスポート / インポートできる

## ビルドと実行

```sh
cargo run --release                       # 起動
cargo run --release -- examples/sample.utl  # サンプルを開く
cargo run --release -- examples/midpoints.utl  # 中間点・縁取り・ぼかしのサンプル
cargo run --release -- examples/features.utl   # フィルタ効果・クリッピング・合成モード・グループ制御
cargo test                                # テスト
```

必要なもの:
- Rust 1.91 以上
- FFmpeg の開発パッケージと日本語フォント
- Vulkan(または OpenGL)が使える GPU

```sh
sudo apt install libavcodec-dev libavformat-dev libavutil-dev libswscale-dev libswresample-dev libasound2-dev pkg-config clang fonts-noto-cjk
```

FFmpeg が無い環境では、`crates/utl-media/Cargo.toml` の `default = ["ffmpeg"]` を `default = []` にするとビルドできます
(その場合、動画・画像は表示されません)。

## 操作

| 操作 | キー / マウス |
|---|---|
| 再生 / 停止 | Space |
| 1 フレーム移動 | ← / → |
| 先頭 / 末尾 | Home / End |
| 分割 | S(選択オブジェクトを現在フレームで) |
| 中間点を追加 | P(選択オブジェクトの現在フレームに)/ 右クリック →「ここに中間点を追加」 |
| 中間点を移動・削除 | タイムライン上の白い線をドラッグ / 右クリック →「中間点を削除」 |
| スナップを一時的に無効 | Alt を押しながらドラッグ |
| プレビュー上で移動 | プレビューのオブジェクトをドラッグ(Shift で水平/垂直に固定) |
| レイヤーの表示/ロック | レイヤー見出しの ● / 鍵 をクリック |
| プレビュー画質 | ツールバーの「プレビュー」(自動 / 100% / 50% / 25%) |
| 削除 | Delete |
| 複数選択 | Ctrl+クリック / Ctrl+空き領域をドラッグで範囲選択 / Ctrl+A ですべて |
| コピー / 切り取り / 貼り付け | Ctrl+C / Ctrl+X / Ctrl+V(現在フレームに、重ならないレイヤーへ) |
| グループ化 / 解除 | Ctrl+G / Ctrl+Shift+G(グループのオブジェクトはまとめて選択・移動) |
| 元に戻す / やり直し | Ctrl+Z / Ctrl+Y |
| 保存 / 開く / 新規 | Ctrl+S / Ctrl+O / Ctrl+N |
| タイムライン拡大縮小 | Ctrl+ホイール |
| 横スクロール | Shift+ホイール |
| 素材の追加 | ファイルをウィンドウへドラッグ&ドロップ |

## 設定と自動保存

- 設定(.exo のパス変換ルール・出力設定・プレビュー画質・最近使ったファイル)は `~/.config/ubuntutl/settings.ini`、
  ウィンドウやパネルの配置は eframe が `~/.local/share/` 以下に保存します。
- 未保存の変更は 60 秒ごとに `~/.local/share/ubuntutl/autosave/` へ自動保存されます。
  異常終了した場合、次の起動時に復元するか確認されます(正常終了・保存・破棄で自動保存は消えます)。

## 動画ファイルの出力

- 画面から: 「ファイル → 動画ファイルを出力…」で範囲・画質(CRF)・速度・音声の有無を選び、出力先を指定します。
  出力はバックグラウンドで行われ、進捗の確認と中断ができます。
- コマンドラインから(画面を開かずに出力):

```sh
ubuntutl --export project.utl out.mp4 [--crf 20] [--preset medium] [--no-audio] [--range 1-300]
```

形式は mp4(H.264 / libx264 + AAC、BT.709)。画像サイズは縦横とも偶数にしてください。

## AviUtl への引き継ぎ

1. 「ファイル → AviUtl .exo をエクスポート」で、Linux→Windows のパス変換ルールを設定して書き出す
2. AviUtl で同じ解像度・フレームレートの新規プロジェクトを作り、`.exo` をタイムラインへドロップ
3. AviUtl 側で `.aup` として保存

## 構成

```
crates/
├─ utl-core    データモデル(GUI 非依存): プロジェクト / オブジェクト / フィルタ / 評価 / Undo
├─ utl-format  .utl 保存・読込、.exo 入出力(Shift_JIS・パス変換)
├─ utl-media   FFmpeg による動画・画像のデコード(バックグラウンドスレッド + フレームキャッシュ)
├─ utl-render  wgpu による GPU 合成、テキスト(cosmic-text)・図形(tiny-skia)のラスタライズ
├─ utl-audio   音声クリップ管理・ミキサー・cpal による再生(再生時の基準クロック)
├─ utl-export  動画ファイル(mp4)への書き出し
└─ ubuntutl    GUI アプリ(egui / eframe の wgpu バックエンド)
```

設計の詳細は [docs/DESIGN.md](docs/DESIGN.md) を参照。
