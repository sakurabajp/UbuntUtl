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
| シーンの切り替え・作成 | ツールバー左端のシーン選択(「新しいシーン…」)、⚙ でシーンの設定 |
| 3D 回転 | プロパティの「拡張描画に切り替え」(X/Y/Z 軸回転・縦横比・中心・裏面を表示しない) |

### カメラ制御とシーン

- **カメラ制御**: 「オブジェクト追加 → カメラ制御」で置くと、それより下のレイヤーにある
  「カメラ制御の対象」にチェックしたオブジェクトが、カメラ(位置・目標・目標レイヤー・傾き・視野角)から見た 3D で描かれます。
  カメラ制御が無くても、Z を大きくすると奥に行き小さく見えます(既定のカメラは Z=-1024)。
  描画順はレイヤー順のままです(Z バッファ・シャドウ・深度ぼけは未対応)。
- **シーン**: Root のほかにシーン 1〜49 を作れます。シーンごとに大きさと背景の透過を設定でき、
  「シーン」オブジェクト(番号で指定)で別のシーンに画像として、「シーン(音声)」で音声として配置できます。
  プレビュー・再生は編集中のシーン、**動画ファイルの出力は常に Root** です。
  `.utl` は全シーンを保存し、`.exo` には編集中のシーンだけが入ります(参照先のシーンは AviUtl 側で用意してください)。
  見本: `examples/scenes.utl`、`examples/camera.utl`
| タイムライン拡大縮小 | Ctrl+ホイール |
| 横スクロール | Shift+ホイール |
| 素材の追加 | ファイルをウィンドウへドラッグ&ドロップ |

## 設定と自動保存

- 設定(.exo のパス変換ルール・出力設定・プレビュー画質・最近使ったファイル)は `~/.config/ubuntutl/settings.ini`、
  ウィンドウやパネルの配置は eframe が `~/.local/share/` 以下に保存します。
- 未保存の変更は 60 秒ごとに `~/.local/share/ubuntutl/autosave/` へ自動保存されます。
  異常終了した場合、次の起動時に復元するか確認されます(正常終了・保存・破棄で自動保存は消えます)。

## 重い素材の扱い

- **プロキシ**: 「プロキシ」メニュー、またはタイムラインの右クリックから、動画の縮小版(既定は高さ 540、
  全フレームがキーフレーム)を作れます。作成はバックグラウンドで行い、ステータスバーで進捗確認・中止ができます。
  プレビューだけがプロキシを使い、**書き出しは常に元の動画から**行います。保存先は `~/.cache/ubuntutl/proxy`
  (メニューから削除可)。元の動画を書き換えると、そのプロキシは使われなくなります。
- **ハードウェアデコード(VA-API)**: 「設定」メニューで切り替え(既定でオン)。使えない環境や非対応の形式では
  自動的にソフトウェアでデコードします。メニューにマウスを乗せると状態を確認できます。
  Intel GPU では `sudo apt install intel-media-va-driver-non-free`(または `intel-media-va-driver`)が必要です。
  環境変数 `UTL_HWDEC=off` で無効化、`UTL_VAAPI_DEVICE=/dev/dri/renderD129` でデバイスを指定できます。
- 複数の動画は並列にデコードし、何も変わっていないときはプレビューを合成し直しません。

## 動画ファイルの出力

- 静止画: 「ファイル → 現在のフレームを画像で保存…」で、プレビュー中のフレームを原寸の PNG で保存します。

- 画面から: 「ファイル → 動画ファイルを出力…」で範囲・画質(CRF)・速度・エンコーダ・音声の有無を選び、出力先を指定します。
  出力はバックグラウンドで行われ、進捗の確認と中断ができます。
- コマンドラインから(画面を開かずに出力):

```sh
ubuntutl --export project.utl out.mp4 [--crf 20] [--preset medium] [--encoder x264|auto|vaapi|nvenc] [--no-audio] [--range 1-300]
ubuntutl --still project.utl out.png [--frame 30]   # 1 フレームを PNG で保存(編集中のシーン)
```

形式は mp4(H.264 + AAC、BT.709)。画像サイズは縦横とも偶数にしてください。
エンコーダは既定で x264(ソフトウェア)。VA-API(Intel/AMD)・NVENC(NVIDIA)を選ぶと速くなりますが、
同じ画質設定でもファイルは大きくなりがちです。使えない環境では x264 で書き出し、警告で知らせます。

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
