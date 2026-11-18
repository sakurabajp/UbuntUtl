//! 音声: デコード済みクリップの管理・ミキサー・再生エンジン。
//!
//! - [`AudioLibrary`] … 音声ファイルをバックグラウンドで全体デコードしてメモリに置く。
//!   デコード途中でも、デコード済みの部分はすぐ再生に使える
//! - [`mix`] … プロジェクトの音声オブジェクトを、任意の時刻・サンプルレートでステレオにミックスする(純粋関数)
//! - [`AudioEngine`] … cpal でデバイスへ出力する。再生位置は出力したサンプル数から求めるので、
//!   映像はこの位置に合わせて表示する(音声基準の A/V 同期)

mod engine;
mod library;
mod mixer;

pub use engine::AudioEngine;
pub use library::{AudioClip, AudioLibrary, PEAK_BLOCK};
pub use mixer::mix;
