"""書架外觀：對比、書背文字、索引、切換與保留。用 `shelf.js`、`look.js` 真正的程式和 `shelf.css` 真正的顏色。"""
import json
import re
import shutil
import subprocess
from pathlib import Path

import pytest
from test_night import light

WEB = Path(__file__).resolve().parent.parent / "web"
read = lambda name: (WEB / name).read_text(encoding="utf-8")
sheet = lambda name: re.sub(r"/\*.*?\*/", "", read(name), flags=re.S)
CSS, PLAIN = sheet("shelf.css"), sheet("plain.css")
NIGHT, SHELF = ":root[data-plain]:not([data-look])", ":root[data-plain][data-look=shelf]"
# 畫面用的東西換成假的，其餘照原樣執行
STUB = """
const calls = [], root = { dataset: {} }, store = STORE, meta = { setAttribute: (k, v) => meta[k] = v }
const localStorage = { getItem: k => store[k] ?? null, setItem: (k, v) => store[k] = v }
const document = { documentElement: root, querySelector: () => meta, querySelectorAll: () => [] }, window = globalThis
globalThis.innerWidth = 1440; globalThis.innerHeight = 900; globalThis.addEventListener = () => {}
globalThis.fetch = async (url, o) => { calls.push([url, o?.body]); return {} }
const get = async url => { calls.push([url]); return { tints: {}, done: true } }, act = (...a) => calls.push(['act', ...a]), keep = (k, v) => localStorage.setItem(k, v)
const pick = {}, tabs = (list, now, on) => { pick[list[0][0] ? 'look' : 'ground'] = { list, now, on }; return { setAttribute() {} } }
const h = (tag, a, ...kids) => ({ tag, kids, replaceChildren() {} }), onGround = () => {}, ibtn = h, icon = h, menu = h, virtual = h, main = {}, REMOTE = false, SLIM = { matches: false }, cover = h, albumMenu = h
"""


def run(js, store=None):
    node = shutil.which("node")
    if not node:
        pytest.skip("沒有 node")
    shelf = re.sub(r"^import .*$", "", read("shelf.js"), flags=re.M).replace("export ", "")
    code = STUB.replace("STORE", json.dumps(store or {})) + read("look.js") + shelf + f"\nconst out = await (async () => {{ {js} }})(); console.log(JSON.stringify(out))"
    r = subprocess.run([node, "--input-type=module", "-"], input=code.encode(), capture_output=True)
    assert r.returncode == 0, r.stderr.decode()
    return json.loads(r.stdout.decode())


def test_upright_marks_belong_to_this_look_only():
    """直排時轉正的「！」用 `.up`。別的樣式也叫這個名字時，每一個都會自己佔一行（0.8.0 的更新畫面留下一條）。"""
    assert ".up {" in CSS
    for name in ("style.css", "plain.css", "phone.css", "remote.css"):
        assert not re.search(r"\.up(?![\w-])", sheet(name)), name


def color(name):
    v = re.search(rf"--{name}: #([0-9a-f]{{6}});", CSS)[1]
    return tuple(int(v[i:i + 2], 16) for i in (0, 2, 4))


def ratio(a, b):
    x, y = sorted((light(a), light(b)), reverse=True)
    return (x + .05) / (y + .05)


def test_text_is_readable_everywhere():
    for back in ("base", "dock", "panel", "glass"):
        for name in ("text", "soft", "hot"):
            assert ratio(color(name), color(back)) >= 4.5, (name, back)
    assert ratio((255, 255, 255), color("text")) >= 4.5
    # 寫死的字色與底色：還沒唱到的歌詞、沒有封面的底
    lyric = re.search(r"#now \.words button \{[^}]*color: #([0-9a-f]{6})", CSS)[1]
    assert ratio(tuple(bytes.fromhex(lyric)), color("base")) >= 4.5
    for back in re.findall(r"\.(?:nocover|face) \{[^}]*background: #([0-9a-f]{6})", CSS):
        assert ratio(color("text"), tuple(bytes.fromhex(back))) >= 4.5


def test_wave_shows_what_has_been_played():
    for back in ("dock", "panel"):
        assert ratio(color("wave"), color(back)) >= 3
    assert ratio(color("text"), color("wave")) >= 3


def test_spines_are_readable_for_any_cover():
    """封面的主色與第二色是任何組合時，書背的字都要有 4.5:1 以上。"""
    worst = run("""
      const v = [0, 32, 64, 96, 128, 160, 192, 224, 255], hex = c => c.map(x => x.toString(16).padStart(2, '0')).join(''), list = v.flatMap(r => v.flatMap(g => v.map(b => hex([r, g, b]))))
      let low = 99, at
      for (const a of list) for (const b of ['ffffff', '000000', 'ff0000', '00ff00', '0000ff', 'ffff00', '808080', a]) for (let n = 0; n < 5; n++) { const x = contrast(...colours(a + b, n)); if (x < low) { low = x; at = [a, b, n] } }
      for (let n = 0; n < 40; n++) low = Math.min(low, contrast(...colours(undefined, n)))
      return [low, at]""")
    assert worst[0] >= 4.5, worst


def test_spines_keep_the_colour_of_the_cover():
    red, blue = run("return [colours('c81e28ffffff', 0)[0], colours('1e3cc8ffffff', 0)[0]]")
    assert red[0] > 2 * red[2] and blue[2] > 2 * blue[0]


def test_long_titles_fit_and_keep_the_volume():
    """放不下時省略中間；同系列的書靠結尾的集數分辨。"""
    long = "TVアニメ「ようこそ月面喫茶へ」オリジナルサウンドトラック"
    out = run(f"""return [cut('夢', 10), cut({json.dumps(long)} + '12', 12), cut({json.dumps(long)} + ' Vol.3', 12), cut('あ'.repeat(300), 12), tall(cut({json.dumps(long)} + ' Vol.3', 12)),
      [800, 264, 214].map(h => plan({{ title: 'あ'.repeat(300), artist: 'い'.repeat(80), n: 400 }}, h)), plan({{ title: '', artist: null }}, 264)]""")
    assert out[0] == "夢" and out[1].endswith("…12") and out[2].endswith("…Vol.3") and out[3].endswith("…") and out[4] <= 12
    assert all(24 <= p["w"] <= 90 for p in [*out[5], out[6]])


def test_index_covers_the_whole_list():
    names = [c + str(i) for c in ("あ", "ガ", "ぱ", "ヴ", "亜", "夢", "A", "z", "１", "★") for i in range(30)]
    kinds, marks, none = run(f"""const l = {json.dumps(names)}.map(title => ({{ title, year: 2000 }}))
      return [[...'あガぱヴａZ１★ッ夢'].map(initial), marks(l, 'title').map(m => [m.name, m.i]), [marks(l.slice(0, 20), 'title'), marks(l, 'added')]]""")
    assert kinds == ["あ", "か", "は", "あ", "A", "Z", "#", "#", "た", "漢"]
    assert marks[0] == ["あ", 0] and len({n for n, _ in marks}) == len(marks) and [i for _, i in marks] == sorted(i for _, i in marks)
    assert none == [[], []]


def values(selector):
    """素色背景的變數，沒有改到的沿用原本的。"""
    base = read("style.css") if selector == NIGHT else CSS
    found = dict(re.findall(r"--([a-z]+): (#[0-9a-f]+);", base.split("}")[0]))
    return found | dict(re.findall(r"--([a-z]+): (#[0-9a-f]+);", PLAIN.split(selector + " {")[1].split("}")[0]))


def over(name, back):
    """把 #rgb、#rrggbb、#rrggbbaa 疊到底色上。"""
    v = name[1:] if len(name) > 4 else "".join(c * 2 for c in name[1:])
    r, g, b, a = bytes.fromhex(v if len(v) == 8 else v + "ff")
    return tuple(c * a / 255 + d * (1 - a / 255) for c, d in zip((r, g, b), back))


@pytest.mark.parametrize("selector, ground", [(NIGHT, (0, 0, 0)), (SHELF, (255, 255, 255))])
def test_plain_backgrounds_are_pure_and_readable(selector, ground):
    v = values(selector)
    for name in ("base", "glass", "dock", "panel"):
        assert over(v[name], (128, 128, 128)) == ground, name
    for name in ("text", "soft", "hot"):
        for under in ("base", "lift", "over", "hover"):
            assert ratio(over(v[name], over(v[under], ground)), over(v[under], ground)) >= 4.5, (name, under)
    assert ratio(over(v["wave"], ground), ground) >= 3 and ratio(over(v["text"], ground), over(v["wave"], ground)) >= 3
    # 分開各層、框住同色封面的細線
    assert ratio(over(v["line"], ground), ground) >= 3


def test_background_belongs_to_each_look():
    out = run("""const now = () => [root.dataset.look ?? null, 'plain' in root.dataset, meta.content ?? null, pick.ground.list[1][1], pick.ground.now]
      const rows = lookPick().map(r => r[0]); calls.length = 0
      const seen = [now()]; pick.ground.on('1'); pick.look.on('shelf'); seen.push(now()); pick.ground.on('1'); pick.look.on('night'); seen.push(now()); pick.ground.on(''); pick.look.on('shelf'); seen.push(now())
      return [rows, seen, store, calls.filter(c => c[0] === '/api/window').map(c => JSON.parse(c[1])).slice(0, 3)]""")
    assert out[0] == ["風格", "背景"]
    assert out[1] == [[None, False, None, "純黑", ""], ["shelf", False, "#dfe5e6", "純白", ""], [None, True, "#000000", "純黑", "1"], ["shelf", True, "#ffffff", "純白", "1"]]
    assert out[2] == {"plain-night": "", "plain-shelf": "1", "look": "shelf"}
    assert out[3] == [{"look": "night", "plain": True}, {"look": "shelf", "plain": False}, {"look": "shelf", "plain": True}]


@pytest.mark.parametrize("store, want", [
    ({"plain-shelf": "1"}, [None, False, None]), ({"plain-night": "1"}, [None, True, "#000000"]),
    ({"look": "shelf", "plain-night": "1"}, ["shelf", False, "#dfe5e6"]), ({"look": "shelf", "plain-shelf": "1"}, ["shelf", True, "#ffffff"])])
def test_background_is_kept(store, want):
    assert run("return [root.dataset.look ?? null, 'plain' in root.dataset, meta.content ?? null]", store) == want


def test_switching_only_changes_the_look():
    out = run("""lookPick(); calls.length = 0; const seen = [[root.dataset.look ?? null, pick.look.now]]
      pick.look.on('shelf'); await null; seen.push([root.dataset.look, store.look, meta.content, on()])
      pick.look.on('night'); await null; seen.push([root.dataset.look ?? null, store.look, meta.content, on()]); return [seen, calls, pick.look.list]""")
    assert out[0] == [[None, "night"], ["shelf", "shelf", "#dfe5e6", True], [None, "night", "#0d0e11", False]]
    # 只讀書背顏色、告訴視窗底色；沒有任何播放操作
    assert {c[0] for c in out[1]} == {"/api/tints", "/api/window"} and [json.loads(c[1]) for c in out[1] if len(c) > 1 and c[1]] == [{"look": "shelf", "plain": False}, {"look": "night", "plain": False}]
    assert out[2] == [["night", "夜場"], ["shelf", "書架"]]


@pytest.mark.parametrize("store, look", [({}, None), ({"look": "night"}, None), ({"look": "?"}, None), ({"look": "shelf"}, "shelf")])
def test_choice_is_kept(store, look):
    assert run("return root.dataset.look ?? null", store) == look


def test_look_is_applied_before_anything_is_drawn():
    """look.js 要是 <head> 裡會擋住畫面的一般腳本，不然會先閃一下夜場。"""
    for page in ("index.html", "remote.html", "pair.html"):
        head = read(page).split("</head>")[0]
        assert '<script src="/look.js"></script>' in head and head.index("/style.css") < head.index("/shelf.css") < head.index("/plain.css"), page


@pytest.mark.parametrize("css, allowed", [
    (CSS, {":root[data-look=shelf]", ":where(:root[data-look=shelf])", "@keyframes draw"}),
    (PLAIN, {NIGHT, SHELF, ":where(:root[data-plain])", f":where({NIGHT})", f":where({SHELF})"})])
def test_other_looks_are_not_touched(css, allowed):
    """shelf.css 與 plain.css 永遠會載入，所以每一條都要限制在自己的外觀裡。"""
    depth, start, tops = 0, 0, []
    for i, c in enumerate(css):
        if c == "{":
            if depth == 0:
                tops.append(css[start:i].strip())
            depth += 1
        elif c == "}":
            depth -= 1
            start = i + 1
    assert depth == 0 and set(tops) == allowed, tops
    assert "url(" not in css and "@import" not in css and "@font-face" not in css


def test_moving_parts_stop_for_reduced_motion():
    calm = CSS.split("@media (prefers-reduced-motion: no-preference)")[0]
    assert not re.search(r"\b(transition|animation):(?! none)", calm)
