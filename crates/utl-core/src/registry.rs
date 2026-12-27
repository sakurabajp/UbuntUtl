//! 組み込みフィルタ(オブジェクト・フィルタ効果)の定義表。
//!
//! フィルタ名・パラメータ名・並び順・小数桁は AviUtl 拡張編集の `.exo` 出力に合わせている。
//! ここに無いフィルタも読み込み時は `Value::Raw` として保持され、そのまま書き出される。

use crate::value::{Color, Track, Value};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ParamKind {
    /// トラックバー(開始値・終了値・移動方法)
    Track { decimals: u8, min: f64, max: f64 },
    Int { min: i64, max: i64 },
    Bool,
    Color,
    Text,
    Path,
    Str,
}

impl ParamKind {
    /// 文字列から値を作る。解釈できない場合は `Value::Raw`。
    /// `Text` / `Path` は保存形式ごとのデコード後の文字列を渡すこと。
    pub fn parse(&self, s: &str) -> Value {
        let parsed = match self {
            ParamKind::Track { .. } => Track::parse(s).map(Value::Track),
            ParamKind::Int { .. } => s.trim().parse().ok().map(Value::Int),
            ParamKind::Bool => match s.trim() {
                "0" => Some(Value::Bool(false)),
                "1" => Some(Value::Bool(true)),
                _ => None,
            },
            ParamKind::Color => Color::parse_hex(s).map(Value::Color),
            ParamKind::Text => Some(Value::Text(s.to_string())),
            ParamKind::Path => Some(Value::Path(s.to_string())),
            ParamKind::Str => Some(Value::Str(s.to_string())),
        };
        parsed.unwrap_or_else(|| Value::Raw(s.to_string()))
    }

    /// 値を `.exo` 形式の文字列にする(Text / Path はそのままの文字列を返す)。
    pub fn format(&self, v: &Value) -> String {
        format_value(Some(self), v)
    }
}

/// 値を文字列化する。`kind` が分かればトラックの小数桁に使う。
pub fn format_value(kind: Option<&ParamKind>, v: &Value) -> String {
    match v {
        Value::Track(t) => {
            let decimals = match kind {
                Some(ParamKind::Track { decimals, .. }) => *decimals,
                _ => 1,
            };
            t.format(decimals)
        }
        Value::Int(i) => i.to_string(),
        Value::Bool(b) => if *b { "1" } else { "0" }.to_string(),
        Value::Color(c) => c.to_hex(),
        Value::Text(s) | Value::Path(s) | Value::Str(s) | Value::Raw(s) => s.clone(),
    }
}

#[derive(Debug)]
pub struct ParamDef {
    pub key: &'static str,
    pub kind: ParamKind,
    /// `.exo` 形式でのデフォルト値
    pub default: &'static str,
}

impl ParamDef {
    pub fn default_value(&self) -> Value {
        self.kind.parse(self.default)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterRole {
    /// オブジェクト本体(動画ファイル・テキスト等)。必ずフィルタ列の先頭
    Source,
    /// フィルタ効果(ぼかし等)
    Effect,
    /// 標準描画 / 標準再生。必ずフィルタ列の末尾
    Output,
}

#[derive(Debug)]
pub struct FilterDef {
    pub name: &'static str,
    pub role: FilterRole,
    /// 音声系フィルタか
    pub audio: bool,
    pub params: &'static [ParamDef],
}

impl FilterDef {
    pub fn param(&self, key: &str) -> Option<&'static ParamDef> {
        self.params.iter().find(|p| p.key == key)
    }
}

const fn tr(key: &'static str, decimals: u8, min: f64, max: f64, default: &'static str) -> ParamDef {
    ParamDef { key, kind: ParamKind::Track { decimals, min, max }, default }
}
const fn int(key: &'static str, min: i64, max: i64, default: &'static str) -> ParamDef {
    ParamDef { key, kind: ParamKind::Int { min, max }, default }
}
const fn flag(key: &'static str, default: &'static str) -> ParamDef {
    ParamDef { key, kind: ParamKind::Bool, default }
}
const fn color(key: &'static str, default: &'static str) -> ParamDef {
    ParamDef { key, kind: ParamKind::Color, default }
}
const fn text(key: &'static str) -> ParamDef {
    ParamDef { key, kind: ParamKind::Text, default: "" }
}
const fn path(key: &'static str) -> ParamDef {
    ParamDef { key, kind: ParamKind::Path, default: "" }
}
const fn string(key: &'static str, default: &'static str) -> ParamDef {
    ParamDef { key, kind: ParamKind::Str, default }
}

pub const VIDEO_FILE: &str = "動画ファイル";
pub const IMAGE_FILE: &str = "画像ファイル";
pub const AUDIO_FILE: &str = "音声ファイル";
pub const TEXT: &str = "テキスト";
pub const SHAPE: &str = "図形";
pub const STANDARD_DRAW: &str = "標準描画";
pub const STANDARD_PLAY: &str = "標準再生";
pub const GROUP_CONTROL: &str = "グループ制御";
pub const EXTENDED_DRAW: &str = "拡張描画";
pub const CAMERA_CONTROL: &str = "カメラ制御";
pub const SCENE: &str = "シーン";
pub const SCENE_AUDIO: &str = "シーン(音声)";
pub const SCENE_CHANGE: &str = "シーンチェンジ";
pub const TIME_CONTROL: &str = "時間制御";
pub const PREV_OBJECT: &str = "直前オブジェクト";
pub const PARTIAL_FILTER: &str = "部分フィルタ";

/// 部分フィルタの形
pub const PARTIAL_SHAPES: [&str; 2] = ["円", "四角形"];

/// テキストの揃え位置(`align` の値の順。AviUtl の表記)。9 以降は縦書き
pub const TEXT_ALIGNS: [&str; 18] = [
    "左寄せ[上]",
    "中央揃え[上]",
    "右寄せ[上]",
    "左寄せ[中]",
    "中央揃え[中]",
    "右寄せ[中]",
    "左寄せ[下]",
    "中央揃え[下]",
    "右寄せ[下]",
    "縦書 上寄[右]",
    "縦書 中央[右]",
    "縦書 下寄[右]",
    "縦書 上寄[中]",
    "縦書 中央[中]",
    "縦書 下寄[中]",
    "縦書 上寄[左]",
    "縦書 中央[左]",
    "縦書 下寄[左]",
];

/// テキストの文字装飾(`type`)
pub const TEXT_DECORATIONS: [&str; 5] = ["標準文字", "影付き文字", "影付き文字(薄)", "縁取り文字", "縁取り文字(細)"];

/// 図形の種類(`type`)
pub const SHAPE_TYPES: [&str; 7] = ["背景", "円", "四角形", "三角形", "五角形", "六角形", "星型"];

/// グラデーションの形状(`type`)
pub const GRADIENT_SHAPES: [&str; 4] = ["線", "円", "四角形", "凸形"];

/// 番号で持つパラメータの選択肢の名前(値 = 添字)。名前で選べるものだけ
pub fn choices(filter: &str, key: &str) -> Option<&'static [&'static str]> {
    Some(match (filter, key) {
        (TEXT, "align") => &TEXT_ALIGNS,
        (TEXT, "type") => &TEXT_DECORATIONS,
        (SHAPE, "type") => &SHAPE_TYPES,
        (SCENE_CHANGE, "type") => &SCENE_CHANGE_TYPES,
        (PARTIAL_FILTER, "type") => &PARTIAL_SHAPES,
        ("グラデーション", "type") => &GRADIENT_SHAPES,
        _ => return None,
    })
}

/// シーンチェンジの種類(`type` の値の順)
pub const SCENE_CHANGE_TYPES: [&str; 9] = [
    "クロスフェード",
    "フェードアウトイン",
    "スライド(左へ)",
    "スライド(上へ)",
    "ズーム",
    "ワイプ(左から)",
    "ワイプ(上から)",
    "ワイプ(円)",
    "ブラインド",
];

static FILTERS: &[FilterDef] = &[
    // ---- オブジェクト本体(映像) ----
    FilterDef {
        name: VIDEO_FILE,
        role: FilterRole::Source,
        audio: false,
        params: &[
            // 秒(素材の先頭が 0)。AviUtl 1 の .exo では素材のフレーム番号(1 始まり)なので、読み書きで変換する
            tr("再生位置", 3, 0.0, 9_999_999.0, "0.000"),
            tr("再生速度", 1, -2000.0, 2000.0, "100.0"),
            flag("ループ再生", "0"),
            flag("アルファチャンネルを読み込む", "0"),
            path("file"),
        ],
    },
    FilterDef { name: IMAGE_FILE, role: FilterRole::Source, audio: false, params: &[path("file")] },
    // 注: シーン / シーン(音声) の .exo でのパラメータ名は未確認(docs/DESIGN.md 参照)
    FilterDef {
        name: SCENE,
        role: FilterRole::Source,
        audio: false,
        params: &[
            tr("再生位置", 0, 1.0, 9_999_999.0, "1"),
            tr("再生速度", 1, -2000.0, 2000.0, "100.0"),
            flag("ループ再生", "0"),
            int("scene", 0, 49, "1"),
        ],
    },
    FilterDef {
        name: TEXT,
        role: FilterRole::Source,
        audio: false,
        params: &[
            tr("サイズ", 0, 1.0, 1000.0, "34"),
            tr("表示速度", 1, 0.0, 800.0, "0.0"),
            flag("文字毎に個別オブジェクト", "0"),
            flag("移動座標上に表示する", "0"),
            flag("自動スクロール", "0"),
            flag("B", "0"),
            flag("I", "0"),
            int("type", 0, 4, "0"),
            flag("autoadjust", "0"),
            flag("soft", "1"),
            flag("monospace", "0"),
            int("align", 0, 17, "0"),
            int("spacing_x", -100, 100, "0"),
            int("spacing_y", -100, 100, "0"),
            flag("precision", "1"),
            color("color", "ffffff"),
            color("color2", "000000"),
            string("font", "MS UI Gothic"),
            text("text"),
        ],
    },
    FilterDef {
        name: SHAPE,
        role: FilterRole::Source,
        audio: false,
        params: &[
            tr("サイズ", 0, 0.0, 4000.0, "100"),
            tr("縦横比", 1, -100.0, 100.0, "0.0"),
            tr("ライン幅", 0, 0.0, 4000.0, "4000"),
            int("type", 0, 6, "1"),
            color("color", "ffffff"),
            string("name", ""),
        ],
    },
    // ---- 制御オブジェクト ----
    // 注: AviUtl の .exo でのパラメータ名・既定値は未確認(docs/DESIGN.md 参照)
    FilterDef {
        name: GROUP_CONTROL,
        role: FilterRole::Source,
        audio: false,
        params: &[
            tr("X", 1, -99_999.0, 99_999.0, "0.0"),
            tr("Y", 1, -99_999.0, 99_999.0, "0.0"),
            tr("Z", 1, -99_999.0, 99_999.0, "0.0"),
            tr("拡大率", 2, 0.0, 5000.0, "100.00"),
            tr("X軸回転", 2, -3600.0, 3600.0, "0.00"),
            tr("Y軸回転", 2, -3600.0, 3600.0, "0.00"),
            tr("Z軸回転", 2, -3600.0, 3600.0, "0.00"),
            flag("上位グループ制御の影響を受ける", "1"),
            flag("同じグループのオブジェクトを対象にする", "0"),
            int("対象レイヤー数", 0, 100, "0"),
        ],
    },
    FilterDef {
        name: CAMERA_CONTROL,
        role: FilterRole::Source,
        audio: false,
        params: &[
            tr("X", 1, -99_999.0, 99_999.0, "0.0"),
            tr("Y", 1, -99_999.0, 99_999.0, "0.0"),
            tr("Z", 1, -99_999.0, 99_999.0, "-1024.0"),
            tr("目標X", 1, -99_999.0, 99_999.0, "0.0"),
            tr("目標Y", 1, -99_999.0, 99_999.0, "0.0"),
            tr("目標Z", 1, -99_999.0, 99_999.0, "0.0"),
            int("目標ﾚｲﾔ", 0, 100, "0"),
            tr("傾き", 2, -3600.0, 3600.0, "0.00"),
            tr("深度ぼけ", 2, 0.0, 100.0, "0.00"),
            tr("視野角", 2, 0.0, 179.0, "0.00"),
            flag("Zバッファ/シャドウマップを有効にする", "0"),
        ],
    },
    // 注: AviUtl のシーンチェンジは種類を名前で持つ。ここでは番号(type)で持つ独自の形(未検証)
    FilterDef {
        name: SCENE_CHANGE,
        role: FilterRole::Source,
        audio: false,
        params: &[int("type", 0, 8, "0"), flag("反転", "0")],
    },
    // 注: 時間制御・直前オブジェクト・部分フィルタのパラメータ名は AviUtl の記憶に基づく(未検証)
    FilterDef {
        name: TIME_CONTROL,
        role: FilterRole::Source,
        audio: false,
        params: &[
            // 下のレイヤーを、この値のフレーム(この制御の先頭を 1 とする)で描く
            tr("位置", 1, -99_999.0, 99_999.0, "1.0"),
            tr("繰り返し", 0, 1.0, 1000.0, "1"),
            tr("コマ落ち", 0, 1.0, 1000.0, "1"),
            int("対象レイヤー数", 0, 100, "0"),
        ],
    },
    FilterDef { name: PREV_OBJECT, role: FilterRole::Source, audio: false, params: &[] },
    FilterDef {
        name: PARTIAL_FILTER,
        role: FilterRole::Source,
        audio: false,
        params: &[
            tr("X", 1, -99_999.0, 99_999.0, "0.0"),
            tr("Y", 1, -99_999.0, 99_999.0, "0.0"),
            tr("回転", 2, -3600.0, 3600.0, "0.00"),
            tr("サイズ", 0, 0.0, 4000.0, "200"),
            tr("縦横比", 1, -100.0, 100.0, "0.0"),
            int("type", 0, 1, "0"),
            flag("マスクの反転", "0"),
        ],
    },
    // ---- オブジェクト本体(音声) ----
    FilterDef {
        name: AUDIO_FILE,
        role: FilterRole::Source,
        audio: true,
        params: &[
            tr("再生位置", 3, 0.0, 9_999_999.0, "0.000"),
            tr("再生速度", 1, 10.0, 800.0, "100.0"),
            flag("ループ再生", "0"),
            flag("動画ファイルと連携", "0"),
            path("file"),
        ],
    },
    FilterDef {
        name: SCENE_AUDIO,
        role: FilterRole::Source,
        audio: true,
        params: &[
            tr("再生位置", 3, 0.0, 9_999_999.0, "0.000"),
            tr("再生速度", 1, 10.0, 800.0, "100.0"),
            flag("ループ再生", "0"),
            flag("シーンと連携", "0"),
            int("scene", 0, 49, "1"),
        ],
    },
    // ---- 出力 ----
    FilterDef {
        name: STANDARD_DRAW,
        role: FilterRole::Output,
        audio: false,
        params: &[
            tr("X", 1, -99_999.0, 99_999.0, "0.0"),
            tr("Y", 1, -99_999.0, 99_999.0, "0.0"),
            tr("Z", 1, -99_999.0, 99_999.0, "0.0"),
            tr("拡大率", 2, 0.0, 5000.0, "100.00"),
            tr("透明度", 1, 0.0, 100.0, "0.0"),
            tr("回転", 2, -3600.0, 3600.0, "0.00"),
            int("blend", 0, 12, "0"),
        ],
    },
    FilterDef {
        name: EXTENDED_DRAW,
        role: FilterRole::Output,
        audio: false,
        params: &[
            tr("X", 1, -99_999.0, 99_999.0, "0.0"),
            tr("Y", 1, -99_999.0, 99_999.0, "0.0"),
            tr("Z", 1, -99_999.0, 99_999.0, "0.0"),
            tr("拡大率", 2, 0.0, 5000.0, "100.00"),
            tr("透明度", 1, 0.0, 100.0, "0.0"),
            tr("縦横比", 1, -100.0, 100.0, "0.0"),
            tr("X軸回転", 2, -3600.0, 3600.0, "0.00"),
            tr("Y軸回転", 2, -3600.0, 3600.0, "0.00"),
            tr("Z軸回転", 2, -3600.0, 3600.0, "0.00"),
            tr("中心X", 1, -99_999.0, 99_999.0, "0.0"),
            tr("中心Y", 1, -99_999.0, 99_999.0, "0.0"),
            tr("中心Z", 1, -99_999.0, 99_999.0, "0.0"),
            flag("裏面を表示しない", "0"),
            int("blend", 0, 12, "0"),
        ],
    },
    FilterDef {
        name: STANDARD_PLAY,
        role: FilterRole::Output,
        audio: true,
        params: &[tr("音量", 1, 0.0, 500.0, "100.0"), tr("左右", 1, -100.0, 100.0, "0.0")],
    },
    // ---- フィルタ効果 ----
    FilterDef {
        name: "色調補正",
        role: FilterRole::Effect,
        audio: false,
        params: &[
            tr("明るさ", 1, 0.0, 200.0, "100.0"),
            tr("ﾗｲﾄｺﾝﾄﾗｽﾄ", 1, 0.0, 200.0, "100.0"),
            tr("色相", 1, -360.0, 360.0, "0.0"),
            tr("輝度", 1, 0.0, 200.0, "100.0"),
            tr("彩度", 1, 0.0, 200.0, "100.0"),
            flag("飽和する", "0"),
        ],
    },
    FilterDef {
        name: "ぼかし",
        role: FilterRole::Effect,
        audio: false,
        params: &[
            tr("範囲", 0, 0.0, 500.0, "4"),
            tr("縦横比", 1, -100.0, 100.0, "0.0"),
            tr("光の強さ", 0, 0.0, 100.0, "0"),
            flag("サイズ固定", "0"),
        ],
    },
    FilterDef {
        name: "縁取り",
        role: FilterRole::Effect,
        audio: false,
        params: &[
            tr("サイズ", 0, 0.0, 500.0, "3"),
            tr("ぼかし", 0, 0.0, 100.0, "10"),
            color("color", "000000"),
            path("file"),
        ],
    },
    // 以下のフィルタのパラメータ名・既定値は AviUtl の記憶に基づく(未検証。docs/DESIGN.md 参照)
    FilterDef {
        name: "シャドー",
        role: FilterRole::Effect,
        audio: false,
        params: &[
            tr("X", 0, -500.0, 500.0, "-40"),
            tr("Y", 0, -500.0, 500.0, "24"),
            tr("濃さ", 1, 0.0, 100.0, "40.0"),
            tr("拡散", 0, 0.0, 200.0, "10"),
            flag("影を別オブジェクトで描画", "0"),
            color("color", "000000"),
            path("file"),
        ],
    },
    FilterDef {
        name: "発光",
        role: FilterRole::Effect,
        audio: false,
        params: &[
            tr("強さ", 1, 0.0, 500.0, "40.0"),
            tr("拡散", 0, 0.0, 500.0, "250"),
            tr("しきい値", 1, 0.0, 100.0, "80.0"),
            tr("拡散速度", 0, 0.0, 60.0, "0"),
            flag("サイズ固定", "0"),
        ],
    },
    FilterDef { name: "モザイク", role: FilterRole::Effect, audio: false, params: &[tr("サイズ", 0, 1.0, 1000.0, "12"), flag("タイル風", "0")] },
    FilterDef {
        name: "単色化",
        role: FilterRole::Effect,
        audio: false,
        params: &[tr("強さ", 1, 0.0, 100.0, "100.0"), flag("輝度を保持する", "1"), color("color", "ffffff")],
    },
    FilterDef {
        name: "反転",
        role: FilterRole::Effect,
        audio: false,
        params: &[flag("上下反転", "0"), flag("左右反転", "0"), flag("輝度反転", "0"), flag("色相反転", "0"), flag("透明度反転", "0")],
    },
    FilterDef {
        name: "振動",
        role: FilterRole::Effect,
        audio: false,
        params: &[
            tr("X", 0, 0.0, 1000.0, "10"),
            tr("Y", 0, 0.0, 1000.0, "10"),
            tr("Z", 0, 0.0, 1000.0, "0"),
            tr("周期", 0, 1.0, 100.0, "1"),
            flag("ランダムに強さを変える", "1"),
            flag("複雑に振動", "0"),
        ],
    },
    // ---- 追加のフィルタ効果(パラメータ名・既定値は AviUtl の記憶に基づく。未検証) ----
    FilterDef {
        name: "フェード",
        role: FilterRole::Effect,
        audio: false,
        params: &[tr("イン", 2, 0.0, 10.0, "0.50"), tr("アウト", 2, 0.0, 10.0, "0.50")],
    },
    FilterDef {
        name: "クリッピング",
        role: FilterRole::Effect,
        audio: false,
        params: &[
            tr("上", 0, 0.0, 4000.0, "0"),
            tr("下", 0, 0.0, 4000.0, "0"),
            tr("左", 0, 0.0, 4000.0, "0"),
            tr("右", 0, 0.0, 4000.0, "0"),
            flag("中心の位置を変更", "0"),
        ],
    },
    FilterDef {
        name: "グラデーション",
        role: FilterRole::Effect,
        audio: false,
        params: &[
            tr("強さ", 1, 0.0, 100.0, "100.0"),
            tr("中心X", 0, -2000.0, 2000.0, "0"),
            tr("中心Y", 0, -2000.0, 2000.0, "0"),
            tr("角度", 1, -3600.0, 3600.0, "0.0"),
            tr("幅", 0, 0.0, 2000.0, "100"),
            int("type", 0, 3, "0"),
            int("mode", 0, 12, "0"),
            color("color", "ffffff"),
            flag("no_color", "0"),
            color("color2", "000000"),
            flag("no_color2", "0"),
        ],
    },
    FilterDef {
        name: "方向ブラー",
        role: FilterRole::Effect,
        audio: false,
        params: &[tr("範囲", 0, 0.0, 500.0, "20"), tr("角度", 1, -3600.0, 3600.0, "50.0"), flag("サイズ固定", "0")],
    },
    FilterDef {
        name: "放射ブラー",
        role: FilterRole::Effect,
        audio: false,
        params: &[tr("範囲", 1, 0.0, 100.0, "20.0"), tr("X", 0, -2000.0, 2000.0, "0"), tr("Y", 0, -2000.0, 2000.0, "0"), flag("サイズ固定", "0")],
    },
    FilterDef {
        name: "色ずれ",
        role: FilterRole::Effect,
        audio: false,
        params: &[tr("ずれ幅", 0, 0.0, 500.0, "5"), tr("角度", 1, -3600.0, 3600.0, "0.0"), tr("強さ", 0, 0.0, 100.0, "100"), int("type", 0, 5, "0")],
    },
    FilterDef {
        name: "クロマキー",
        role: FilterRole::Effect,
        audio: false,
        params: &[
            tr("色相範囲", 0, 0.0, 256.0, "24"),
            tr("彩度範囲", 0, 0.0, 256.0, "96"),
            tr("境界補正", 0, 0.0, 5.0, "1"),
            flag("色彩補正", "0"),
            flag("透過補正", "0"),
            color("color", "00ff00"),
        ],
    },
    FilterDef {
        name: "ルミナンスキー",
        role: FilterRole::Effect,
        audio: false,
        params: &[tr("基準輝度", 0, 0.0, 4096.0, "2048"), tr("ぼかし", 0, 0.0, 4096.0, "512"), int("type", 0, 3, "0")],
    },
    // ---- 音声のフィルタ効果 ----
    FilterDef {
        name: "音量フェード",
        role: FilterRole::Effect,
        audio: true,
        params: &[tr("イン", 2, 0.0, 10.0, "0.50"), tr("アウト", 2, 0.0, 10.0, "0.50")],
    },
    FilterDef {
        name: "音声ディレイ",
        role: FilterRole::Effect,
        audio: true,
        params: &[tr("強さ", 1, 0.0, 100.0, "50.0"), tr("遅延時間", 0, 0.0, 5000.0, "300")],
    },
];

/// 全組み込みフィルタ定義。
pub fn filters() -> &'static [FilterDef] {
    FILTERS
}

pub fn find(name: &str) -> Option<&'static FilterDef> {
    FILTERS.iter().find(|f| f.name == name)
}

/// 指定の種別(映像/音声)に追加できるフィルタ効果。
pub fn effects(audio: bool) -> impl Iterator<Item = &'static FilterDef> {
    FILTERS.iter().filter(move |f| f.role == FilterRole::Effect && f.audio == audio)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_parse() {
        for f in filters() {
            for p in f.params {
                assert!(
                    !matches!(p.default_value(), Value::Raw(_)),
                    "{}::{} のデフォルト値が不正",
                    f.name,
                    p.key
                );
            }
        }
    }
}
