//! UbuntUtl のコアデータモデル。
//!
//! GUI・描画・メディアには一切依存しない。データ構造は AviUtl 拡張編集の
//! `.exo` の構造(プロジェクト設定 / オブジェクト `[N]` / フィルタ `[N.M]`)に
//! 1 対 1 で対応するように設計している。
//!
//! 内部表現の約束:
//! - フレーム番号・レイヤー番号は **0 始まり**(`.exo` では 1 始まり。変換は utl-format が行う)
//! - オブジェクトの `end` は **終端フレームを含む**(`.exo` と同じ)

pub mod eval;
pub mod filter;
pub mod geom;
pub mod history;
pub mod object;
pub mod project;
pub mod registry;
pub mod time;
pub mod value;

pub use filter::Filter;
pub use geom::{Camera, Mat4};
pub use history::History;
pub use object::{ObjectId, ObjectKind, TimelineObject};
pub use project::{InsertReport, LayerState, Project, ProjectSettings, SceneInfo, SceneView, MAX_LAYERS, MAX_SCENES};
pub use registry::{FilterDef, FilterRole, ParamDef, ParamKind};
pub use time::{Frame, FrameRate};
pub use value::{Color, Motion, Track, Value};
