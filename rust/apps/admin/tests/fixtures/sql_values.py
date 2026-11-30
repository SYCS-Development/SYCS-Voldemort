"""SQL エディタの基準（sql_split・sql_api）で、asyncpg が返す Python の値を JSON の印で書くための読み方。

Rust のテスト（tests/sql_split_golden.rs・sql_api_golden.rs の py_value）が、同じ印から同じ値（PyValue）を作る。

    null・真偽・整数・小数・文字・並び   そのまま（並びは list）
    {"$int": "123…"}                    64 ビットに収まらない整数
    {"$float": "nan"}                   float("nan")・"inf"・"-inf" など
    {"$decimal": "1.50"}                Decimal("1.50")
    {"$dt": [年, 月, 日, 時, 分, 秒, μ秒, 時差の分か null]}   datetime（時差が null なら時差なし）
    {"$date": [年, 月, 日]}             date
    {"$time": [時, 分, 秒, μ秒, 時差の分か null]}             time
    {"$td": [日, 秒, μ秒]}              timedelta
    {"$uuid": "…"}                      UUID
    {"$bytes": "00ff"}                  bytes（16 進）
    {"$bytes_repeat": ["00", 2001]}     bytes（16 進をくり返したもの）
    {"$repeat": ["x", 5000]}            文字をくり返したもの
    {"$tuple": [...]}                   tuple
    {"$dict": [[鍵, 値], ...]}          dict（鍵も印で書ける）
    {"$object": "文字"}                 str() がその文字になる、ほかの型の値
    {"$ip": "192.168.0.1/24"}           ipaddress.ip_interface など（"/" が無ければ ip_address）
"""

import ipaddress
from datetime import date, datetime, time, timedelta, timezone
from decimal import Decimal
from typing import Any
from uuid import UUID


class Opaque:
    """str() が決めた文字になる値（_cell の「ほか」の枝を通すため）。"""

    def __init__(self, text: str) -> None:
        """文字を覚える。"""
        self.text = text

    def __str__(self) -> str:
        """覚えた文字。"""
        return self.text


def _zone(minutes: Any) -> Any:
    """時差の分から tzinfo を作る（null なら None）。"""
    if minutes is None:
        return None
    return timezone(timedelta(minutes=int(minutes)))


def _ip(text: str) -> Any:
    """ipaddress の値（"/" があれば interface）。"""
    if "/" in text:
        return ipaddress.ip_interface(text)
    return ipaddress.ip_address(text)


def py_value(value: Any) -> Any:
    """印つきの JSON を Python の値にする（印はモジュールの説明）。"""
    if isinstance(value, list):
        return [py_value(item) for item in value]
    if not isinstance(value, dict):
        return value
    if len(value) != 1:
        raise SystemExit(f"印は 1 つだけ書く: {value}")
    (key, arg), *_ = value.items()
    makers = {
        "$int": lambda a: int(a),
        "$float": lambda a: float(a),
        "$decimal": lambda a: Decimal(a),
        "$dt": lambda a: datetime(*a[:7], tzinfo=_zone(a[7] if len(a) > 7 else None)),
        "$date": lambda a: date(*a),
        "$time": lambda a: time(*a[:4], tzinfo=_zone(a[4] if len(a) > 4 else None)),
        "$td": lambda a: timedelta(days=a[0], seconds=a[1], microseconds=a[2]),
        "$uuid": lambda a: UUID(a),
        "$bytes": lambda a: bytes.fromhex(a),
        "$bytes_repeat": lambda a: bytes.fromhex(a[0]) * int(a[1]),
        "$repeat": lambda a: str(a[0]) * int(a[1]),
        "$tuple": lambda a: tuple(py_value(item) for item in a),
        "$dict": lambda a: {py_value(k): py_value(v) for k, v in a},
        "$object": lambda a: Opaque(str(a)),
        "$ip": _ip,
    }
    if key not in makers:
        raise SystemExit(f"知らない印: {key}")
    return makers[key](arg)
