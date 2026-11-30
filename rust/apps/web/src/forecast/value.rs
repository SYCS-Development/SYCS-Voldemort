//! Python の値（予測の関数が返す辞書と並び）。鍵の並びは Python の dict と同じ（入れた順）。
//!
//! serde_json の値は NaN と無限大を持てないが、Python の予測の辞書は持ちうる（無限大の値段が来たとき。本番の DB からは
//! 来ない）。そのまま写すために、小数を f64 のまま持つ形を別に置いた。答えの JSON にするとき（W3-6）は
//! [`PyValue::to_json`] が、starlette の `JSONResponse`（`allow_nan=False`）と同じく NaN・無限大で断る。

use serde_json::{Map, Number, Value};

/// Python の値。
#[derive(Clone, Debug, PartialEq)]
pub enum PyValue {
    /// `None`。
    None,
    /// `bool`。
    Bool(bool),
    /// `int`（予測の辞書の整数は本数と日数だけなので 64 ビットで足りる）。
    Int(i64),
    /// `float`（NaN・無限大も持つ）。
    Float(f64),
    /// `str`。
    Str(String),
    /// `list`（タプルも）。
    List(Vec<PyValue>),
    /// `dict`（入れた順）。
    Dict(Vec<(String, PyValue)>),
    /// JSON から来た値をそのまま返すもの（`tilt_effect` の辞書。数は JSON の数のまま）。
    Json(Value),
}

impl PyValue {
    /// 鍵と値の並びから辞書を作る。
    pub fn dict<const N: usize>(pairs: [(&str, PyValue); N]) -> Self {
        Self::Dict(
            pairs
                .into_iter()
                .map(|(key, value)| (key.to_string(), value))
                .collect(),
        )
    }

    /// `usize` の整数（本数・日数）。
    pub fn count(value: usize) -> Self {
        Self::Int(i64::try_from(value).unwrap_or(i64::MAX))
    }

    /// 小数か `None`（`Option<float>`）。
    pub fn optional_float(value: Option<f64>) -> Self {
        value.map_or(Self::None, Self::Float)
    }

    /// 辞書の鍵の値（辞書でなければ・鍵が無ければ `None`）。
    pub fn get(&self, key: &str) -> Option<&PyValue> {
        match self {
            Self::Dict(pairs) => pairs.iter().find(|(name, _)| name == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// JSON にする（鍵の並びはそのまま）。NaN・無限大があれば `None`（Python の `json.dumps(…, allow_nan=False)` が
    /// `ValueError` にするところ）。小数の書き方（repr）は `sycs_core::python_json::dumps` が決める。
    pub fn to_json(&self) -> Option<Value> {
        Some(match self {
            Self::None => Value::Null,
            Self::Bool(flag) => Value::Bool(*flag),
            Self::Int(number) => Value::from(*number),
            Self::Float(number) => Value::Number(Number::from_f64(*number)?),
            Self::Str(text) => Value::String(text.clone()),
            Self::List(items) => Value::Array(
                items
                    .iter()
                    .map(PyValue::to_json)
                    .collect::<Option<Vec<_>>>()?,
            ),
            Self::Dict(pairs) => Value::Object(
                pairs
                    .iter()
                    .map(|(key, value)| Some((key.clone(), value.to_json()?)))
                    .collect::<Option<Map<_, _>>>()?,
            ),
            Self::Json(value) => value.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use sycs_core::python_json::{COMPACT, dumps};

    use super::*;

    /// 鍵の並びを保ち、小数は Python の repr で書け、NaN があれば JSON にしないこと。
    #[test]
    fn values_become_python_json() {
        let value = PyValue::dict([
            ("z", PyValue::Float(1e-05)),
            ("a", PyValue::count(3)),
            ("m", PyValue::List(vec![PyValue::None, PyValue::Bool(true)])),
            ("t", PyValue::Json(json!({"samples": 30}))),
        ]);
        let text = dumps(&value.to_json().unwrap(), COMPACT);
        assert_eq!(
            text,
            r#"{"z":1e-05,"a":3,"m":[null,true],"t":{"samples":30}}"#
        );
        assert_eq!(value.get("a"), Some(&PyValue::Int(3)));
        assert_eq!(value.get("missing"), None);
        assert_eq!(PyValue::Float(f64::NAN).to_json(), None);
        assert_eq!(
            PyValue::List(vec![PyValue::Float(f64::INFINITY)]).to_json(),
            None
        );
        assert_eq!(PyValue::optional_float(None), PyValue::None);
    }
}
