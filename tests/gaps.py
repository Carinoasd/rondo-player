"""對答案：`coverage` 印出的結果和題目（core/tests/coverage/gaps-*.json）比，分種類數出空白、補到、配錯。
用法：python tests/gaps.py <題目.json> <結果.jsonl>　加 -v 列出每一筆空白。「現在」是畫面上顯示的（以前的結果沒有 `now`，就看 AniList 與 Wikidata），「補上」是它空白、Bangumi 有的。"""
import collections
import json
import sys
import unicodedata


def key(name):
    """和程式的 `names::key` 相同：全半形、大小寫、空格不同的算同一個名字。"""
    return "".join(unicodedata.normalize("NFKC", name).split()).casefold()


def works(questions, rows):
    # 同一個專輯名稱可能有好幾題（不同年份的重製版）
    got = {(r["album"], r.get("year")): r for r in rows}
    for q in questions:
        r = got.get((q["title"], q["year"])) or got.get((q["title"], None), {})
        # 「now」是把三個來源放在一起看之後，畫面上真正顯示的
        old = r["now"] if "now" in r else next((r[k] for k in ("anime", "wiki") if isinstance(r.get(k), dict) and r[k].get("id")), None)
        new = r.get("bangumi")

        def grade(x):
            if not x:
                return "空白"
            # Wikidata 常把動畫電影寫成電影
            same = x["kind"] == q["kind"] or (x["kind"] == "film" and q["kind"] == "anime")
            return "對" if same and x["year"] in q["first"] else "配錯"
        a, b = grade(old), grade(new)
        note = "　".join(f"{n} {x['kind']} {x['year']} {x['title']}" for n, x in (("現在", old), ("Bangumi", new)) if x)
        yield q["group"], f"{q['title']}　答案 {q['kind']} {q['first']}　{note}", {"現在" + a, "Bangumi " + b} | ({"補上"} if (a, b) == ("空白", "對") else set()) | ({"有介紹"} if new and new.get("intro") else set())


def people(questions, rows):
    """同名不同人的題目分成幾批跑，題目照出現的順序放進第一個還沒有這個名字的那批。"""
    got, seen = {(r["batch"], key(r["name"])): r for r in rows if r["kind"] == "person"}, []
    for q in questions:
        k = key(q["name"])
        i = next((i for i, s in enumerate(seen) if k not in s), len(seen))
        seen[i:i + 1] = [seen[i] | {k}] if i < len(seen) else [{k}]
        r = got.get((i, k), {})
        new, bio = r.get("bangumi") or {}, bool((r.get("wiki") or {}).get("bio"))
        marks = {"MusicBrainz 對到"} if r.get("state") == "ok" else set()
        marks |= {"現在有簡介"} if bio else {"現在空白"}
        marks |= {"Bangumi 陷阱配錯" if q["wrong"] else "Bangumi 對到"} if new else {"Bangumi 空白"}
        marks |= {"有介紹"} if new.get("bio") else set()
        marks |= {"補上"} if new.get("bio") and not bio else set()
        yield q["group"], f"{q['name']}　{q['role']}　{q['note']}　{new.get('url', '')} {new.get('begin') or ''}", marks


def albums(questions, rows):
    got = {r["name"]: r for r in rows if r["kind"] == "album"}
    for q in questions:
        r = next((v for k, v in got.items() if k.startswith(q["title"] + " / ")), {})
        art, new = r.get("art") == "ok", bool(r.get("bangumi"))
        yield q["group"], f"{q['title']}　{q['artist']}　{(r.get('bangumi') or {}).get('page', '')}", ({"MusicBrainz 對到"} if r.get("state") == "ok" else set()) | {"現在有封面" if art else "現在空白"} | ({"補上"} if new and not art else set())


def main(questions, results, *show):
    q = json.load(open(questions, encoding="utf-8"))
    rows = [json.loads(x) for x in open(results, encoding="utf-8")]
    how = people if "role" in q[0] else works if "first" in q[0] else albums
    table = collections.defaultdict(collections.Counter)
    for group, text, marks in how(q, rows):
        table[group].update({"題"} | marks)
        if any("配錯" in m for m in marks) or ("-v" in show and any("空白" in m for m in marks)):
            print("、".join(sorted(marks)) + "：" + text)
    total = sum(table.values(), collections.Counter())
    keys = sorted(total, key=lambda k: (k != "題", k))
    print("種類", *keys, sep="\t")
    for g, t in [*table.items(), ("合計", total)]:
        print(g, *(t[k] for k in keys), sep="\t")


if __name__ == "__main__":
    main(*sys.argv[1:])
