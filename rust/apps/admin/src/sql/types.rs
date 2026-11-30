//! 結果の列の型ごとの読み方。asyncpg 0.32（`asyncpg/protocol/codecs/`・`asyncpg/pgproto/codecs/`）が型の OID ごとに
//! 選ぶ受け取り方（バイナリかテキストか）と、受け取ったバイトから作る Python の値を写す。
//!
//! **決めたこと（A10 の最初）: 型の OID ごとに読み分ける。** テキストで受けて直す形にしなかった理由:
//!
//! - Python が見せている値は、Postgres のテキストの出力ではなく asyncpg のバイナリの読み方の結果
//!   （`float4` は倍精度へ広げた値〔`1.1` → `1.100000023841858`〕、`numeric` は asyncpg が組んだ `Decimal` の `str()`
//!   〔`10000` → `1E+4`〕、`interval` は月を 30 日・年を 365 日にした `timedelta` の `str()`、`"char"` はバイト列）。
//!   テキストから同じ値に戻すには、型ごとにテキストの読み方を書くことになり、バイナリを読むより手間も誤りも多い
//! - asyncpg はバイナリで送れない型（`aclitem` など）と、わざとテキストで読む型（`reg*`・`money`・`tsvector`・
//!   列挙など）だけをテキストで受ける。どちらで受けるかを列ごとに選ぶには、型の OID で分けるしかない
//!
//! ここに無い型（拡張の型・列挙・複合型・範囲型・幾何の型・`bit` など）は、Postgres のテキストの出力をそのまま文字に
//! する（[`Kind::Fallback`]）。列挙と拡張の型は asyncpg もテキストで読むので同じ答え。複合型・範囲型・幾何の型・
//! `bit`・スナップショットの型は、asyncpg が独自の値（`Record`・`Range`・`Point`・`BitString` など）を作るので、
//! **Python と違う形になる**（HANDBACK の「Python と変えたところ」）。
//!
//! 型の名前（列の `type`）は asyncpg の `Type.name`（[`display_name`]）。配列でなければ `pg_type.typname`、配列は
//! 「中の型[]」の形（`_int4` → `int4[]`）。表に無い型は、その場で `pg_type` を引く。
//! 表の OID と名前（`typname`）は、基準 `sql_cells` の `pg_type`（CI の Postgres 16 の `pg_catalog.pg_type`）で確かめる。

use chrono::{Datelike, NaiveDate};

use super::cell::{self, PyValue};

/// 列を受け取る形（Bind の結果の形の番号）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// テキスト（0）。
    Text,
    /// バイナリ（1）。
    Binary,
}

impl Format {
    /// Bind に書く番号。
    pub fn code(self) -> i16 {
        match self {
            Self::Text => 0,
            Self::Binary => 1,
        }
    }
}

/// 型の読み方（asyncpg の codec ごと）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `bool`。
    Bool,
    /// `int2`。
    Int2,
    /// `int4`。
    Int4,
    /// `int8`（と、asyncpg が int8 として読む `pg_lsn`）。
    Int8,
    /// `oid`・`xid`・`cid`（符号なし 32 ビット）。
    Uint4,
    /// `xid8`（符号なし 64 ビット）。
    Uint8,
    /// `float4`（倍精度へ広げる）。
    Float4,
    /// `float8`。
    Float8,
    /// `numeric`（`Decimal`）。
    Numeric,
    /// バイナリで受ける文字（`text`・`varchar`・`bpchar`・`name`・`json`・`xml`・`cstring`）。
    Text,
    /// `jsonb`（先頭の版 1 を落とした文字）。
    Jsonb,
    /// `jsonpath`（同じく版 1）。
    Jsonpath,
    /// バイト列（`bytea`・`"char"`・`pg_mcv_list`）。
    Bytes,
    /// `uuid`。
    Uuid,
    /// `date`。
    Date,
    /// `time`。
    Time,
    /// `timetz`。
    TimeTz,
    /// `timestamp`。
    Timestamp,
    /// `timestamptz`（UTC の時差つき）。
    TimestampTz,
    /// `interval`（`timedelta`）。
    Interval,
    /// `inet`（`ipaddress` の address か interface）。
    Inet,
    /// `cidr`（`ipaddress` の network）。
    Cidr,
    /// `tid`（`(block, offset)` のタプル）。
    Tid,
    /// `void`（`None`）。
    Void,
    /// 名前の無い行（`record`。タプル）。
    Record,
    /// 配列（中の型の OID）。中の型がバイナリならバイナリ、テキストならテキストで受ける。
    Array(u32),
    /// asyncpg がテキストで受けて `str` にする型（`reg*`・`aclitem`・`money`・`tsvector` など）。
    TextCodec,
    /// この表に無い型（テキストで受けて、そのまま文字にする）。
    Fallback,
}

/// 表（OID・名前・読み方）。名前は `pg_type.typname`。
const BUILTIN: &[(u32, &str, Kind)] = &[
    (16, "bool", Kind::Bool),
    (17, "bytea", Kind::Bytes),
    (18, "char", Kind::Bytes),
    (19, "name", Kind::Text),
    (20, "int8", Kind::Int8),
    (21, "int2", Kind::Int2),
    (22, "int2vector", Kind::Array(21)),
    (23, "int4", Kind::Int4),
    (24, "regproc", Kind::TextCodec),
    (25, "text", Kind::Text),
    (26, "oid", Kind::Uint4),
    (27, "tid", Kind::Tid),
    (28, "xid", Kind::Uint4),
    (29, "cid", Kind::Uint4),
    (30, "oidvector", Kind::Array(26)),
    (114, "json", Kind::Text),
    (142, "xml", Kind::Text),
    (143, "_xml", Kind::Array(142)),
    (194, "pg_node_tree", Kind::TextCodec),
    (199, "_json", Kind::Array(114)),
    (271, "_xid8", Kind::Array(5069)),
    (650, "cidr", Kind::Cidr),
    (651, "_cidr", Kind::Array(650)),
    (700, "float4", Kind::Float4),
    (701, "float8", Kind::Float8),
    (705, "unknown", Kind::TextCodec),
    (790, "money", Kind::TextCodec),
    (791, "_money", Kind::Array(790)),
    (869, "inet", Kind::Inet),
    (1000, "_bool", Kind::Array(16)),
    (1001, "_bytea", Kind::Array(17)),
    (1002, "_char", Kind::Array(18)),
    (1003, "_name", Kind::Array(19)),
    (1005, "_int2", Kind::Array(21)),
    (1006, "_int2vector", Kind::Array(22)),
    (1007, "_int4", Kind::Array(23)),
    (1008, "_regproc", Kind::Array(24)),
    (1009, "_text", Kind::Array(25)),
    (1010, "_tid", Kind::Array(27)),
    (1011, "_xid", Kind::Array(28)),
    (1012, "_cid", Kind::Array(29)),
    (1013, "_oidvector", Kind::Array(30)),
    (1014, "_bpchar", Kind::Array(1042)),
    (1015, "_varchar", Kind::Array(1043)),
    (1016, "_int8", Kind::Array(20)),
    (1021, "_float4", Kind::Array(700)),
    (1022, "_float8", Kind::Array(701)),
    (1028, "_oid", Kind::Array(26)),
    (1033, "aclitem", Kind::TextCodec),
    (1034, "_aclitem", Kind::Array(1033)),
    (1041, "_inet", Kind::Array(869)),
    (1042, "bpchar", Kind::Text),
    (1043, "varchar", Kind::Text),
    (1082, "date", Kind::Date),
    (1083, "time", Kind::Time),
    (1114, "timestamp", Kind::Timestamp),
    (1115, "_timestamp", Kind::Array(1114)),
    (1182, "_date", Kind::Array(1082)),
    (1183, "_time", Kind::Array(1083)),
    (1184, "timestamptz", Kind::TimestampTz),
    (1185, "_timestamptz", Kind::Array(1184)),
    (1186, "interval", Kind::Interval),
    (1187, "_interval", Kind::Array(1186)),
    (1231, "_numeric", Kind::Array(1700)),
    (1263, "_cstring", Kind::Array(2275)),
    (1266, "timetz", Kind::TimeTz),
    (1270, "_timetz", Kind::Array(1266)),
    (1700, "numeric", Kind::Numeric),
    (1790, "refcursor", Kind::TextCodec),
    (2201, "_refcursor", Kind::Array(1790)),
    (2202, "regprocedure", Kind::TextCodec),
    (2203, "regoper", Kind::TextCodec),
    (2204, "regoperator", Kind::TextCodec),
    (2205, "regclass", Kind::TextCodec),
    (2206, "regtype", Kind::TextCodec),
    (2207, "_regprocedure", Kind::Array(2202)),
    (2208, "_regoper", Kind::Array(2203)),
    (2209, "_regoperator", Kind::Array(2204)),
    (2210, "_regclass", Kind::Array(2205)),
    (2211, "_regtype", Kind::Array(2206)),
    (2249, "record", Kind::Record),
    (2275, "cstring", Kind::Text),
    (2278, "void", Kind::Void),
    (2950, "uuid", Kind::Uuid),
    (2951, "_uuid", Kind::Array(2950)),
    (3220, "pg_lsn", Kind::Int8),
    (3221, "_pg_lsn", Kind::Array(3220)),
    (3361, "pg_ndistinct", Kind::TextCodec),
    (3402, "pg_dependencies", Kind::TextCodec),
    (3614, "tsvector", Kind::TextCodec),
    (3615, "tsquery", Kind::TextCodec),
    (3642, "gtsvector", Kind::TextCodec),
    (3643, "_tsvector", Kind::Array(3614)),
    (3644, "_gtsvector", Kind::Array(3642)),
    (3645, "_tsquery", Kind::Array(3615)),
    (3734, "regconfig", Kind::TextCodec),
    (3735, "_regconfig", Kind::Array(3734)),
    (3769, "regdictionary", Kind::TextCodec),
    (3770, "_regdictionary", Kind::Array(3769)),
    (3802, "jsonb", Kind::Jsonb),
    (3807, "_jsonb", Kind::Array(3802)),
    (4072, "jsonpath", Kind::Jsonpath),
    (4073, "_jsonpath", Kind::Array(4072)),
    (4089, "regnamespace", Kind::TextCodec),
    (4090, "_regnamespace", Kind::Array(4089)),
    (4096, "regrole", Kind::TextCodec),
    (4097, "_regrole", Kind::Array(4096)),
    (4191, "regcollation", Kind::TextCodec),
    (4192, "_regcollation", Kind::Array(4191)),
    (5017, "pg_mcv_list", Kind::Bytes),
    (5069, "xid8", Kind::Uint8),
];

/// 表（テストが `pg_type` と突き合わせる）。
pub fn builtin_types() -> &'static [(u32, &'static str, Kind)] {
    BUILTIN
}

/// その OID の名前と読み方（表に無ければ `None`。名前は `pg_type` を引く）。
pub fn lookup(oid: u32) -> Option<(&'static str, Kind)> {
    BUILTIN
        .binary_search_by_key(&oid, |(key, _, _)| *key)
        .ok()
        .map(|at| (BUILTIN[at].1, BUILTIN[at].2))
}

/// その OID の読み方（表に無ければ [`Kind::Fallback`]）。
pub fn kind_of(oid: u32) -> Kind {
    lookup(oid).map_or(Kind::Fallback, |(_, kind)| kind)
}

/// asyncpg が自前の読み方を持っていて `pg_type` を調べない型のうち、`typelem` が 0 でないもの（`name`・`point`・`lseg`・
/// `box`・`line`）。配列ではないので、名前に `[]` が付かない。
const ELEMENT_BUT_NOT_ARRAY: [u32; 5] = [19, 600, 601, 603, 628];

/// 列の型の名前（asyncpg の `Type.name`）。`typname` は `pg_type.typname`、`has_element` は `pg_type.typelem` が
/// 0 でないこと（表の型なら [`Kind::Array`]）。
///
/// asyncpg は、自前の読み方を持たない型を `pg_type` で調べ、`typelem` が 0 でなければ名前を「中の型[]」の形に直す
/// （`asyncpg/protocol/codecs/base.pyx` の `add_types`。先頭の `_` を 1 つ落として `[]` を足す）。配列（`_int4` →
/// `int4[]`）のほか、`int2vector`・`oidvector` もこの形になる（`int2vector[]`）。自前の読み方を持つ配列（`_text`・
/// `_oid`）も、同じ形の名前（`text[]`・`oid[]`）で持っている。
pub fn display_name(oid: u32, typname: &str, has_element: bool) -> String {
    if !has_element || ELEMENT_BUT_NOT_ARRAY.contains(&oid) {
        return typname.to_string();
    }
    format!("{}[]", typname.strip_prefix('_').unwrap_or(typname))
}

impl Kind {
    /// 列を受け取る形（asyncpg の codec の形）。
    pub fn format(self) -> Format {
        match self {
            Self::TextCodec | Self::Fallback => Format::Text,
            Self::Array(element) => kind_of(element).format(),
            _ => Format::Binary,
        }
    }
}

/// 読めなかったとき（asyncpg が投げる Python の例外の型の名前と文）。Python では拾われずに 500 になる。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodeError {
    /// 例外の型の名前（`ValueError`・`OverflowError` など）。
    pub kind: &'static str,
    /// 文。
    pub message: String,
}

impl DecodeError {
    fn new(kind: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

/// バイト列を前から読む。
struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        let end = self.at.checked_add(n).filter(|end| *end <= self.data.len());
        let Some(end) = end else {
            return Err(DecodeError::new(
                "BufferError",
                "insufficient data in buffer",
            ));
        };
        let out = &self.data[self.at..end];
        self.at = end;
        Ok(out)
    }

    fn rest(&mut self) -> &'a [u8] {
        let out = &self.data[self.at..];
        self.at = self.data.len();
        out
    }

    fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }

    fn i16(&mut self) -> Result<i16, DecodeError> {
        let b = self.take(2)?;
        Ok(i16::from_be_bytes([b[0], b[1]]))
    }

    fn u16(&mut self) -> Result<u16, DecodeError> {
        let b = self.take(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    fn i32(&mut self) -> Result<i32, DecodeError> {
        let b = self.take(4)?;
        Ok(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u32(&mut self) -> Result<u32, DecodeError> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn i64(&mut self) -> Result<i64, DecodeError> {
        let b = self.take(8)?;
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(b);
        Ok(i64::from_be_bytes(bytes))
    }
}

/// UTF-8 の文字にする（読めなければ Python の `UnicodeDecodeError`）。
fn utf8(bytes: &[u8]) -> Result<String, DecodeError> {
    String::from_utf8(bytes.to_vec()).map_err(|e| {
        let message = format!("'utf-8' codec can't decode bytes: {e}");
        DecodeError::new("UnicodeDecodeError", message)
    })
}

/// 2000-01-01 の `date.toordinal()`。
const PG_EPOCH_ORDINAL: i64 = 730_120;
/// `date.max.toordinal()`（9999-12-31）。
const MAX_ORDINAL: i64 = 3_652_059;
/// 1 日のマイクロ秒。
const DAY_MICROS: i64 = 86_400 * 1_000_000;

/// `date.fromordinal(ordinal)` の年月日（範囲の外なら `None`）。
fn ymd(ordinal: i64) -> Option<(i32, u32, u32)> {
    if !(1..=MAX_ORDINAL).contains(&ordinal) {
        return None;
    }
    let date = NaiveDate::from_num_days_from_ce_opt(i32::try_from(ordinal).ok()?)?;
    Some((date.year(), date.month(), date.day()))
}

/// 1 日の中のマイクロ秒を時・分・秒・マイクロ秒に。
fn hms(micros: i64) -> (u32, u32, u32, u32) {
    let seconds = micros / 1_000_000;
    let micro = u32::try_from(micros % 1_000_000).unwrap_or(0);
    let hour = u32::try_from(seconds / 3600).unwrap_or(0);
    let minute = u32::try_from((seconds % 3600) / 60).unwrap_or(0);
    let second = u32::try_from(seconds % 60).unwrap_or(0);
    (hour, minute, second, micro)
}

/// `datetime.max`・`datetime.min`（asyncpg の `infinity_datetime`・`negative_infinity_datetime`）。
fn infinite_datetime(positive: bool) -> PyValue {
    let text = if positive {
        "9999-12-31T23:59:59.999999"
    } else {
        "0001-01-01T00:00:00"
    };
    PyValue::Text(text.to_string())
}

/// `timestamp_decode`・`timestamptz_decode`（2000-01-01 からのマイクロ秒。`offset` は時差の秒）。
fn timestamp(micros: i64, offset: Option<i64>) -> Result<PyValue, DecodeError> {
    if micros == i64::MAX {
        return Ok(infinite_datetime(true));
    }
    if micros == i64::MIN {
        return Ok(infinite_datetime(false));
    }
    let days = micros.div_euclid(DAY_MICROS);
    let within = micros.rem_euclid(DAY_MICROS);
    let Some((year, month, day)) = ymd(PG_EPOCH_ORDINAL + days) else {
        return Err(DecodeError::new("OverflowError", "date value out of range"));
    };
    let (hour, minute, second, micro) = hms(within);
    let date = cell::date_text(year, month, day);
    let time = cell::time_text(hour, minute, second, micro, offset);
    Ok(PyValue::Text(format!("{date}T{time}")))
}

/// `date_decode`（2000-01-01 からの日。無限は `date.max`・`date.min`）。
fn date(days: i32) -> Result<PyValue, DecodeError> {
    if days == i32::MAX {
        return Ok(PyValue::Text("9999-12-31".to_string()));
    }
    if days == i32::MIN {
        return Ok(PyValue::Text("0001-01-01".to_string()));
    }
    let ordinal = PG_EPOCH_ORDINAL + i64::from(days);
    let Some((year, month, day)) = ymd(ordinal) else {
        let message = if ordinal < 1 {
            "ordinal must be >= 1".to_string()
        } else {
            "year is out of range".to_string()
        };
        return Err(DecodeError::new("ValueError", message));
    };
    Ok(PyValue::Text(cell::date_text(year, month, day)))
}

/// `time_decode`（`offset` は timetz の時差の秒）。24 時は Python の `time` に入らない。
fn time(micros: i64, offset: Option<i64>) -> Result<PyValue, DecodeError> {
    let (hour, minute, second, micro) = hms(micros);
    if !(0..DAY_MICROS).contains(&micros) {
        return Err(DecodeError::new("ValueError", "hour must be in 0..23"));
    }
    Ok(PyValue::Text(cell::time_text(
        hour, minute, second, micro, offset,
    )))
}

/// `interval_decode`（月は 12 で年に分け、年を 365 日・月を 30 日にした `timedelta`）。
fn interval(time_micros: i64, days: i32, months: i32) -> Result<PyValue, DecodeError> {
    // `_decode_time` は無限の印のときに秒を 0 のままにする。
    let time_micros = if time_micros == i64::MAX || time_micros == i64::MIN {
        0
    } else {
        time_micros
    };
    let months = i64::from(months);
    let years = months / 12;
    let months = months % 12;
    let total_days = i128::from(days) + i128::from(months) * 30 + i128::from(years) * 365;
    let total = total_days * i128::from(DAY_MICROS) + i128::from(time_micros);
    match cell::timedelta_text(total) {
        Some(text) => Ok(PyValue::Text(text)),
        None => Err(DecodeError::new(
            "OverflowError",
            "days must have magnitude <= 999999999",
        )),
    }
}

/// `numeric_decode_binary`（asyncpg が組む `"0.<数字>e<指数>"` の `Decimal` の `str()`）。
fn numeric(reader: &mut Reader<'_>) -> Result<PyValue, DecodeError> {
    let count = reader.u16()?;
    let weight = i64::from(reader.i16()?);
    let sign = reader.u16()?;
    let dscale = i64::from(reader.u16()?);
    let special = match sign {
        0xC000 => Some("NaN"),
        0xD000 => Some("Infinity"),
        0xF000 => Some("-Infinity"),
        _ => None,
    };
    if let Some(text) = special {
        return Ok(PyValue::Text(text.to_string()));
    }
    let text = if count == 0 {
        format!("0e-{dscale}")
    } else {
        let mut groups = Vec::with_capacity(usize::from(count));
        for _ in 0..count {
            groups.push(i64::from(reader.i16()?));
        }
        numeric_text(&groups, weight, sign == 0x4000, dscale)
    };
    cell::python_decimal_str(&text)
        .map(PyValue::Text)
        .ok_or_else(|| DecodeError::new("InvalidOperation", text))
}

/// asyncpg の `numeric_decode_binary_ex`（`trail_fract_zero` は偽）が組む文字。
fn numeric_text(groups: &[i64], weight: i64, negative: bool, dscale: i64) -> String {
    let first = groups[0];
    let front_padding = if weight >= 0 {
        match first {
            0..=9 => 3,
            10..=99 => 2,
            100..=999 => 1,
            _ => 0,
        }
    } else {
        0
    };
    let count = i64::try_from(groups.len()).unwrap_or(i64::MAX);
    let fraction_digits = (count - weight - 1) * 4;
    let adjust = dscale - fraction_digits;
    let exponent = (weight + 1) * 4 - front_padding;
    let mut text = String::new();
    if negative {
        text.push('-');
    }
    text.push_str("0.");
    if weight >= 0 {
        text.push_str(&first.to_string());
    } else {
        text.push_str(&format!("{first:04}"));
    }
    for group in &groups[1..] {
        text.push_str(&format!("{group:04}"));
    }
    if dscale != 0 {
        if adjust > 0 {
            text.push_str(&"0".repeat(usize::try_from(adjust).unwrap_or(0)));
        } else {
            let cut = usize::try_from(-adjust).unwrap_or(0);
            text.truncate(text.len().saturating_sub(cut));
        }
    }
    if exponent != 0 {
        text.push_str(&format!("e{exponent:+}"));
    }
    text
}

/// `inet`・`cidr`（`ipaddress` の `str()`）。
fn network(reader: &mut Reader<'_>, as_cidr: bool) -> Result<PyValue, DecodeError> {
    let family = reader.u8()?;
    let bits = reader.u8()?;
    let is_cidr = reader.u8()? != 0;
    let length = reader.u8()?;
    let name = if is_cidr { "cidr" } else { "inet" };
    if is_cidr != as_cidr {
        let message = "unexpected CIDR flag set in non-cidr value";
        return Err(DecodeError::new("ValueError", message));
    }
    let (max_bits, want_length) = match family {
        2 => (32, 4),
        3 => (128, 16),
        _ => {
            let message = format!("invalid address family in \"{name}\" value");
            return Err(DecodeError::new("ValueError", message));
        }
    };
    if bits > max_bits || length != want_length {
        let message = format!("invalid network prefix length in \"{name}\" value");
        return Err(DecodeError::new("ValueError", message));
    }
    let raw = reader.take(usize::from(length))?;
    let address = if family == 2 {
        std::net::Ipv4Addr::new(raw[0], raw[1], raw[2], raw[3]).to_string()
    } else {
        let mut octets = [0u8; 16];
        octets.copy_from_slice(raw);
        std::net::Ipv6Addr::from(octets).to_string()
    };
    if as_cidr || bits != max_bits {
        return Ok(PyValue::Object(format!("{address}/{bits}")));
    }
    Ok(PyValue::Object(address))
}

/// テキストの配列（`{a,"b c",NULL}`。先頭の `[1:2]=` は飛ばす）を、文字と `None` の入れ子の並びにする。
pub fn text_array(text: &str) -> Result<PyValue, DecodeError> {
    let chars: Vec<char> = text.chars().collect();
    let mut at = 0;
    if chars.first() == Some(&'[') {
        match chars.iter().position(|c| *c == '=') {
            Some(eq) => at = eq + 1,
            None => return Err(malformed_array()),
        }
    }
    let value = array_level(&chars, &mut at)?;
    Ok(value)
}

fn malformed_array() -> DecodeError {
    DecodeError::new("ValueError", "malformed array literal")
}

/// 配列の 1 段（`{` から `}` まで）。
fn array_level(chars: &[char], at: &mut usize) -> Result<PyValue, DecodeError> {
    if chars.get(*at) != Some(&'{') {
        return Err(malformed_array());
    }
    *at += 1;
    let mut items = Vec::new();
    if chars.get(*at) == Some(&'}') {
        *at += 1;
        return Ok(PyValue::List(items));
    }
    loop {
        match chars.get(*at) {
            Some('{') => items.push(array_level(chars, at)?),
            Some('"') => {
                *at += 1;
                let mut text = String::new();
                loop {
                    match chars.get(*at) {
                        Some('"') => break,
                        Some('\\') => {
                            *at += 1;
                            let Some(c) = chars.get(*at) else {
                                return Err(malformed_array());
                            };
                            text.push(*c);
                        }
                        Some(c) => text.push(*c),
                        None => return Err(malformed_array()),
                    }
                    *at += 1;
                }
                *at += 1;
                items.push(PyValue::Str(text));
            }
            Some(_) => {
                let mut text = String::new();
                while let Some(c) = chars.get(*at) {
                    if *c == ',' || *c == '}' {
                        break;
                    }
                    if *c == '\\' {
                        *at += 1;
                    }
                    if let Some(c) = chars.get(*at) {
                        text.push(*c);
                    }
                    *at += 1;
                }
                if text.eq_ignore_ascii_case("NULL") {
                    items.push(PyValue::None);
                } else {
                    items.push(PyValue::Str(text));
                }
            }
            None => return Err(malformed_array()),
        }
        match chars.get(*at) {
            Some(',') => *at += 1,
            Some('}') => {
                *at += 1;
                return Ok(PyValue::List(items));
            }
            _ => return Err(malformed_array()),
        }
    }
}

/// バイナリの配列（次元の数・NULL の印・中の型・次元ごとの数と下限・要素）。
fn binary_array(reader: &mut Reader<'_>, element: Kind) -> Result<PyValue, DecodeError> {
    let dims = reader.i32()?;
    let _has_nulls = reader.i32()?;
    let _element_oid = reader.u32()?;
    if dims == 0 {
        return Ok(PyValue::List(Vec::new()));
    }
    if !(1..=6).contains(&dims) {
        let message =
            format!("number of array dimensions ({dims}) exceed the maximum expected (6)");
        return Err(DecodeError::new("ValueError", message));
    }
    let mut lengths = Vec::new();
    for _ in 0..dims {
        let length = reader.i32()?;
        let _lower = reader.i32()?;
        lengths.push(usize::try_from(length).unwrap_or(0));
    }
    let total: usize = lengths.iter().product();
    let mut flat = Vec::with_capacity(total.min(1 << 16));
    for _ in 0..total {
        let length = reader.i32()?;
        if length < 0 {
            flat.push(PyValue::None);
            continue;
        }
        let data = reader.take(usize::try_from(length).unwrap_or(0))?;
        flat.push(decode_binary(element, data)?);
    }
    let mut items = flat.into_iter();
    Ok(nest(&lengths, &mut items))
}

/// 平らな要素を、次元ごとの数で入れ子の並びにする。
fn nest(lengths: &[usize], items: &mut impl Iterator<Item = PyValue>) -> PyValue {
    let Some((&first, rest)) = lengths.split_first() else {
        return items.next().unwrap_or(PyValue::None);
    };
    if rest.is_empty() {
        return PyValue::List(items.take(first).collect());
    }
    PyValue::List((0..first).map(|_| nest(rest, items)).collect())
}

/// 名前の無い行（`anonymous_record_decode`。項目ごとに型の OID が付く）。
fn record(reader: &mut Reader<'_>) -> Result<PyValue, DecodeError> {
    let count = reader.i32()?;
    let mut items = Vec::new();
    for position in 0..count {
        let oid = reader.u32()?;
        let length = reader.i32()?;
        if length < 0 {
            items.push(PyValue::None);
            continue;
        }
        let data = reader.take(usize::try_from(length).unwrap_or(0))?;
        let kind = kind_of(oid);
        if kind == Kind::Fallback {
            let message = format!(
                "no decoder for composite type element in position {position} of type OID {oid}"
            );
            return Err(DecodeError::new("InternalClientError", message));
        }
        items.push(decode_binary(kind, data)?);
    }
    Ok(PyValue::List(items))
}

/// バイナリで受けた 1 つの値。
pub fn decode_binary(kind: Kind, data: &[u8]) -> Result<PyValue, DecodeError> {
    let mut reader = Reader::new(data);
    let value = match kind {
        Kind::Bool => PyValue::Bool(reader.u8()? != 0),
        Kind::Int2 => PyValue::Int(i128::from(reader.i16()?)),
        Kind::Int4 => PyValue::Int(i128::from(reader.i32()?)),
        Kind::Int8 => PyValue::Int(i128::from(reader.i64()?)),
        Kind::Uint4 => PyValue::Int(i128::from(reader.u32()?)),
        Kind::Uint8 => {
            let raw = reader.i64()?;
            PyValue::Int(i128::from(u64::from_be_bytes(raw.to_be_bytes())))
        }
        Kind::Float4 => {
            let bits = reader.u32()?;
            PyValue::Float(f64::from(f32::from_bits(bits)))
        }
        Kind::Float8 => {
            let raw = reader.i64()?;
            PyValue::Float(f64::from_bits(u64::from_be_bytes(raw.to_be_bytes())))
        }
        Kind::Numeric => numeric(&mut reader)?,
        Kind::Text | Kind::TextCodec | Kind::Fallback => PyValue::Str(utf8(reader.rest())?),
        Kind::Jsonb | Kind::Jsonpath => {
            let version = reader.u8()?;
            if version != 1 {
                let name = if kind == Kind::Jsonb {
                    "JSONB"
                } else {
                    "jsonpath"
                };
                let message = format!("unexpected {name} format: {version}");
                return Err(DecodeError::new("ValueError", message));
            }
            PyValue::Str(utf8(reader.rest())?)
        }
        Kind::Bytes => PyValue::Bytes(reader.rest().to_vec()),
        Kind::Uuid => {
            let raw = reader.take(16)?;
            let mut bytes = [0u8; 16];
            bytes.copy_from_slice(raw);
            PyValue::Text(cell::uuid_text(&bytes))
        }
        Kind::Date => date(reader.i32()?)?,
        Kind::Time => time(reader.i64()?, None)?,
        Kind::TimeTz => {
            let micros = reader.i64()?;
            let zone = reader.i32()?;
            // asyncpg は秒を分に切り捨て（0 の方へ）、向きを逆にする（Postgres は西が正）。
            let minutes = i64::from(zone / 60);
            time(micros, Some(-minutes * 60))?
        }
        Kind::Timestamp => timestamp(reader.i64()?, None)?,
        Kind::TimestampTz => timestamp(reader.i64()?, Some(0))?,
        Kind::Interval => {
            let micros = reader.i64()?;
            let days = reader.i32()?;
            let months = reader.i32()?;
            interval(micros, days, months)?
        }
        Kind::Inet => network(&mut reader, false)?,
        Kind::Cidr => network(&mut reader, true)?,
        Kind::Tid => {
            let block = reader.u32()?;
            let offset = reader.u16()?;
            PyValue::List(vec![
                PyValue::Int(i128::from(block)),
                PyValue::Int(i128::from(offset)),
            ])
        }
        Kind::Void => PyValue::None,
        Kind::Record => record(&mut reader)?,
        Kind::Array(element) => binary_array(&mut reader, kind_of(element))?,
    };
    Ok(value)
}

/// 1 つの列の値（NULL は `None`。テキストで受けた列は文字か、文字の配列）。
pub fn decode(kind: Kind, data: Option<&[u8]>) -> Result<PyValue, DecodeError> {
    let Some(data) = data else {
        return Ok(PyValue::None);
    };
    match kind.format() {
        Format::Binary => decode_binary(kind, data),
        Format::Text => {
            let text = utf8(data)?;
            match kind {
                Kind::Array(element) if kind_of(element) == Kind::TextCodec => text_array(&text),
                _ => Ok(PyValue::Str(text)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 表は OID の順に並んでいて（引くのは二分探索）、配列の中の型は表にあること。
    #[test]
    fn the_table_is_sorted_and_complete() {
        assert!(BUILTIN.windows(2).all(|pair| pair[0].0 < pair[1].0));
        for (oid, name, kind) in BUILTIN {
            if let Kind::Array(element) = kind {
                assert!(lookup(*element).is_some(), "{oid} {name}");
            }
        }
        assert_eq!(lookup(23), Some(("int4", Kind::Int4)));
        assert_eq!(kind_of(99_999), Kind::Fallback);
        assert_eq!(Kind::Array(1033).format(), Format::Text);
        assert_eq!(Kind::Array(23).format(), Format::Binary);
    }

    /// 列の型の名前が asyncpg と同じ形（配列は「中の型[]」。`typelem` があっても配列でない型はそのまま）。
    #[test]
    fn display_names_follow_asyncpg() {
        assert_eq!(display_name(23, "int4", false), "int4");
        assert_eq!(display_name(1007, "_int4", true), "int4[]");
        assert_eq!(display_name(22, "int2vector", true), "int2vector[]");
        assert_eq!(display_name(1006, "_int2vector", true), "int2vector[]");
        assert_eq!(display_name(1017, "_point", true), "point[]");
        // 落とす `_` は先頭の 1 つだけ。
        assert_eq!(display_name(99_999, "__odd", true), "_odd[]");
        // `typelem` はあるが、asyncpg が自前の読み方を持つので `pg_type` を調べない型。
        for (oid, name) in [
            (19, "name"),
            (600, "point"),
            (601, "lseg"),
            (603, "box"),
            (628, "line"),
        ] {
            assert_eq!(display_name(oid, name, true), name);
        }
    }

    /// asyncpg の numeric の組み方（指数と、表示の桁の合わせ方）。
    #[test]
    fn numerics_follow_asyncpg() {
        // 1.50: 桁 [1, 5000]、weight 0、dscale 2。
        assert_eq!(numeric_text(&[1, 5000], 0, false, 2), "0.150e+1");
        // 10000: 桁 [1]、weight 1、dscale 0（Python は 1E+4 と見せる）。
        assert_eq!(numeric_text(&[1], 1, false, 0), "0.1e+5");
        // 0.0000001: 桁 [10]、weight -2、dscale 7。
        assert_eq!(numeric_text(&[10], -2, false, 7), "0.001e-4");
        assert_eq!(
            cell::python_decimal_str("0.001e-4").as_deref(),
            Some("1E-7")
        );
    }

    /// テキストの配列の読み方（引用・エスケープ・NULL・入れ子・下限の飾り）。
    #[test]
    fn text_arrays_are_read() {
        let got = text_array(r#"{a,"b,c",NULL,"\"q\\"}"#).unwrap();
        let want = PyValue::List(vec![
            PyValue::Str("a".to_string()),
            PyValue::Str("b,c".to_string()),
            PyValue::None,
            PyValue::Str("\"q\\".to_string()),
        ]);
        assert_eq!(got, want);
        let nested = text_array("[0:1]={{x},{y}}").unwrap();
        let x = PyValue::List(vec![PyValue::Str("x".to_string())]);
        let y = PyValue::List(vec![PyValue::Str("y".to_string())]);
        assert_eq!(nested, PyValue::List(vec![x, y]));
        assert_eq!(text_array("{}").unwrap(), PyValue::List(Vec::new()));
    }

    /// 日時の読み方（2000-01-01 より前、マイクロ秒、無限、範囲の外）。
    #[test]
    fn datetimes_follow_asyncpg() {
        let text = |value: PyValue| match value {
            PyValue::Text(text) => text,
            other => panic!("{other:?}"),
        };
        assert_eq!(text(timestamp(0, None).unwrap()), "2000-01-01T00:00:00");
        assert_eq!(
            text(timestamp(-1, None).unwrap()),
            "1999-12-31T23:59:59.999999"
        );
        assert_eq!(
            text(timestamp(0, Some(0)).unwrap()),
            "2000-01-01T00:00:00+00:00"
        );
        assert_eq!(
            text(timestamp(i64::MAX, None).unwrap()),
            "9999-12-31T23:59:59.999999"
        );
        assert_eq!(text(date(0).unwrap()), "2000-01-01");
        assert!(date(3_000_000).is_err());
        assert!(time(DAY_MICROS, None).is_err());
        assert_eq!(text(interval(5_000_000, 1, 0).unwrap()), "1 day, 0:00:05");
        assert_eq!(text(interval(0, 0, 13).unwrap()), "395 days, 0:00:00");
    }
}
