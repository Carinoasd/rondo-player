"""介面的語言：每個字都包好、每種語言都有翻譯、翻譯表裡沒有用不到的。寫法見 docs/I18N.md。

漏翻時會列出字句與位置。程式裡的字直接從原始碼找，不必登記；真的不是給人看的才加進 `NOT_SHOWN`、`DATA`。
"""
import json
import re
import shutil
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
WEB, PAGES, LANGS = ROOT / "web", ("index.html", "remote.html", "pair.html"), ("zh-Hans", "ja", "en")
#: 中日文的字與標點；全形空格只是間隔，不算
HAN = re.compile("[\u3001-\u30ff\u3400-\u9fff\uff01-\uff5e]")

#: 網頁裡不是介面文字的：比對用的字、不會顯示的內部錯誤
NOT_SHOWN = {
    "phone-find.js": None,  # 整個檔案都是比對用的字表
    "phone-sw.js": {"太久"}, "phone-engine.js": {"太久"}, "phone-store.js": {"不完整"}, "phone.js": {"離線"},
    "phone-settings.js": {"主機名"}, "playlist-import.js": {"匯入的清單"},  # 電腦給的代號
    "pages.js": {"繁體中文", "简体中文", "日本語"}, "screen.js": {"繁體中文", "简体中文", "日本語"},  # 每種語言自己的名稱
    "phone-library.js": {"、"},  # 和電腦給的演出者同一種寫法，搜尋與排序要用
    "ui.js": {"～"},  # 連號的品番
    "palette.js": {"output device 輸出裝置"},  # 另外可以打的字
    "shelf.js": {"漢", "ァ", "ヶ", "あかさたなはまやらわ", "ぁあぃいぅうぇえぉおゔ", "かきくけこ", "さしすせそ", "たちっつてと", "なにぬねの", "はひふへほ", "まみむめも", "ゃやゅゆょよ", "らりるれろ", "ゎわゐゑをん"},
    "stats.js": {"{0}年", "{0}年{1}月", "{0}月{1}日", "{0}日", "－"},  # 繁體中文自己的日期寫法，其他語言用 Intl
}
#: 後端整個檔案都是比對用的字、問題報告或指令列工具
DATA = {"names.rs", "romaji.rs", "yomi.rs", "say.rs", "search.rs", "compare.rs", "report.rs", "health.rs", "ext/judge.rs", "ext/fetch.rs", "ext/bangumi.rs", "ext/zh.rs", "ext/credit.rs", "ext/songs.rs", "ext/missing.rs", "ext/missing/exam.rs", "ext/which.rs", "discs.rs", "charset.rs", "bin/rondo-tool.rs"}
#: 後端不會顯示的呼叫：寫進紀錄檔的、程式自己的假設、比對用的
QUIET = {"log", "crate::log", "rondo_core::log", "expect", "Regex::new", "assert!", "assert_eq!", "contains"}
#: 後端其他不給人看的字句
SILENT = {
    "update.rs": {"更新功能：{0}", "有", "沒有", "自動檢查：{0}", "開", "關", "頻道：{0}", "無法啟動而退回：{0}"},  # 問題報告
    "steady.rs": {"{0}：{1} 次，{2}{3}", "，已停下", "位置不明", "外部元件", "測試"}, "zone.rs": {"{0} 手機 {1}：{2} {3}"},  # 問題報告、紀錄檔、測試用
    "backup/mend.rs": {"沒有可用的備份，損壞的資料庫也讀不到", "修復後的資料沒有通過檢查"},  # 只寫進紀錄檔
    "cover.rs": {"表紙"}, "trouble.rs": {"無法啟動 mpv", "找不到 mpv", "無法開啟視窗"},  # 比對用
    "queue.rs": {"曲目", "最愛", "最近播放"}, "export.rs": {"最愛"},  # 佇列與匯出檔裡的名稱；佇列的由 playlist-tools.js 換
    "radio.rs": {"無伴奏"},  # 比對用
    "remote.rs": {"瀏覽器"}, "import.rs": {"匯入的清單"}, "playlist_api.rs": {"匯入", "、{0}"},  # 存起來的名稱
}


# ---------- 從原始碼找字串 ----------

def cook(s):
    esc = {"n": "\n", "t": "\t", "r": "\r", "0": "\0"}
    return re.sub(r"\\(?:u\{([0-9a-fA-F]+)\}|u([0-9a-fA-F]{4})|x([0-9a-fA-F]{2})|\r?\n\s*|(.))", lambda m: chr(int(m[1] or m[2] or m[3], 16)) if m[1] or m[2] or m[3] else esc.get(m[4], m[4] or ""), s)


def script(src):
    """JS 裡的每個字串：(位置, 結尾, 前面的標記, 內容, 外面是哪些呼叫)。樣板字串的變數寫成 {0}、{1}。"""
    out = []

    def template(i, tag, start, calls):
        parts, n, j = [], 0, i
        while True:
            if src[i] == "\\":
                i += 2
            elif src[i] == "`":
                out.append((start, i + 1, tag, "".join(parts) + cook(src[j:i]), calls))
                return i + 1
            elif src.startswith("${", i):
                parts.append(cook(src[j:i]) + "{%d}" % n)
                n += 1
                i = j = code(i + 2, True, calls)
            else:
                i += 1

    def code(i, nested, calls):
        stack, prev = [], ""
        around = lambda: calls + tuple(c for c in stack if c)
        while i < len(src):
            c = src[i]
            if c.isspace():
                i += 1
            elif src.startswith("//", i):
                i = src.find("\n", i) % (len(src) + 1)
            elif src.startswith("/*", i):
                i = src.index("*/", i) + 2
            elif c in "'\"":
                j = i + 1
                while src[j] != c:
                    j += 2 if src[j] == "\\" else 1
                out.append((i, j + 1, "", cook(src[i + 1:j]), around()))
                i, prev = j + 1, "'"
            elif c == "`":
                i, prev = template(i + 1, prev if src[i - 1].isalnum() else "", i, around()), "'"
            elif c == "/" and (not prev or prev[-1] in "(,=:[!&|?{};+-*%~^<>" or prev in ("return", "typeof", "case", "in", "of", "await")):
                i, box = i + 1, False
                while src[i] != "/" or box:
                    box = src[i] == "[" or box and src[i] != "]"
                    i += 2 if src[i] == "\\" else 1
                i, prev = i + 1, "'"
            elif c.isalnum() or c in "_$":
                prev = re.match(r"[\w$]+", src[i:])[0]
                i += len(prev)
            else:
                if c in "([{":
                    name = re.search(r"([\w$.]+)$", src[max(0, i - 60):i]) if c == "(" else None
                    stack.append(name[1] if name else "")
                elif c in ")]}":
                    if not stack and nested:
                        return i + 1
                    stack.pop()
                i, prev = i + 1, c
        return i

    code(0, False, ())
    return sorted(out)


def rust(src):
    """Rust 裡的每個字串：(位置, 內容, 外面是哪些呼叫)。`format!` 的變數寫成 {0}、{1}。測試不算。"""
    src = re.split(r"#\[cfg\((?:test|all\(test, \w+\))\)\]\n *mod ", src)[0]
    src = re.sub(r"(?ms)^( *)#\[test\]\n.*?^\1\}$", lambda m: "\n" * m[0].count("\n"), src)
    out, stack, i = [], [], 0
    while i < len(src):
        c, raw = src[i], re.match(r'r(#*)"', src[i:]) if src[i] == "r" and not (i and (src[i - 1].isalnum() or src[i - 1] == "_")) else None
        if src.startswith("//", i):
            i = src.find("\n", i) % (len(src) + 1)
        elif raw:
            end = src.index('"' + raw[1], i + len(raw[0]))
            out.append((i, src[i + len(raw[0]):end], tuple(stack)))
            i = end + 1 + len(raw[1])
        elif c == '"':
            j = i + 1
            while src[j] != '"':
                j += 2 if src[j] == "\\" else 1
            s, n = cook(src[i + 1:j]), iter(range(99))
            if stack and stack[-1] in ("format!", "write!"):
                s = re.sub(r"\{\{|\}\}|\{[^{}]*\}", lambda m: m[0][0] if m[0] in ("{{", "}}") else "{%d}" % next(n), s)
            out.append((i, s, tuple(stack)))
            i = j + 1
        elif c == "'":
            m = re.match(r"'(\\u\{[^}]*\}|\\x..|\\.|[^\\'])'", src[i:])
            i += len(m[0]) if m else 1
        else:
            if c in "([{":
                name = re.search(r"([\w:]+!?)$", src[max(0, i - 60):i]) if c == "(" else None
                stack.append(name[1] if name else "")
            elif c in ")]}" and stack:
                stack.pop()
            i += 1
    return out


def spot(path, src, at):
    return f"{path.relative_to(ROOT).as_posix()}:{src.count(chr(10), 0, at) + 1}"


def reasons(src):
    """讀標籤的程式只有「為什麼解不開」會顯示：`locked`、`reason` 裡寫的，以及它們用到的常數。"""
    src = re.split(r"#\[cfg\(test\)\]\n *mod ", src)[0]
    body = "".join(m[0] for m in re.finditer(r"(?ms)^( *)(?:pub )?fn (?:locked|reason)\(.*?^\1\}$", src))
    return re.findall(r'"([^"]*)"', body) + [m[2] for m in re.finditer(r'(?m)^(?:pub(?:\(\w+\))? )?const (\w+): &str = "([^"]*)";', src) if re.search(rf"\b{m[1]}\b", body)]


def groups():
    """設定的分類與每一列的名稱：同時是代號，所以寫原文，顯示時才換。"""
    src = (WEB / "settings.js").read_text("utf-8")
    at = src.index("export const GROUPS = ")
    return {s for p, _, _, s, _ in script(src) if at < p < src.index("\n]\n", at) and HAN.search(s)}


def is_row(name, src, at, end, s, names):
    """分類表裡的每一項，以及 `['名稱', 控制項]` 的名稱。"""
    return s in names and (name == "settings.js" or name in ("pages.js", "shelf.js") and src[at - 1] == "[" and src[end] == ",")


def collect():
    """(網頁的每個字句 → 出現在哪裡, 後端說的 → 出現在哪裡, 沒有包好的)"""
    used, said, loose, names = {}, {}, [], groups()
    for p in sorted(WEB.glob("*.js")):
        if p.name.startswith("lang-") or NOT_SHOWN.get(p.name, 0) is None:
            continue
        src = p.read_text("utf-8")
        for at, end, tag, s, calls in script(src):
            if not HAN.search(s):
                continue
            if tag == "T" or "T.words" in calls or is_row(p.name, src, at, end, s, names):
                used.setdefault(s, spot(p, src, at))
            elif s not in NOT_SHOWN.get(p.name, ()):
                loose.append(f"{spot(p, src, at)}　{s}")
    for name in PAGES:
        p = WEB / name
        src = re.sub(r"<!--.*?-->", "", p.read_text("utf-8"), flags=re.S)
        for m in re.finditer(r"<[a-z0-9]+([^>]*)>([^<]*)", src):
            mark = re.search(r'\sdata-t(?:="([^"]*)")?', m[1])
            for s in [*re.findall(r'(?<!data-t)="([^"]*)"', m[1]), m[2].strip()]:
                if HAN.search(s) and mark:
                    used.setdefault(s + ("|" + mark[1] if mark[1] else ""), spot(p, src, m.start()))
                elif HAN.search(s):
                    loose.append(f"{spot(p, src, m.start())}　{s}")
    for base in (ROOT / "core/src", ROOT / "app/src"):
        for p in sorted(base.rglob("*.rs")):
            name = p.relative_to(base).as_posix()
            if name in DATA:
                continue
            src = p.read_text("utf-8")
            if name.startswith("tags/"):
                for s in filter(HAN.search, reasons(src)):
                    said.setdefault(s, spot(p, src, src.index(f'"{s}"')))
                continue
            for at, s, calls in rust(src):
                s = {"」「": "{0}」「{1}"}.get(s, s)  # 好幾件事接成一串：「甲」「乙」一直出錯
                # 規則運算式與單獨的標點不是給人看的；只有標點但帶變數的是（例如「{0}：{1}」）
                if HAN.search(s) and (re.search("[\u3400-\u9fff]", s) or "{0}" in s) and not QUIET & set(calls) and s not in SILENT.get(name, ()) and not re.search(r"\(\?|\\[bdsw]|\[\^|SELECT ", s):
                    said.setdefault(s, spot(p, src, at))
    return used, said, loose


def tables(lang):
    """翻譯檔的兩段：網頁裡的字、後端說的。每一段都是單純的 JSON，`//` 開頭的是註解。"""
    src = (WEB / f"lang-{lang}.js").read_text("utf-8")
    body = "\n".join(line for line in src[src.index("{"):src.rindex("}") + 1].split("\n") if not line.startswith("//"))

    def once(pairs):
        twice = {k for i, (k, _) in enumerate(pairs) if k in dict(pairs[:i])}
        assert not twice, f"重複：{sorted(twice)}"
        return dict(pairs)
    return json.loads(f"[{body}]", object_pairs_hook=once)


@pytest.fixture(scope="module")
def found():
    return collect()


# ---------- 檢查 ----------

def test_every_text_goes_through_t(found):
    assert not found[2], "這些字沒有包成 T`…`：\n" + "\n".join(found[2])


@pytest.mark.parametrize("lang", LANGS)
def test_every_text_is_translated(found, lang):
    missing = [f"{where}　{s}" for used, have in zip(found, tables(lang)) for s, where in used.items() if s not in have]
    assert not missing, f"lang-{lang}.js 還沒有 {len(missing)} 句：\n" + "\n".join(missing)


@pytest.mark.parametrize("lang", LANGS)
def test_nothing_is_left_over(found, lang):
    extra = [s for used, have in zip(found, tables(lang)) for s in have if s not in used]
    assert not extra, f"lang-{lang}.js 有 {len(extra)} 句已經沒有用到：\n" + "\n".join(extra)


def test_reasons_are_in_the_report():
    """問題報告只留認得的句子：解不開的理由沒有列進去，就只剩「其他訊息」。"""
    known = (ROOT / "core/src/report.rs").read_text("utf-8")
    all_ = {s for p in sorted((ROOT / "core/src/tags").glob("*.rs")) for s in reasons(p.read_text("utf-8")) if HAN.search(s)}
    assert len(all_) > 10 and not (lost := [s for s in all_ if f'"{s}"' not in known]), lost


def test_nothing_is_fixed_when_the_file_loads():
    """檔案開頭直接用 T`…` 的，換語言之後不會跟著變，要用 T.words 或寫成函式。"""
    fixed = []
    for p in sorted(WEB.glob("*.js")):
        src = p.read_text("utf-8")
        for at, _, tag, s, _ in script(src) if not p.name.startswith("lang-") else []:
            begun = max(m.start() for m in re.finditer(r"^(?=\S)", src[:at + 1], re.M))  # 這個敘述從哪裡開始
            if tag == "T" and not re.search(r"=>|\bfunction\b|\basync\b|\w\([^()]*\) \{", src[begun:at]):
                fixed.append(f"{spot(p, src, at)}　{s}")
    assert not fixed, "\n".join(fixed)


def test_translated_text_is_not_compared():
    """拿翻過的字去比，換了語言就對不上；兩邊都是介面同時翻出來的才可以。"""
    both = {("pages.js", "開始電台"), ("phone-drag.js", "移到最前面")}  # 選單的項目
    bad = [f"{spot(p, src, m.start())}　{m[0]}" for p in sorted(WEB.glob("*.js")) if not p.name.startswith("lang-") for src in [p.read_text("utf-8")]
           for m in re.finditer(r"[!=]==\s*T`([^`]*)`|T`([^`]*)`\s*[!=]==", src) if (p.name, m[1] or m[2]) not in both]
    assert not bad, "\n".join(bad)


BLANK = re.compile(r"\{(\d)(?:\|([^{}|]*)\|([^{}|]*))?\}")


@pytest.mark.parametrize("lang", LANGS)
def test_the_blanks_are_the_same(lang):
    """變數一個都不能少；單複數寫成 {0|track|tracks}，寫錯的會原樣出現在畫面上。"""
    plain = lambda text: set(re.findall(r"\{(\d)\}", text))
    wrong = [f"{s} → {to}" for have in tables(lang) for s, to in have.items() if plain(s) != plain(to) or re.search(r"[{}|]", BLANK.sub("", to)) or not to.strip() or s.count("\n") != to.count("\n")]
    assert not wrong, "\n".join(wrong)


@pytest.mark.parametrize("lang, code", [("zh-Hans", "gb2312"), ("ja", "cp932"), ("en", "cp1252")])
def test_nothing_of_another_script_is_left(lang, code):
    """簡體裡不混繁體、英文裡沒有中文字：用各自的舊編碼寫不出來的就是混進來的。全形空格只是間隔。"""
    odd = lambda text: "".join(c for c in text if not c.replace("\u3000", " ").encode(code, "ignore"))
    assert odd("檔 track") == "檔"
    wrong = [f"{odd(to)}　{to}" for have in tables(lang) for to in have.values() if odd(to)]
    assert not wrong, "\n".join(wrong)


def test_numbers_and_dates_follow_the_language():
    """排序不同：每種語言都照日文排，換語言時順序不變。"""
    loose = [spot(p, src, m.start()) for p in sorted(WEB.glob("*.js")) for src in [p.read_text("utf-8")]
             for m in re.finditer(r"\.toLocale\w*String\((?!T\.lang)|\bIntl\.(?!Collator)\w+\((?!T\.lang)|\bCollator\((?!'ja'\))|\.localeCompare\(", src)]
    assert not loose, "\n".join(loose)


def test_the_style_only_changes_other_languages():
    """繁體中文的畫面不變：每一條都要寫明是哪種語言。"""
    css = re.sub(r"/\*.*?\*/", "", (WEB / "lang.css").read_text("utf-8"), flags=re.S)
    heads = [h.strip() for h in re.findall(r"([^{};]+)\{", css) if not h.strip().startswith("@media")]
    # 括號裡的逗號不是分隔
    each = [x.strip() for h in heads for x in re.sub(r"\((?:[^()]|\([^()]*\))*\)", lambda m: m[0].replace(",", "\0"), h).split(",")]
    loose = [x.replace("\0", ",") for x in each if not re.match(r":root(\[lang=(ja|en|zh-Hans)\]|:is\((\[lang=(ja|en|zh-Hans)\][\0 ]*)+\)|:not\(\[lang=zh-Hant\])", x)]
    assert len(heads) > 5 and not loose, loose


# ---------- 實際執行 look.js ----------

STUB = """
const store = {}, root = { dataset: {}, lang: 'zh-Hant' }, heard = []
globalThis.window = globalThis; globalThis.localStorage = { getItem: k => store[k] ?? null, setItem: (k, v) => store[k] = v }
globalThis.document = { documentElement: root, querySelector: s => s.includes('lang.css') ? { sheet: { cssRules: [1] } } : null, querySelectorAll: () => [] }
globalThis.dispatchEvent = e => heard.push(e.type)
"""


def run(js):
    node = shutil.which("node")
    if not node:
        pytest.skip("沒有 node")
    code = STUB + (WEB / "look.js").read_text("utf-8") + f"\nconst out = await (async () => {{ {js} }})(); console.log(JSON.stringify(out))"
    r = subprocess.run([node, "--input-type=module", "-"], input=code.encode(), capture_output=True, cwd=WEB)
    assert r.returncode == 0, r.stderr.decode()
    return json.loads(r.stdout.decode())


def test_traditional_chinese_is_what_was_written(found):
    """沒有選別的語言時，包起來和沒包起來一模一樣；選過再換回來也是。"""
    want = [BLANK.sub(lambda m: f"${m[1]}&", s.split("|")[0]) for s in found[0]]
    js = f"const all = {json.dumps(list(found[0]))}, say = () => all.map(s => T(s, '$0&', '$1&', '$2&')); const a = say(); await T.use('ja'); const b = say(); await T.use('zh-Hant'); return [a, b, say(), T.lang ?? null, root.lang, store.lang]"
    first, other, back, lang, tag, kept = run(js)
    assert first == back == want and other != want
    assert (lang, tag, kept) == (None, "zh-Hant", "zh-Hant")
    assert run("const n = 3, s = '名稱'; return [T`已加入 ${n} 首` === `已加入 ${n} 首`, T`${s}：${n}` === `${s}：${n}`, T`關閉|不用`, T.said('沒有輸出'), T.said(undefined) === undefined]") == [True, True, "關閉", "沒有輸出", True]


def test_what_is_not_translated_stays_as_written():
    assert run("await T.use('en'); return [T`以後才加的 ${2} 句`, T('以後才加的|註明'), T.said('以後才有的錯誤'), T.said('夢の光'), T.said(null)]") == ["以後才加的 2 句", "以後才加的", "以後才有的錯誤", "夢の光", None]
    # 介面用的詞不會拿去換後端給的內容，例如叫「最愛」的清單
    assert run("await T.use('en'); return [T.said('最愛'), T('最愛')]") == ["最愛", "Favorites"]


def test_one_and_many():
    assert run("await T.use('en'); return [1, 2, 0, '1', '1,234'].map(n => T`${n} 首`)") == ["1 track", "2 tracks", "0 tracks", "1 track", "1,234 tracks"]
    assert run("await T.use('ja'); return [T`${1} 首`, T`找到 ${3} / ${9} 首`]") == ["1曲", "9曲中3曲が見つかりました"]


def test_tables_follow_the_language():
    """檔案開頭的對照表不必重做。連按兩種語言時，後選的算數，不管哪個檔案先到。"""
    js = "const w = T.words([['week', '每週'], ['x', { a: '弱' }]]), say = () => [w[0][0], w[0][1], w[1][1].a, Object.values(w[1][1])[0]], out = [say()]; for (const l of ['ja', 'en', 'zh-Hant']) { await T.use(l); out.push(say()) } return out"
    assert run(js) == [["week", "每週", "弱", "弱"], ["week", "週", "弱", "弱"], ["week", "Week", "Light", "Light"], ["week", "每週", "弱", "弱"]]
    assert run("await Promise.all([T.use('ja'), T.use('en'), T.use('zh-Hans')]); return [T.lang, root.lang, store.lang, heard]") == ["zh-Hans", "zh-Hans", "zh-Hans", ["rondo:lang"]]


@pytest.mark.parametrize("lang", LANGS)
def test_every_message_of_the_backend_is_recognised(lang):
    """帶變數的樣式不會被別的樣式搶走。"""
    have = tables(lang)[1]
    keys = [k for k in have if k != "{0}：{1}"]
    got = run(f"await T.use('{lang}'); return {json.dumps(keys)}.map(k => T.said(k.replace(/\\{{(\\d)\\}}/g, 'v$1')))")
    fill = lambda s: BLANK.sub(lambda m: m[3] if m[3] is not None else f"v{m[1]}", s)
    wrong = [f"{k}：{g}，應該是 {fill(have[k])}" for k, g in zip(keys, got) if g != fill(have[k])]
    assert not wrong, "\n".join(wrong)
