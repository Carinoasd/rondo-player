"""畫面細節：清單疏密、讀不到的封面、開啟前就套用的偏好。"""
import json
import re
import shutil
import subprocess
from pathlib import Path

import pytest

WEB = Path(__file__).resolve().parent.parent / "web"
read = lambda name: (WEB / name).read_text(encoding="utf-8")


def node(code):
    exe = shutil.which("node")
    if not exe:
        pytest.skip("沒有 node")
    r = subprocess.run([exe, "--input-type=module", "-"], input=code.encode(), capture_output=True)
    assert r.returncode == 0, r.stderr.decode()
    return json.loads(r.stdout.decode())


def test_row_height_matches_the_style():
    """長清單用算的決定位置，和樣式差一點，捲到後面就整個錯開。"""
    css = read("style.css")
    line = re.search(r"trackList.*?height: rowsTight\(\) \? w < (\d+) \? (\d+) : (\d+) : (\d+)", read("items.js"), re.S)
    tight = css.split(":root[data-rows=tight] {")[1].split("\n}")[0]
    assert re.search(r"\n\.row \{[^}]*height: (\d+)px", css)[1] == line[4]
    assert re.search(r"\.row, \.row\.cov \{ height: (\d+)px", tight)[1] == line[3]
    assert re.search(r"max-width: 700px\) \{ \.row, \.row\.cov[^{]*\{ height: (\d+)px", tight)[1] == line[2]


@pytest.mark.parametrize("store, rows", [({}, None), ({"rows": ""}, None), ({"rows": "tight"}, "tight"), ({"rows": "tight", "look": "shelf"}, "tight")])
def test_density_is_kept_and_off_by_default(store, rows):
    out = node(f"""const store = {json.dumps(store)}, root = {{ dataset: {{}} }}
      globalThis.window = globalThis; globalThis.localStorage = {{ getItem: k => store[k] ?? null }}; globalThis.document = {{ documentElement: root, querySelector: () => null }}
      {read("look.js")}
      console.log(JSON.stringify(root.dataset.rows ?? null))""")
    assert out == rows


def test_missing_cover_shows_the_title():
    src = re.search(r"export function cover\(.*?\n}\n", read("items.js"), re.S)[0].replace("export ", "")
    out = node(f"""const h = (tag, a, ...kids) => ({{ tag, a, kids, removeAttribute(k) {{ delete a[k] }}, replaceWith(x) {{ this.now = x }} }})
      {src}
      const e = cover({{ cover: 'abc', title: '夢' }}, 'l'), small = cover({{ cover: 'abc', title: '夢' }}), wait = [e.a['data-wait'], small.a['data-wait']]
      e.a.onload(); const after = e.a['data-wait'] ?? null; e.a.onerror()
      console.log(JSON.stringify([wait, after, e.now.a.class, e.now.kids[0].kids[0]]))""")
    assert out == [[True, False], None, "cover nocover", "夢"]


def test_selected_state_is_visible_on_light():
    """夜場用白底表示選到；書架是淺色，每一條都要另外換色，否則看不出選了哪個。"""
    blocks = re.findall(r"([^{};]+)\{([^{}]*)\}", re.sub(r"/\*.*?\*/", "", read("style.css"), flags=re.S))
    shelf = read("shelf.css")
    white = {s.strip() for sel, body in blocks if re.search(r"background: #fff\b", body) for s in sel.split(",") if "aria-" in s or ".on" in s or s.strip().startswith("#")}
    # 書架寫成 .row.on, .qi.on { background: none } 之類，用最後一個有意義的名稱比對
    missing = [s for s in white if (re.findall(r"[.#][\w-]+", s) or [s])[0] not in shelf]
    assert not missing, f"shelf.css 沒有處理：{missing}"


def test_picking_works_on_spines():
    """「選取」靠 data-album 找專輯，書背也要有，不能只有卡片。"""
    assert "[data-album]" in read("edit.js")
    assert "'data-album': String(a.id)" in read("shelf.js")


def test_menus_are_measured_from_the_left():
    """留在上次的右邊時，長名稱會被擠成一長條，擋住底下的東西。"""
    out = node("""let hidden = false; const style = { left: '1100px' }
      const pop = { style, contains: () => false, removeAttribute() {}, set hidden(v) { hidden = v } }, document = { activeElement: null }; let popFrom = null
      """ + re.search(r"export function closePop\(.*?\n}\n", read("ui.js"), re.S)[0].replace("export ", "") + """
      closePop(); console.log(JSON.stringify([hidden, style.left]))""")
    assert out == [True, "0"]
