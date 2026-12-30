"""模擬五萬首的音樂庫，比較兩版重建索引與查詢的時間，再量清單與智慧清單。用法：python tests/bench.py <rondo-tool> <暫存資料夾>"""
import json
import random
import shutil
import subprocess
import sys
import time
import urllib.request
from contextlib import closing
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from rondo import library as lib  # noqa: E402

N = 50_000


def fill(db):
    r = random.Random(1)
    pick = lambda n: "".join(r.choice("東山奈央花澤香菜小倉唯水樹佐藤鈴木高橋田中伊渡辺") for _ in range(n))
    singers, writers = [pick(4) for _ in range(4000)], [pick(4) for _ in range(2500)]
    for i in range(N):
        a, who = i // 12, r.sample(singers, r.choice([1, 1, 1, 2, 3, 5]))
        t = {"ok": True, "dur": r.randrange(9000, 40000) / 100, "rate": 44100, "bits": 16, "title": f"{pick(5)} {i}", "album": f"專輯 {a}",
             "artist": [f"{pick(2)} (CV. {x})" if r.random() < .3 else x for x in who], "albumartist": [singers[a % 700]],
             "composer": [r.choice(writers)], "lyricist": [r.choice(writers)], "arranger": [r.choice(writers)],
             "genre": ["Anime", "J-Pop; Rock", "Game"][a % 3], "track": i % 12 + 1, "disc": 1, "year": 1990 + a % 35}
        db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,?,?,?,?)", (rf"/不存在/{a}/{i:05}.flac", 1.5, 1, json.dumps(t, ensure_ascii=False), a))
    db.commit()


def lists(db):
    """200 份清單，其中一份一萬首；再加 5 萬次播放、3000 首最愛。"""
    r = random.Random(2)
    paths = [p for p, in db.execute("SELECT path FROM files ORDER BY id")]
    db.executemany("INSERT INTO plays VALUES(?,?)", [(r.choice(paths[:20000]), 1.7e9 + i) for i in range(50_000)])
    db.executemany("INSERT OR IGNORE INTO likes VALUES(?,?)", [(p, 1.0) for p in r.sample(paths, 3000)])
    songs = r.sample(range(N), 30_000)
    db.executemany("""INSERT INTO pl_song(id,path,title,artist,album,disc,no,dur,size,at) SELECT ?,t.path,t.title,t.artist,a.title,t.disc,t.no,t.dur,f.size,1
        FROM tracks t JOIN albums a ON a.id=t.album_id JOIN files f ON f.id=t.id WHERE t.path=?""", [(i + 1, paths[s]) for i, s in enumerate(songs)])
    for n in range(1, 201):
        db.execute("INSERT INTO pl_list(id,name,at,changed) VALUES(?,?,1,1)", (n, f"清單 {n}"))
        db.executemany("INSERT INTO pl_item(list,song,pos) VALUES(?,?,?)", [(n, r.randrange(30_000) + 1, i) for i in range(10_000 if n == 1 else 150)])
    db.execute("INSERT INTO pl_tag(id,name,key,at) VALUES(1,'標籤','標籤',1)")
    db.executemany("INSERT INTO pl_tagged VALUES(1,'track',?,'',1)", [(str(i),) for i in range(1, 3001)])
    db.commit()


def smart(base, writer, singer):
    """清單與智慧清單，含 HTTP。目標是每一項都在 200 毫秒內。"""
    c = lambda f, op, v, **k: {"f": f, "op": op, "v": v, **k}
    rules = {"作曲者、沒聽過": [c("person", "is", writer, role="composer"), c("plays", "eq", 0)], "人名包含一個字": [c("person", "has", "花", role="any")], "曲名包含": [c("title", "has", "東")],
             "曲風": [c("genre", "is", "Anime")], "作品": [c("work", "has", "專輯")], "標籤": [c("tag", "is", 1)], "全部的歌": [],
             "十二個條件": [c("person", "is", writer, role="any"), c("person", "not", singer, role="artist"), c("album", "hasnt", "9"), c("work", "hasnt", "x"), c("genre", "not", "Jazz"), c("title", "hasnt", "花"), c("year", "ge", 1990),
                         c("quality", "is", 1), c("ext", "is", "flac"), c("liked", "is", False), c("played", "out", 30), c("tag", "not", 1)]}
    def post(path, body):
        q = urllib.request.Request(base + path, json.dumps(body).encode(), {"Content-Type": "application/json"})
        return urllib.request.urlopen(q).read()
    jobs = {"所有清單": lambda: urllib.request.urlopen(base + "api/pl").read(), "一萬首的清單": lambda: urllib.request.urlopen(base + "api/pl/1").read()}
    for k, v in rules.items():
        i = json.loads(post("api/pl", {"name": k, "rule": {"all": True, "rules": v, "sort": "added", "desc": True}}))["id"]
        jobs["智慧清單：" + k] = lambda i=i: urllib.request.urlopen(f"{base}api/pl/{i}").read()
    for k, s in {"一週": 7, "一年": 365, "全部": 9999}.items():
        jobs["聽歌統計：" + k] = lambda s=s: urllib.request.urlopen(f"{base}api/stats?from={1.7e9 + 50_000 - s * 86400}&to=1.8e9").read()
    slow = []
    for k, f in jobs.items():
        t = []
        for _ in range(7):
            a = time.perf_counter(); d = f(); t.append((time.perf_counter() - a) * 1000)
        n = json.loads(d)
        print(f"{k}　{len(n.get('ids', n.get('lists', n.get('tracks', []))))} 筆　第一次 {t[0]:.0f} ms　最慢 {max(t):.0f} ms")
        slow += [k] if max(t) > 200 else []
    print("超過 200 ms：", "、".join(slow) or "沒有")


def main(tool, tmp):
    shutil.rmtree(tmp, ignore_errors=True)
    for d in ("py", "rs"):
        (tmp / d / "covers").mkdir(parents=True)
    db = lib.connect(tmp / "py/library.db")
    fill(db)
    db.execute("PRAGMA wal_checkpoint(TRUNCATE)")
    shutil.copyfile(tmp / "py/library.db", tmp / "rs/library.db")
    t = time.perf_counter()
    lib.rebuild(db, [])
    print(f"Python 重建索引 {time.perf_counter() - t:.2f} 秒")
    out = subprocess.run([tool, "rebuild", str(tmp / "rs")], capture_output=True, encoding="utf-8")
    print("Rust", out.stdout.strip(), out.stderr)
    print(subprocess.run([tool, "compare", str(tmp / "py"), str(tmp / "rs")], capture_output=True, encoding="utf-8").stdout[-400:])
    top = lib.people(db)[0]["id"]
    with closing(lib.connect(tmp / "rs/library.db")) as own:
        lists(own)
        name = own.execute("SELECT p.name FROM credits c JOIN people p ON p.id=c.person_id WHERE c.role='composer' LIMIT 1").fetchone()[0]
    p = subprocess.Popen([tool, "serve", "--data", str(tmp / "rs"), "--port", "0", "--null-audio", "--offline"], stdout=subprocess.PIPE, encoding="utf-8")
    try:
        base = p.stdout.readline().strip()
        smart(base, name, lib.people(db)[0]["name"])
        for name, path, fn in (("專輯清單", "api/albums", lambda: lib.albums(db)), ("人物清單", "api/people", lambda: lib.people(db)),
                               ("人物頁", f"api/people/{top}", lambda: lib.person(db, top)), ("搜尋", "api/search?q=1", lambda: lib.search(db, "1")),
                               ("曲目", "api/tracks?offset=40000", lambda: lib.tracks(db, "all", 200, 40000)), ("演唱者", "api/people?role=artist", lambda: lib.people(db, "artist"))):
            a, b = [], []
            for _ in range(5):
                t = time.perf_counter(); fn(); a.append(time.perf_counter() - t)
                t = time.perf_counter(); urllib.request.urlopen(base + path).read(); b.append(time.perf_counter() - t)
            print(f"{name}　Python {min(a) * 1000:.0f} ms　Rust {min(b) * 1000:.0f} ms（含 HTTP）")
    finally:
        p.kill()


if __name__ == "__main__":
    main(sys.argv[1], Path(sys.argv[2]))
