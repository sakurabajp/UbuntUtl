//! Undo / Redo。
//!
//! プロジェクト全体のスナップショットを保持する方式。1 回の記録は 1000 オブジェクトで約 1ms・約 2MB。
//! 大きなプロジェクトでもメモリを使いすぎないよう、保持する段数をオブジェクト数に応じて減らす
//! (それでも足りなくなったら Command パターン(差分記録)へ置き換える)。

use crate::project::Project;

pub struct History {
    undo: Vec<Project>,
    redo: Vec<Project>,
    limit: usize,
}

impl Default for History {
    fn default() -> Self {
        Self::new(200)
    }
}

/// Undo 履歴に使うメモリの目安(バイト)
const MEMORY_BUDGET: usize = 256 * 1024 * 1024;
/// オブジェクト 1 つあたりのスナップショットの大きさの見積もり(実測で約 2.1KB)
const BYTES_PER_OBJECT: usize = 2200;
/// メモリが足りなくても、これだけは戻せるようにする
const MIN_STEPS: usize = 20;

impl History {
    pub fn new(limit: usize) -> Self {
        Self { undo: Vec::new(), redo: Vec::new(), limit }
    }

    /// このプロジェクトの大きさで保持する段数
    fn effective_limit(&self, project: &Project) -> usize {
        let per_snapshot = project.objects().len() * BYTES_PER_OBJECT + 1024;
        self.limit.min((MEMORY_BUDGET / per_snapshot).max(MIN_STEPS))
    }

    /// 変更「前」の状態を記録する。
    pub fn checkpoint(&mut self, before: &Project) {
        self.undo.push(before.clone());
        let limit = self.effective_limit(before);
        if self.undo.len() > limit {
            let excess = self.undo.len() - limit;
            self.undo.drain(..excess);
        }
        self.redo.clear();
    }

    pub fn undo(&mut self, current: &mut Project) -> bool {
        match self.undo.pop() {
            Some(prev) => {
                self.redo.push(std::mem::replace(current, prev));
                true
            }
            None => false,
        }
    }

    pub fn redo(&mut self, current: &mut Project) -> bool {
        match self.redo.pop() {
            Some(next) => {
                self.undo.push(std::mem::replace(current, next));
                true
            }
            None => false,
        }
    }

    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ObjectKind, ProjectSettings, TimelineObject};

    #[test]
    fn undo_redo_and_limits() {
        let mut h = History::default();
        let mut p = Project::new(ProjectSettings::default());
        h.checkpoint(&p);
        p.add(TimelineObject::new(ObjectKind::Text, 0, 0, 9));
        assert!(h.undo(&mut p) && p.objects().is_empty());
        assert!(h.redo(&mut p) && p.objects().len() == 1);

        // 小さなプロジェクトは 200 段まで
        let small = Project::new(ProjectSettings::default());
        for _ in 0..250 {
            h.checkpoint(&small);
        }
        assert_eq!(h.undo.len(), 200);

        // 大きなプロジェクトはメモリの目安に収まる段数(ただし最低 20 段)
        let mut big = Project::new(ProjectSettings::default());
        for i in 0..20_000u64 {
            big.add(TimelineObject::new(ObjectKind::Shape, (i % 100) as u32, i / 100 * 10, i / 100 * 10 + 5));
        }
        for _ in 0..30 {
            h.checkpoint(&big);
        }
        assert_eq!(h.undo.len(), MIN_STEPS);
        assert!(h.effective_limit(&big) * big.objects().len() * BYTES_PER_OBJECT <= MEMORY_BUDGET.max(MIN_STEPS * big.objects().len() * BYTES_PER_OBJECT));
    }
}
