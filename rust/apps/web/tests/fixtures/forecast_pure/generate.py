"""予測の計算の純粋な関数の基準（expected.json）を、本物の Python（webapp/forecast_series.py・forecast_models.py・
forecast_utils.py と、Python の round・format・sum・math・statistics）から作る。

Rust の rust/apps/web/src/forecast/ を tests/forecast_pure_golden.rs が突き合わせる。DB も外のサービスも使わない
（関数に入力を渡して、戻り値を書くだけ）。書くもの:

    config               モジュールの定数（環境変数が無いときの値。Rust の ForecastConfig::default と比べる）
    forecast_for_metal   例ごとに、入力と forecast_for_metal(**入力) の戻り値（例外なら型の名前と文）
    parts                部品の関数ごとに、引数と戻り値の並び
    libm                 上を回す間に予測のモジュールの math.log・math.exp が受けた値と返した値（重なりは 1 つ）

値の書き方: float は {"$float": repr(x)}（Rust は serde_json の小数の読み方に頼らず、repr の文字を正しく丸めて読む。
NaN・無限大も書ける）、date は {"$date": "YYYY-MM-DD"}、タプルは配列、例外は
{"$raise": 型の名前, "message": str(例外)}。
例の文書（cases.json）の数は JSON の数のまま書き（小数には小数点か指数を付ける）、NaN・無限大だけ
{"$float": "nan"} と書く。

履歴は cases.json の histories に「作り方」で書き（walk は乱歩、geometric は一定の伸び、ほかに flat・plateaus・
steps・items）、例からは {"$history": 名前, …} で引く（drop・drop_days_of_month・take・set_last_price・reverse・
append・insert で手を加える）。
部品の引数では {"$series": 履歴}・{"$returns_of": 履歴}・{"$prices": 履歴}・{"$metal_returns": 履歴} で、
本物の Python の関数に通したものを渡せる。為替のリターンは {"$fx": {…}}（金属のリターンを scale で割り、
noise を足す・constant）。道具が開いた値を基準に書くので、Rust のテストは expected.json だけを読めばよい。
（CPU の FMA の有無で libm の答えが変わらないように、glibc に FMA を使わない版を選ばせてから作る。GLIBC_TUNABLE）

作り直すとき（本番と同じ python:3.13-slim で。CI の「基準」が tools/fixtures/regen.py から回す）:

    python rust/apps/web/tests/fixtures/forecast_pure/generate.py
"""

import json
import math
import os
import random
import statistics
import sys
from datetime import date, datetime, timedelta
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import web_harness as harness  # noqa: E402

CASES = HERE / "cases.json"
OUTPUT = HERE / "expected.json"
GENERATED_BY = "rust/apps/web/tests/fixtures/forecast_pure/generate.py"
# Rust の ForecastConfig の欄と同じ並び（モジュールの定数の名前, どのモジュールか）。
CONFIG_NAMES = (
    ("FORECAST_INTERVAL_WIDTH_MULTIPLIER", "series"),
    ("FORECAST_INTERVAL_WIDTH_MULTIPLIER_MIN", "series"),
    ("FORECAST_LLM_WEIGHT", "models"),
    ("FORECAST_TILT_MAX_PCT_PER_DAY", "models"),
    ("FORECAST_INTERVAL_PROB", "models"),
    ("FX_BETA_MIN_SAMPLES", "models"),
    ("FORECAST_ACCURACY_GOOD_MAE_PCT", "models"),
    ("FORECAST_ACCURACY_BAD_MAE_PCT", "models"),
    ("FORECAST_CONFIDENCE_CAP_WITHOUT_ACCURACY", "models"),
    ("FORECAST_WIDTH_REFERENCE_PCT", "models"),
)
# forecast_for_metal の引数のうち、本番の呼び出し（_forecast_all_metals）が float() を通して渡すもの。
FLOAT_ARGS = ("fx_daily_factor", "news_score", "llm_score", "llm_confidence")
# float か None を渡すもの（本番は SQL の集計を float にしたもの）。
OPTIONAL_FLOAT_ARGS = ("recent_mae_pct", "recent_coverage")
# CPU に FMA があると、glibc は log・exp・pow に FMA を使う版を選び、最後のビットが本番の CPU（Sandy Bridge。FMA が
# 無い）と Rust のテスト（QEMU の Sandy Bridge のふり）の答えと違いうる。FMA・AVX2 を使わない版を選ばせて作る。
GLIBC_TUNABLE = "glibc.cpu.hwcaps=-AVX2,-FMA"


def ensure_baseline_libm() -> None:
    """Linux なら、glibc に FMA・AVX2 を使わない版の libm を選ばせた環境で、自分を 1 回だけ起動し直す。

    glibc は起動のときにしか GLIBC_TUNABLES を読まないので、環境変数を足してから exec し直す。足してあれば何もしない。
    """
    current = os.environ.get("GLIBC_TUNABLES", "")
    if not sys.platform.startswith("linux") or GLIBC_TUNABLE in current:
        return
    value = f"{current}:{GLIBC_TUNABLE}" if current else GLIBC_TUNABLE
    os.execve(sys.executable, [sys.executable, *sys.argv], {**os.environ, "GLIBC_TUNABLES": value})


def load_modules() -> SimpleNamespace:
    """環境変数を消してから（係数を既定にする）、予測のモジュールを読み込む。webapp/app.py は読まない。"""
    harness.prepare_environment()
    from webapp import forecast_models, forecast_series, forecast_utils

    return SimpleNamespace(models=forecast_models, series=forecast_series, utils=forecast_utils)


def enc(value: Any) -> Any:
    """Python の値を基準の書き方にする（モジュールの説明）。"""
    if value is None or isinstance(value, (bool, str, int)):
        return value
    if isinstance(value, float):
        return {"$float": repr(value)}
    if isinstance(value, date):
        return {"$date": value.isoformat()}
    if isinstance(value, (list, tuple)):
        return [enc(item) for item in value]
    if isinstance(value, dict):
        return {str(key): enc(item) for key, item in value.items()}
    raise TypeError(f"基準に書けない値: {type(value).__name__}")


def dec(value: Any) -> Any:
    """例の文書の値を Python の値にする（{"$float": "nan"} だけを読み替える）。"""
    if isinstance(value, list):
        return [dec(item) for item in value]
    if isinstance(value, dict):
        if set(value) == {"$float"}:
            return float(value["$float"])
        return {key: dec(item) for key, item in value.items()}
    return value


def raised(exc: BaseException) -> dict[str, str]:
    """例外の書き方（型の名前と str）。"""
    return {"$raise": type(exc).__name__, "message": str(exc)}


def outcome(function: Any, *args: Any, **kwargs: Any) -> Any:
    """呼んだ答えを基準の書き方で（例外ならその型の名前と文）。"""
    try:
        return enc(function(*args, **kwargs))
    except Exception as exc:
        return raised(exc)


def day_after(start: date, days: int) -> str:
    """start から days 日あとの ISO の日付。"""
    return (start + timedelta(days=days)).isoformat()


def walk(spec: dict[str, Any], start: date) -> list[dict[str, Any]]:
    """乱歩（tests の _build_price_history と同じ作り。drift で上げ・下げ、digits=None で丸めない）。"""
    rng = random.Random(spec["seed"])
    price = float(spec["price"])
    digits = spec.get("digits", 4)
    items = []
    for i in range(spec["n"]):
        if i > 0:
            step = rng.uniform(-spec["step"], spec["step"])
            if "drift" in spec:
                step += spec["drift"]
            price *= math.exp(step)
        value = price if digits is None else round(price, digits)
        items.append({"date": day_after(start, i), "price_per_gram": value})
    return items


def expand_recipe(recipe: dict[str, Any]) -> list[dict[str, Any]]:
    """histories の作り方 1 つを、履歴の辞書の並びにする。"""
    ((kind, spec),) = recipe.items()
    if kind == "items":
        # 行をそのまま書いたもの（読めない行・文字の値段・ISO の週の日付などを混ぜる）。
        return dec(spec)
    start = date.fromisoformat(spec.get("start", "2026-06-01"))
    if kind == "walk":
        return walk(spec, start)
    if kind == "geometric":
        # tests の「区間が潰れて正規近似へ回る」例と同じ式（1000.0 * (1 + r) ** i）。
        base = float(spec["price"])
        rate = spec["rate"]
        return [{"date": day_after(start, i), "price_per_gram": base * (1 + rate) ** i} for i in range(spec["n"])]
    if kind == "flat":
        return [{"date": day_after(start, i), "price_per_gram": float(spec["price"])} for i in range(spec["n"])]
    if kind == "plateaus":
        prices = [float(level) for level, count in spec["levels"] for _ in range(count)]
        return [{"date": day_after(start, i), "price_per_gram": price} for i, price in enumerate(prices)]
    if kind == "steps":
        return [{"date": day_after(start, i), "price_per_gram": dec(price)} for i, price in enumerate(spec["prices"])]
    raise SystemExit(f"知らない履歴の作り方: {kind}")


class Builder:
    """例の文書の印（$history・$series など）を、本物の Python の値に開く。"""

    def __init__(self, histories: dict[str, Any], modules: SimpleNamespace) -> None:
        """作り方の表と、予測のモジュールを受け取る。"""
        self.histories = histories
        self.modules = modules

    def history(self, spec: dict[str, Any]) -> list[Any]:
        """{"$history": 名前, …} を履歴の辞書の並びにする（手の加え方はモジュールの説明）。"""
        # 作り方は呼ぶたびに新しい辞書を作るので、set_last_price で書き換えても、ほかの例に響かない。
        items = expand_recipe(self.histories[spec["$history"]])
        days = set(spec.get("drop_days_of_month", []))
        if days:
            items = [item for item in items if date.fromisoformat(item["date"]).day not in days]
        for index in sorted(spec.get("drop", []), reverse=True):
            del items[index]
        if "take" in spec:
            items = items[: spec["take"]]
        if "set_last_price" in spec:
            items[-1]["price_per_gram"] = dec(spec["set_last_price"])
        if spec.get("reverse"):
            items.reverse()
        for index, row in spec.get("insert", []):
            items.insert(index, dec(row))
        items.extend(dec(spec.get("append", [])))
        return items

    def fx(self, spec: dict[str, Any]) -> dict[str, float]:
        """{"$fx": {…}} を為替の日次リターン（日付の文字 → float）にする。

        金属の履歴（history）の日次リターンを取り、scale で割って noise（一様乱数の幅）を足す。
        constant なら全部その値。limit で先頭からの日数を絞り、skip_every で n 日ごとに 1 日落とす。
        """
        items = self.history(spec["history"])
        models = self.modules.models
        metal = models.daily_returns_by_date(models.extract_price_series(items))
        rng = random.Random(spec.get("seed", 0))
        out: dict[str, float] = {}
        for index, (key, value) in enumerate(metal.items()):
            if index >= spec.get("limit", len(metal)):
                break
            if spec.get("skip_every") and index % spec["skip_every"] == 0:
                continue
            if "constant" in spec:
                out[key] = float(spec["constant"])
                continue
            noise = rng.uniform(-spec["noise"], spec["noise"]) if spec.get("noise") else 0.0
            out[key] = value / spec["scale"] + noise
        return out

    def pairs(self, spec: dict[str, Any]) -> tuple[dict[str, float], dict[str, float]]:
        """estimate_fx_beta の（金属, 為替）の組を乱数で作る（tests の ForecastModelsTests と同じ作り）。

        為替は fx_scale 倍の一様乱数（-0.01〜0.01）、金属は beta 倍。fx_constant なら為替は全部その値、
        nan_at の位置は NaN。
        """
        rng = random.Random(spec["seed"])
        metal: dict[str, float] = {}
        fx: dict[str, float] = {}
        for i in range(spec["n"]):
            key = f"2026-01-{i + 1:03d}"
            value = rng.uniform(-0.01, 0.01) * spec.get("fx_scale", 1.0)
            if "fx_constant" in spec:
                value = float(spec["fx_constant"])
            if i == spec.get("nan_at"):
                value = math.nan
            fx[key] = value
            metal[key] = spec["beta"] * value
        return metal, fx

    def resolve(self, value: Any) -> Any:
        """印を開く（印でない値は dec と同じ）。"""
        if isinstance(value, list):
            return [self.resolve(item) for item in value]
        if not isinstance(value, dict):
            return value
        if set(value) == {"$float"}:
            return float(value["$float"])
        if "$history" in value:
            return self.history(value)
        series = self.modules.series
        models = self.modules.models
        if "$series" in value:
            return series.parse_price_history(self.history(value["$series"]))
        if "$returns_of" in value:
            return series.build_return_series(series.parse_price_history(self.history(value["$returns_of"])))
        if "$prices" in value:
            return models.extract_prices(self.history(value["$prices"]))
        if "$metal_returns" in value:
            return models.daily_returns_by_date(models.extract_price_series(self.history(value["$metal_returns"])))
        if "$fx" in value:
            return self.fx(value["$fx"])
        if "$squares" in value:
            rng = random.Random(value["$squares"]["seed"])
            scale = value["$squares"]["scale"]
            return [[rng.uniform(-scale, scale), 2.0] for _ in range(value["$squares"]["count"])]
        if "$roots" in value:
            rng = random.Random(value["$roots"]["seed"])
            return [[1.0 + rng.uniform(-0.05, 0.05), 1.0 / steps] for steps in range(2, value["$roots"]["upto"] + 1)]
        return {key: self.resolve(item) for key, item in value.items()}


class RecordingMath:
    """予測のモジュールの math の代わり。log と exp が受け取った値と返した値を控え、ほかは本物の math に回す。"""

    def __init__(self, seen: set[str]) -> None:
        """控えを書く集合を受け取る。"""
        self._seen = seen

    def __getattr__(self, name: str) -> Any:
        """log・exp 以外は本物。"""
        return getattr(math, name)

    def log(self, x: float) -> float:
        """math.log（例外なら控えない）。"""
        value = math.log(x)
        self._seen.add(f"log {x!r} {value!r}")
        return value

    def exp(self, x: float) -> float:
        """math.exp（例外なら控えない）。"""
        value = math.exp(x)
        self._seen.add(f"exp {x!r} {value!r}")
        return value


def forecast_kwargs(document: dict[str, Any], case: dict[str, Any], builder: Builder) -> dict[str, Any]:
    """例の入力（base に with を重ねたもの）を、forecast_for_metal のキーワード引数にする。"""
    raw = {**document["base"], **case.get("with", {})}
    unknown = sorted(set(raw) - set(document["base"]))
    if unknown:
        raise SystemExit(f"{case['name']}: 知らない引数 {', '.join(unknown)}")
    kwargs: dict[str, Any] = {}
    for key, value in raw.items():
        resolved = builder.resolve(value)
        if key == "today":
            resolved = datetime.fromisoformat(value)
        elif key in FLOAT_ARGS:
            resolved = float(resolved)
        elif key in OPTIONAL_FLOAT_ARGS and resolved is not None:
            resolved = float(resolved)
        elif key == "article_count":
            resolved = int(resolved)
        kwargs[key] = resolved
    return kwargs


def forecast_case(document: dict[str, Any], case: dict[str, Any], builder: Builder) -> dict[str, Any]:
    """1 つの例を回す（入力も開いた形で書く）。"""
    kwargs = forecast_kwargs(document, case, builder)
    args = {key: (value.isoformat() if key == "today" else enc(value)) for key, value in kwargs.items()}
    result = outcome(builder.modules.models.forecast_for_metal, **kwargs)
    entry: dict[str, Any] = {"name": case["name"]}
    if case.get("note"):
        entry["note"] = case["note"]
    entry["args"] = args
    entry["result"] = result
    return entry


def part_functions(modules: SimpleNamespace) -> dict[str, Any]:
    """部品の名前 → （引数の並び → 戻り値）。"""
    series, models, utils = modules.series, modules.models, modules.utils
    return {
        "interval_width_multiplier": lambda a: series.interval_width_multiplier(
            a[0], measured_coverage=a[1], nominal_prob=a[2]
        ),
        "parse_price_history": lambda a: series.parse_price_history(a[0]),
        "build_return_series": lambda a: series.build_return_series(a[0]),
        "robust_daily_sigma": lambda a: series.robust_daily_sigma(a[0]),
        "percentile": lambda a: series._percentile(a[0], a[1]),
        "horizon_log_returns": lambda a: series.horizon_log_returns(a[0], a[1]),
        "horizon_interval": lambda a: series.horizon_interval(
            a[0], a[1], horizon_days=a[2], interval_prob=a[3], measured_coverage=a[4]
        ),
        "normal_quantile": lambda a: series._normal_quantile(a[0]),
        "count_gaps": lambda a: series.count_gaps(a[0]),
        "extract_prices": lambda a: models.extract_prices(a[0]),
        "extract_price_series": lambda a: models.extract_price_series(a[0]),
        "daily_returns_by_date": lambda a: models.daily_returns_by_date(a[0]),
        "estimate_fx_beta": lambda a: models.estimate_fx_beta(a[0], a[1], fallback=a[2]),
        "accuracy_confidence_adjustment": lambda a: models.accuracy_confidence_adjustment(a[0]),
        "coverage_confidence_adjustment": lambda a: models.coverage_confidence_adjustment(a[0], nominal=a[1]),
        "daily_trend": lambda a: models.daily_trend(a[0], window=a[1]),
        "daily_volatility": lambda a: models.daily_volatility(a[0], window=a[1]),
        "clamp": lambda a: utils.clamp(a[0], a[1], a[2]),
        "safe_float": lambda a: utils.safe_float(a[0]),
        "clip_text": lambda a: utils.clip_text(a[0], a[1]),
        "round": lambda a: round(a[0], a[1]),
        "format": lambda a: format(a[0], a[1]),
        "sum": lambda a: sum(a[0]),
        "fsum": lambda a: math.fsum(a[0]),
        "fmean": lambda a: statistics.fmean(a[0]),
        "median": lambda a: statistics.median(a[0]),
        "pstdev": lambda a: statistics.pstdev(a[0]),
        "pow": lambda a: a[0] ** a[1],
    }


def part_args(name: str, entry: Any, builder: Builder) -> list[Any]:
    """部品の例 1 つを、引数の並びにする（estimate_fx_beta の pairs だけ 2 つの引数に開く）。"""
    if name == "estimate_fx_beta" and isinstance(entry, dict):
        if "pairs" in entry:
            metal, fx = builder.pairs(entry["pairs"])
        else:
            metal, fx = builder.resolve(entry["metal"]), builder.resolve(entry["fx"])
        return [metal, fx, float(entry["fallback"])]
    return builder.resolve(entry)


def expand_entries(entries: list[Any], builder: Builder) -> list[Any]:
    """部品の例の並びのうち、{"$squares": …}・{"$roots": …} を（底, 指数）の組の並びに開く（pow の節）。"""
    out: list[Any] = []
    for entry in entries:
        if isinstance(entry, dict) and ("$squares" in entry or "$roots" in entry):
            out.extend(builder.resolve(entry))
        else:
            out.append(entry)
    return out


def build(document: dict[str, Any]) -> dict[str, Any]:
    """例の文書を回して、基準の中身を作る。"""
    modules = load_modules()
    builder = Builder(document["histories"], modules)
    names = [case["name"] for case in document["forecast_for_metal"]]
    duplicated = sorted({name for name in names if names.count(name) > 1})
    if duplicated:
        raise SystemExit(f"例の名前が重なっている: {', '.join(duplicated)}")
    functions = part_functions(modules)
    unknown = sorted(set(document["parts"]) - set(functions))
    if unknown:
        raise SystemExit(f"知らない部品: {', '.join(unknown)}")
    seen: set[str] = set()
    recorder = RecordingMath(seen)
    with patch.object(modules.series, "math", recorder), patch.object(modules.models, "math", recorder):
        forecasts = [forecast_case(document, case, builder) for case in document["forecast_for_metal"]]
        parts = {}
        for name, entries in document["parts"].items():
            rows = []
            for entry in expand_entries(entries, builder):
                args = part_args(name, entry, builder)
                rows.append({"args": enc(args), "result": outcome(functions[name], args)})
            parts[name] = rows
    config = {name: enc(getattr(getattr(modules, where), name)) for name, where in CONFIG_NAMES}
    return {
        "generated_by": GENERATED_BY,
        "config": config,
        "forecast_for_metal": forecasts,
        "parts": parts,
        "libm": sorted(seen),
    }


def main(argv: list[str]) -> int:
    """cases.json（引数があればそのパス）を読み、expected.json（2 つ目の引数があればそのパス）に書く。"""
    ensure_baseline_libm()
    source = Path(argv[0]) if argv else CASES
    target = Path(argv[1]) if len(argv) > 1 else OUTPUT
    document = json.loads(source.read_text(encoding="utf-8"))
    harness.write_json(target, build(document))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
