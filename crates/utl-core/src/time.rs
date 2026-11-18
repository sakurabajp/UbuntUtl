//! 時間表現。誤差を避けるためフレームレートは有理数 (rate / scale) で保持する。

/// フレーム番号(0 始まり)。
pub type Frame = u64;

/// フレームレート。`fps = rate / scale`(例: 29.97fps = 30000 / 1001)。
/// `.exo` の `rate` / `scale` と同じ表現。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameRate {
    pub rate: u32,
    pub scale: u32,
}

impl FrameRate {
    pub const fn new(rate: u32, scale: u32) -> Self {
        Self { rate, scale }
    }

    pub fn fps(&self) -> f64 {
        self.rate as f64 / self.scale.max(1) as f64
    }

    pub fn frame_to_secs(&self, frame: Frame) -> f64 {
        frame as f64 * self.scale as f64 / self.rate.max(1) as f64
    }

    /// 秒をフレームに変換する(切り捨て)。
    pub fn secs_to_frame(&self, secs: f64) -> Frame {
        if secs <= 0.0 {
            return 0;
        }
        (secs * self.rate as f64 / self.scale.max(1) as f64).floor() as Frame
    }

    /// `hh:mm:ss.ff` 形式のタイムコード。
    pub fn timecode(&self, frame: Frame) -> String {
        let fps_ceil = self.fps().ceil().max(1.0) as u64;
        let total_secs = self.frame_to_secs(frame);
        let whole = total_secs.floor() as u64;
        let ff = frame.saturating_sub(self.secs_to_frame(whole as f64)).min(fps_ceil - 1);
        format!(
            "{:02}:{:02}:{:02}.{:02}",
            whole / 3600,
            (whole / 60) % 60,
            whole % 60,
            ff
        )
    }
}

impl Default for FrameRate {
    fn default() -> Self {
        Self::new(30, 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ntsc_rate() {
        let r = FrameRate::new(30000, 1001);
        assert!((r.fps() - 29.97).abs() < 0.01);
        assert_eq!(r.secs_to_frame(r.frame_to_secs(12345)), 12345);
    }

    #[test]
    fn timecode() {
        let r = FrameRate::new(30, 1);
        assert_eq!(r.timecode(0), "00:00:00.00");
        assert_eq!(r.timecode(30 * 61 + 5), "00:01:01.05");
    }
}
