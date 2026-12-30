"""介面的對比：封面是全白、全黑、高彩度時，文字和背景都要有 4.5:1 以上。用 `air.js` 真正的算法和 `style.css` 真正的顏色。"""
import json
import re
import shutil
import subprocess
from pathlib import Path

import pytest

WEB = Path(__file__).resolve().parent.parent / "web"
CSS = (WEB / "style.css").read_text(encoding="utf-8")
COVERS = {"全白": (255, 255, 255), "全黑": (0, 0, 0), "紅": (255, 0, 0), "綠": (0, 255, 0), "藍": (0, 0, 255), "黃": (255, 255, 0), "青": (0, 255, 255), "洋紅": (255, 0, 255), "拼貼": None}
RUN = """
const px = f => { const a = new Uint8ClampedArray(32 * 32 * 4); for (let i = 0; i < 1024; i++) { const c = f(i % 32, i >> 5); a.set([...c, 255], i * 4) } return a }
const bars = [[255, 255, 255], [255, 0, 0], [0, 255, 0], [0, 0, 0], [255, 255, 0], [0, 0, 255], [0, 255, 255], [255, 0, 255]]
const out = {}
for (const [name, c] of Object.entries(COVERS)) {
  const big = spread(tone(px((x, y) => c || bars[(x >> 2) ^ (y >> 3)])), 160, 100), seen = new Map()
  for (let i = 0; i < big.length; i += 4) { const p = [big[i], big[i + 1], big[i + 2]]; seen.set(p.join(), p) }
  out[name] = [...seen.values()]
}
console.log(JSON.stringify(out))
"""


def color(name):
    v = re.search(rf"--{name}: (#[0-9a-f]+);", CSS)[1][1:]
    v = v if len(v) > 4 else "".join(c * 2 for c in v)
    return tuple(int(v[i:i + 2], 16) for i in (0, 2, 4)), (int(v[6:8], 16) / 255 if len(v) == 8 else 1.0)


def over(top, under):
    (c, a) = top
    return tuple(x * a + y * (1 - a) for x, y in zip(c, under))


def light(c):
    r, g, b = (v / 255 / 12.92 if v / 255 <= .04045 else ((v / 255 + .055) / 1.055) ** 2.4 for v in c)
    return .2126 * r + .7152 * g + .0722 * b


def ratio(text, under):
    a, b = sorted((light(over(text, under)), light(under)))
    return (b + .05) / (a + .05)


@pytest.fixture(scope="module")
def backs():
    node = shutil.which("node")
    assert node, "需要 Node.js 才能測介面的對比"
    src = (WEB / "air.js").read_text(encoding="utf-8") + f"\nconst COVERS = {json.dumps(COVERS)}\n" + RUN
    r = subprocess.run([node, "--input-type=module", "-"], input=src, capture_output=True, encoding="utf-8")
    assert r.returncode == 0, r.stderr
    return json.loads(r.stdout)


@pytest.mark.parametrize("cover", COVERS)
def test_text_is_readable_on_any_cover(backs, cover):
    text, soft, white = color("text"), color("soft"), ((255, 255, 255), 1.0)
    for back in backs[cover] + [color("base")[0]]:
        for name in ("hover", "lift"):  # 直接在背景上，以及在卡片、按鈕、輸入框上
            for under in (back, over(color(name), back)):
                assert ratio(text, under) >= 4.5 and ratio(soft, under) >= 4.5, (cover, back, name)
        assert ratio(white, over(color("over"), back)) >= 4.5, (cover, back)


def test_menu_and_player_are_readable_over_a_white_page():
    """選單與播放列底下可能正好捲到全白的封面。"""
    for page in [(255, 255, 255), (0, 0, 0), (255, 255, 0), (0, 255, 255)]:
        for name in ("glass", "dock"):
            glass = over(color(name), page)
            assert ratio(color("text"), glass) >= 4.5 and ratio(color("soft"), glass) >= 4.5, (page, name)
    for name in ("text", "soft", "hot"):
        assert ratio(color(name), color("panel")[0]) >= 4.5, name


def test_wave_shows_what_has_been_played():
    """波形播過與還沒播的分得出來，兩種都看得清楚。"""
    dock = over(color("dock"), (255, 255, 255))
    assert ratio(color("wave"), dock) >= 3 and ratio(color("text"), color("wave")[0]) >= 3


def test_covers_keep_their_colour(backs):
    """壓暗之後仍看得出是哪一種顏色，不是一片黑。"""
    assert all(p[0] > 60 and p[1] < 20 and p[2] < 20 for p in backs["紅"])
    assert all(p[2] > 60 for p in backs["藍"])
    assert all(max(p) <= 1 for p in backs["全黑"])


def test_blur_stays_off_the_player():
    """進度線一直在動，播放列若有毛玻璃，每一下都要重算背景的模糊，閒置 CPU 會變成兩倍。"""
    rules = [r for r in re.sub(r"/\*.*?\*/", "", CSS, flags=re.S).split("}") if re.search(r"backdrop-filter: (?!none)", r)]
    assert rules and all("#bar" not in r.split("{")[-2] and "#top" in r.split("{")[-2] or "#nav" in r.split("{")[-2] or ".find" in r.split("{")[-2] for r in rules), rules
