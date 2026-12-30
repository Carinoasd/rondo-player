"""tests/soak.py 要抓得到刻意製造的記憶體增加，正常時不誤報。用真正的 Rondo，外面包一層會漏的程式。"""
import os
import subprocess
import sys
from pathlib import Path

import pytest

pytest.importorskip("psutil")
import soak  # noqa: E402
from rondo.__main__ import find_mpv  # noqa: E402
from test_compat import TOOL  # noqa: E402

# 每秒多佔 2 MB；soak.py 把 Rondo 與它的上層程序算在一起
LEAKY = """
import subprocess, sys, time
p = subprocess.Popen([{tool!r}, *sys.argv[1:]])
kept = []
while p.poll() is None:
    time.sleep(0.25)
    kept.append(b"x" * (1 << 19))
"""


def test_growth():
    flat = [50 + i % 3 for i in range(200)]
    assert soak.growth(flat[:10], 8) is None
    assert not soak.growth(flat, 8)[2]
    assert not soak.growth([20 + min(i, 60) for i in range(200)], 8)[2]  # 剛開始增加，之後不變
    assert not soak.growth([50 + 40 * (i % 25 == 0) for i in range(200)], 8)[2]  # 偶爾的尖峰
    assert soak.growth([50 + i * 0.1 + i % 5 for i in range(200)], 8)[2]
    assert soak.growth([100 - i % 7 + i // 20 * 4 for i in range(200)], 8)[2]  # 一階一階往上


def test_finds_a_real_leak(tmp_path):
    try:
        find_mpv()
    except SystemExit:
        assert not os.environ.get("RONDO_REQUIRE"), "找不到 mpv"
        pytest.skip("需要 mpv")
    leaky = tmp_path / "leaky.py"
    leaky.write_text(LEAKY.format(tool=str(TOOL)), "utf-8")
    script = Path(soak.__file__)
    runs = {name: subprocess.Popen([sys.executable, str(script), str(tool), "--minutes", "0.75", "--every", "1", "--tracks", "160", "--out", str(tmp_path / name)],
                                   stdout=subprocess.PIPE, stderr=subprocess.STDOUT) for name, tool in (("ok", TOOL), ("leak", leaky))}
    out = {k: (p.communicate(timeout=180)[0].decode("utf-8", "replace"), p.returncode) for k, p in runs.items()}
    assert "記憶體 MB" in out["leak"][0] and "　持續增加" in out["leak"][0].split("記憶體 MB", 1)[1].splitlines()[0], out["leak"][0]
    assert out["leak"][1] == 1 and out["ok"][1] == 0, out["ok"][0]
