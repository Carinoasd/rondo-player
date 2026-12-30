"""設定的分類：每一項都找得到，而且只在一個地方。"""

import json
import re
import subprocess
from pathlib import Path

import pytest

WEB = Path(__file__).resolve().parent.parent / "web"


def read(name):
    return (WEB / name).read_text("utf-8")


def run(code):
    src = re.sub(r"^import .*$", "", read("settings.js"), flags=re.M).replace("export ", "")
    try:
        out = subprocess.run(["node", "-e", src + "\n" + code], capture_output=True, text=True, encoding="utf-8", timeout=60)
    except FileNotFoundError:
        pytest.skip("沒有 node")
    assert out.returncode == 0, out.stderr
    return json.loads(out.stdout)


def test_every_setting_has_one_place():
    page = read("pages.js")
    rows = re.search(r"^const SETTINGS = \[\n(.*?)^\]", page, re.M | re.S)[1]
    titles = set(re.findall(r"^  \['([^']+)',", rows, re.M)) | {"風格", "背景", "清單間距"}
    groups = run("console.log(JSON.stringify(GROUPS))")
    listed = [t for _, _, g in groups for t in g]
    assert len(listed) == len(set(listed)) and set(listed) == titles


def test_new_settings_are_not_lost():
    out = run("""const rows = [['以後才有的', 1], ['鍵盤快速鍵', 2], ['收錄的音樂', 3], ['音樂資料夾', 4]]
      console.log(JSON.stringify([rowsOf('library', rows), rowsOf('system', rows), known('system'), known('沒有這類'), known()]))""")
    assert out == [[["音樂資料夾", 4], ["收錄的音樂", 3]], [["鍵盤快速鍵", 2], ["以後才有的", 1]], "system", "library", "library"]


def test_pages_inside_belong_to_a_group():
    groups, inside = run("console.log(JSON.stringify([GROUPS.map(g => g[0]), INSIDE]))")
    assert set(inside.values()) <= set(groups)
    page = read("pages.js")
    assert "for (const k in INSIDE) pages[k] = inside(k, pages[k])" in page
    assert all(re.search(rf"\b{k}\b", page) for k in inside)
