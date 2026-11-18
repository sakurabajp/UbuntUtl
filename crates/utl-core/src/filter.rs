//! フィルタ(オブジェクト本体・フィルタ効果・出力)のインスタンス。`.exo` の `[N.M]` セクションに対応。

use crate::registry::{self, FilterDef};
use crate::value::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct Filter {
    /// `_name`(例: "テキスト", "標準描画")
    pub name: String,
    /// パラメータ。順序を保持する(`.exo` 出力時の順序になる)。
    pub params: Vec<(String, Value)>,
}

impl Filter {
    pub fn from_def(def: &FilterDef) -> Self {
        Self {
            name: def.name.to_string(),
            params: def.params.iter().map(|p| (p.key.to_string(), p.default_value())).collect(),
        }
    }

    /// 組み込みフィルタをデフォルト値で作る。
    pub fn new(name: &str) -> Option<Self> {
        registry::find(name).map(Self::from_def)
    }

    pub fn def(&self) -> Option<&'static FilterDef> {
        registry::find(&self.name)
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.params.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Value> {
        self.params.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn set(&mut self, key: &str, value: Value) {
        match self.get_mut(key) {
            Some(v) => *v = value,
            None => self.params.push((key.to_string(), value)),
        }
    }

    /// 進行度 `t` における数値パラメータの値。
    pub fn number_at(&self, key: &str, t: f64) -> Option<f64> {
        match self.get(key)? {
            Value::Track(tr) => Some(tr.value_at(t)),
            other => other.as_f64(),
        }
    }

    /// 組み込みフィルタの場合、欠けているパラメータをデフォルト値で補い、定義順に並べ直す。
    /// 定義に無いパラメータは末尾に残す。
    pub fn normalize(&mut self) {
        let Some(def) = self.def() else { return };
        let mut rest = std::mem::take(&mut self.params);
        for p in def.params {
            let value = match rest.iter().position(|(k, _)| k == p.key) {
                Some(i) => rest.remove(i).1,
                None => p.default_value(),
            };
            self.params.push((p.key.to_string(), value));
        }
        self.params.extend(rest);
    }
}
