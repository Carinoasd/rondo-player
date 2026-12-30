"""產生展示用的音樂庫（虛構內容），用來截圖檢查介面。用法：python tests/demo.py <rondo-tool> <資料夾> [曲數]"""
import hashlib
import json
import random
import sqlite3
import subprocess
import sys
import time
from pathlib import Path

from PIL import Image, ImageDraw

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from rondo import library as lib  # noqa: E402
from rondo.names import key  # noqa: E402

SEI, MEI = "東山 佐倉 水瀬 花澤 小倉 早見 雨宮 上坂 内田 鬼頭 高橋 伊藤 悠木 茅野 種田 石川 大西 楠木 日笠 能登".split(), "奈央 綾音 祈 香菜 唯 沙織 天 すみれ 真礼 明里 李依 美来 碧 愛衣 梨沙 由依 沙織 ともり 陽子 麻美子".split()
WORKS = ["星屑のメロディア", "蒼穹のアルカディア", "放課後しっぽクラブ", "魔法少女セレナ☆リリカ", "ようこそ月面喫茶へ", "終末列車は眠らない", "境界線上のオルゴール", "異世界でパン屋をはじめました", "機動要塞グランヴェルト", "ひだまりデイズ"]
WORDS = "夢 光 空 星 花 風 約束 未来 恋 心 記憶 永遠 キミ 旋律 Starlight Melody 祈り 涙 夜明け 奇跡 翼 青春 虹 Brand-new Traveler ひかり 時計 魔法 手紙 Prologue 海".split()
GENRES = ["Anime", "Game", "J-Pop", "Soundtrack", "Vocal", "アニメ", "Classical", "Rock"]
ZH = ["孤獨的星球巡迴演唱會完整收藏版", "城市裡的月光", "我們的時光旅行", "海邊的下午"]
LONG = "ラジオCD「放課後しっぽクラブのもふもふ放送局〜今夜もキミとつながる秘密の周波数〜」Vol.3 ゲスト出演者全員集合スペシャル＆未公開エピソード大放出!!【初回限定豪華盤】"


def main(tool, out, n):
    r = random.Random(7)
    (out / "covers").mkdir(parents=True)
    (out / "music").mkdir()
    singers = [a + b for a in SEI for b in MEI]
    r.shuffle(singers)
    writers = [b + a for a in SEI for b in "健太 誠 翔 大輔 一郎 真一 拓也 達也 亮 直樹".split()]
    title = lambda: r.choice(["{}の{}", "{}と{}", "{}〜{}〜", "{} {}"]).format(r.choice(WORDS), r.choice(WORDS))
    song = out / "music/1.flac"
    subprocess.run(["ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i", "sine=f=330:d=240", "-ar", "96000", "-sample_fmt", "s32", str(song)], check=True)
    db, i, a, now = lib.connect(out / "library.db"), 0, 0, time.time()
    while i < n:
        w, who, kind = r.choice(WORKS), r.choice(singers[:300]), a % 6
        name = LONG if a == 3 else ZH[a // 6 % 4] if kind == 5 else [f"TVアニメ「{w}」オリジナルサウンドトラック{a}", f"{title()} / {who}", f"TVアニメ「{w}」キャラクターソングCD Vol.{a % 9 + 1}", f"ゲーム『{w}』ボーカルコレクション {a}", title()][kind]
        size = r.choice([2, 4, 4, 12, 14, 24])
        g, hi, y = r.choice(GENRES), r.random(), 1988 + a % 37
        for t in range(size):
            c = f"{r.choice(WORDS)}{r.choice(MEI)}"
            tags = {"ok": True, "title": title() if t != 1 else LONG[:70], "album": name, "albumartist": [who], "artist": [f"{c} (CV. {who})"] if kind == 2 else [who] + r.sample(singers, r.choice([0, 0, 1])),
                    "composer": [r.choice(writers)], "lyricist": [r.choice(writers)], "arranger": [r.choice(writers)], "track": t + 1, "disc": 1, "dur": 240 if a == 0 else r.randrange(8000, 36000) / 100,
                    "rate": 96000 if hi > .8 else 44100, "bits": 24 if hi > .8 else 16 if hi > .2 else 0, "year": y, "genre": g, "label": "展示唱片", "catalog": f"DEMO-{a:04}"}
            path = out / f"music/{a:05}/{t:02}.{'flac' if hi > .2 else 'mp3'}"
            if a == 0:
                path.parent.mkdir(exist_ok=True)
                path = path.with_suffix(".flac")
                path.hardlink_to(song)
                path.with_suffix(".lrc").write_text("".join(f"[{s // 60:02}:{s % 60:02}.00]{r.choice(WORDS)}の{r.choice(WORDS)}を{r.choice(WORDS)}に重ねて\n" for s in range(0, 235, 5)), encoding="utf-8")
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,?,?,?,?)", (str(path), 1, 1, json.dumps(tags, ensure_ascii=False), now - a * 5000))
            i += 1
        a += 1
    for (p,) in r.sample(db.execute("SELECT path FROM files WHERE id<4000").fetchall(), 900):
        db.executemany("INSERT INTO plays VALUES(?,?)", [(p, now - r.random() * 1e7)] * r.choice([1, 2, 5]))
    db.commit()
    db.close()
    print(subprocess.run([tool, "rebuild", str(out)], capture_output=True, encoding="utf-8"))
    db = sqlite3.connect(out / "library.db")
    arts = [draw(out, r, k) for k in range(40)]
    db.executemany("UPDATE albums SET cover=? WHERE id=?", [(arts[i % 40], i) for (i,) in db.execute("SELECT id FROM albums").fetchall() if i % 4])
    db.execute("INSERT INTO kv VALUES('folders',?)", (json.dumps([str(out / "music")]),))
    db.commit()
    outside(db, out, r, arts, singers, now)


def draw(out, r, k):
    name = hashlib.sha1(str(k).encode()).hexdigest()[:20]
    im, (a, b) = Image.new("RGB", (700, 700)), [tuple(r.randrange(40, 230) for _ in range(3)) for _ in range(2)]
    d = ImageDraw.Draw(im)
    for y in range(700):
        d.line([(0, y), (700, y)], tuple(int(p + (q - p) * y / 700) for p, q in zip(a, b)))
    for _ in range(9):
        x, y, z = r.randrange(700), r.randrange(700), r.randrange(40, 260)
        d.ellipse([x - z, y - z, x + z, y + z], outline=(255, 255, 255), width=r.randrange(1, 9))
    im.save(out / f"covers/{name}_l.jpg")
    im.resize((320, 320)).save(out / f"covers/{name}_s.jpg")
    return name


def outside(db, out, r, arts, singers, now):
    x = sqlite3.connect(out / "external.db")
    x.execute("CREATE TABLE IF NOT EXISTS x_item(kind TEXT,key TEXT,state TEXT,ref TEXT,by TEXT,data TEXT,options TEXT,at REAL,due REAL,tries INT DEFAULT 0,PRIMARY KEY(kind,key))")
    put = lambda kind, k, ref, data: x.execute("INSERT OR REPLACE INTO x_item(kind,key,state,ref,by,data,options,at,due,tries) VALUES(?,?,'ok',?,'auto',?,'[]',?,?,0)", (kind, k, ref, json.dumps(data, ensure_ascii=False), now, now + 1e7))
    who = db.execute("SELECT id,name,key FROM people WHERE is_char=0 ORDER BY n DESC").fetchall()
    for i, (_, name, k) in enumerate(who[:260]):
        rel = lambda t, n, back=False: {"type": t, "back": back, "ref": "", "name": n, "ended": False}
        put("person", k, f"00000000-0000-4000-8000-{i:012}", {"name": name, "type": "Person", "begin": "1990-02-25", "end": None, "area": "東京都", "aliases": ["Demo Name", "デモ・ネーム", name + "（舊名義）"],
            "rels": [rel("member of band", "スフィア・デモ"), rel("collaboration", who[i + 1][1])] + [rel("voice actor", f"{c}役の少女") for c in WORDS[:14]]})
        put("wiki", k, f"Q{i + 1}", {"mbid": f"00000000-0000-4000-8000-{i:012}", "bio": {"text": f"{name}是虛構的日本女性聲優、歌手，出身於東京都，隸屬於展示事務所。這段文字只用來檢查版面，內容全部是編的。\n" * 5, "lang": "zh-Hant", "title": name, "url": "https://zh.wikipedia.org/wiki/x"},
            **({"photo": {"cover": arts[i % 40], "file": "Demo.jpg", "page": "https://commons.wikimedia.org/wiki/File:Demo.jpg", "author": "展示作者", "license": "CC BY 4.0", "license_url": "https://creativecommons.org/licenses/by/4.0/"}} if i % 3 else {})})
    for i, w in enumerate(WORKS):
        k = "".join(c for c in lib.norm(w) if c.isalnum())
        put("work", k, f"Q{i}", {"title": w, "kind": "anime" if i % 3 else "game", "year": 2010 + i, "url": ""})
        put("anime", k, str(i), {"title": w, "kind": "anime", "year": 2010 + i, "url": "", "cast": [{"name": f"{c}ちゃん", "cv": [r.choice(singers[:300])]} for c in WORDS[:12]]})
    for k, t in db.execute("SELECT key,title FROM albums ORDER BY added DESC LIMIT 200").fetchall():
        put("album", k, "00000000-0000-4000-8000-000000000000", {"title": t, "first": "2017-06-07", "date": "2017-06-07", "country": "JP", "barcode": "4988000000000", "types": ["Album", "Soundtrack"], "formats": [["CD", 2]], "edition": True,
            "staff": [{"role": q, "name": r.choice(singers), "ref": ""} for q in ("producer", "mix", "mastering", "violin", "violin", "electric guitar", "design/illustration", "liner notes")]})
    x.commit()


if __name__ == "__main__":
    main(sys.argv[1], Path(sys.argv[2]), int(sys.argv[3]) if len(sys.argv) > 3 else 50_000)
