"""變快之後結果要一模一樣：同一份資料給兩個版本，每個清單、搜尋、推薦、專輯與人物頁逐筆比對，一個位元組都不能差。

  python tests/speed_same.py <speed.py 做好的資料夾> <舊的 rondo-tool> <新的 rondo-tool> [--quick]
"""
import argparse
import json
import random
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from contextlib import closing
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from speed import MEI, PAGES, QUERIES, SEI, WORD  # noqa: E402

q = urllib.parse.quote
RULES = [("plays", "ge", 3, "plays"), ("played", "in", 60, "played"), ("played", "out", 30, "added"), ("genre", "is", "Anime", "album"), ("genre", "hasnt", "a", "title"), ("work", "has", "夢", "year"), ("liked", "is", True, "dur"), ("title", "has", "風", "artist"), ("quality", "is", 1, "random")]
# 寫入之後要再比一次的：留著上次回答的，不能是舊的
KEPT = ["/api/home", "/api/browse/albums", "/api/browse/people", "/api/browse/people?role=composer", "/api/ids?kind=all", "/api/ids?kind=all&sort=artist", "/api/ids?kind=all&sort=plays", "/api/ids?kind=liked", "/api/ids?kind=recent", "/api/stats", "/api/browse/yomi", "/api/browse/works", "/api/tidy", "/api/taste"]


def fill(home):
    """每一種條件的智慧清單與各種標籤，以及假音樂庫裡沒有的：多片套裝、不同版本、缺曲號、重複、沒有封面。兩份都放一樣的。"""
    with closing(sqlite3.connect(home / "library.db")) as db, db:
        db.executescript("""UPDATE tracks SET no=NULL WHERE id%97=0; UPDATE tracks SET title='Track 05' WHERE id%101=0; UPDATE albums SET cover=NULL WHERE id%53=0; UPDATE albums SET year=NULL WHERE id%37=0;
            UPDATE tracks SET (title,no,dur)=(SELECT o.title,o.no,o.dur FROM tracks o WHERE o.id=tracks.id-1) WHERE id%89=0; DELETE FROM credits WHERE role='artist' AND track_id%211=0;
            INSERT OR IGNORE INTO lb_disc SELECT id,id-id%60,id%60,id%60+1,'整套 '||(id/60),id-id%60 FROM albums WHERE id%60<3 AND id>=60 AND id-id%60 IN (SELECT id FROM albums);
            INSERT OR IGNORE INTO lb_same SELECT id,id-1 FROM albums WHERE id%60=31; INSERT OR IGNORE INTO lb_same SELECT id,id FROM albums WHERE id%60=30;
            INSERT INTO lb_edit(kind,key,field,value,at) SELECT 'album',key,'genre','"Jazz; Rock"',1 FROM albums WHERE id%41=0; INSERT INTO lb_edit(kind,key,field,value,at) SELECT 'track',path,'genre',CASE WHEN id%2 THEN '""' ELSE '"Live、Jazz"' END,1 FROM tracks WHERE id%307=0;
            INSERT INTO pl_heard(batch,path,n) SELECT 1+id%2,path,id%7+1 FROM files WHERE id%400=0;
            INSERT INTO plays SELECT path,1.7e9 FROM files WHERE id%500=0; INSERT OR IGNORE INTO likes SELECT path,1.6e9 FROM files WHERE id%900=0""")
        for i, (f, op, v, sort) in enumerate(RULES):
            for limit in (None, 100):
                db.execute("INSERT INTO pl_list(name,rule,at,changed) VALUES(?,?,1,1)", (f"智慧 {i} {limit}", json.dumps({"all": True, "rules": [{"f": f, "op": op, "v": v}], "sort": sort, "desc": i % 2 == 0, "limit": limit})))
        tag = db.execute("INSERT INTO pl_tag(name,key,at) VALUES('標','標',1)").lastrowid
        for kind, sql in (("track", "SELECT id FROM pl_song ORDER BY id LIMIT 300"), ("album", "SELECT key FROM albums ORDER BY id LIMIT 40"), ("person", "SELECT key FROM people WHERE n BETWEEN 5 AND 50 ORDER BY id LIMIT 5")):
            db.executemany("INSERT INTO pl_tagged VALUES(?,?,?,'',1)", [(tag, kind, str(x[0])) for x in db.execute(sql).fetchall()])


def asks(db, quick):
    """要比的網址。編號取自資料庫，兩邊的資料是同一份。"""
    r, some = random.Random(9), (lambda l, n: l if len(l) <= n else r.sample(l, n // 10 if quick else n))
    ids = lambda sql: [x[0] for x in db.execute(sql)]
    out = [*PAGES, "/api/daily", "/api/queue", "/api/albums?limit=300", "/api/people?limit=300", "/api/taste", "/api/mute", "/api/tidy", "/api/tidy?skipped=1", "/api/loudness", "/api/tints"]
    out += [f"/api/{k}?sort={s}{d}&limit=300&offset={o}" for k in ("albums", "people") for s in ("", "title", "added", "year", "artist", "plays", "name") for d in ("", "&desc=1") for o in (0, 1000)]
    out += [f"/api/tracks?kind={k}&limit=200&offset={o}" for k in ("all", "liked", "recent", "top", "new") for o in (0, 200, 30_000)]
    out += [f"/api/ids?kind={k}&sort={s}{d}" for k in ("all", "liked", "recent") for s in ("", "title", "artist", "album", "dur", "added", "year", "plays", "played", "no") for d in ("", "&desc=1")]
    out += [f"/api/browse/people?role={x}" for x in ("artist", "composer", "lyricist", "arranger")]
    now = time.time() // 86400 * 86400
    out += [f"/api/stats?from={now - d * 86400}&to={now}" for d in (7, 30, 365)]
    words = [*QUERIES, *(a + b for a in SEI[:20] for b in MEI[:6]), *WORD, *(a + b for a in WORD[:12] for b in WORD[12:20]), "ほし", "ユメ", "yume", "hanazawa kana", "ＬＯＶＥ", "東山奈夫", "花沢香菜", "トラック", "1", "月 面", "「", "%", "_", "'"]
    out += [f"/api/search?q={q(w)}" for w in some(words, 400)] + [f"/api/ids?q={q(w)}&kind=all" for w in words[:40]]
    out += [f"/api/ids?q={q(w)}&kind={k}&sort={s}&desc=1" for w in ("水", "夢 風", "早見 love", "%", "ないものzz") for k in ("all", "liked", "recent") for s in ("", "artist", "plays")]
    out += [f"/api/pl/options?f={f}&q={q(w)}" for f in ("person", "album", "genre", "work", "ext", "tag") for w in ("", "夢", "水")] + [f"/api/tags/{i}" for i in ids("SELECT id FROM pl_tag")] + [f"/api/ids?tag={i}" for i in ids("SELECT id FROM pl_tag")]
    albums, people = ids("SELECT id FROM albums WHERE n>0 ORDER BY id"), ids("SELECT id FROM people ORDER BY n DESC,id")
    for i in some(albums, 6000):
        out.append(f"/api/albums/{i}")
    for i in people[:30 if quick else 600] + some(people[600:], 300):
        out += [f"/api/people/{i}", f"/api/people/{i}/tracks?limit=100", f"/api/ids?person={i}"]
    out += [f"/api/ext/album/{i}" for i in some(albums, 300)] + [f"/api/ext/person/{i}" for i in some(people, 300)]
    out += [f"/api/pl/{i}" for i in ids("SELECT id FROM pl_list")] + [f"/api/ids?list={i}" for i in ids("SELECT id FROM pl_list")]
    tracks = ids("SELECT id FROM tracks ORDER BY id")
    out += [f"/api/rows?ids={','.join(map(str, r.sample(tracks, 200)))}" for _ in range(20)]
    return out


def answers(tool, data, port, urls):
    p = subprocess.Popen([tool, "serve", "--data", str(data), "--port", str(port), "--null-audio", "--offline"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    base, got = f"http://127.0.0.1:{port}", {}
    try:
        for _ in range(2000):
            try:
                urllib.request.urlopen(base + "/api/settings", timeout=5).read()
                break
            except OSError:
                time.sleep(.01)
        # 一打開就要的，和背景都準備好以後要的，都要對
        for u in ("/api/home", "/api/daily", "/api/search?q=" + q("水"), "/api/browse/albums"):
            got["剛開啟 " + u] = fetch(base + u)
        time.sleep(12)
        for u in urls:
            got[u] = fetch(base + u)
        for _ in range(100):
            if b'"done":true' in got["/api/tints"][1]:
                break
            time.sleep(1)
            got["/api/tints"] = fetch(base + "/api/tints")
        works = json.loads(got["/api/browse/works"][1])
        for w in works[:200]:
            got[f"作品 {w['key']}"] = fetch(base + "/api/ids?work=" + q(w["key"]))
            got[f"作品頁 {w['key']}"] = fetch(base + "/api/ext/work/" + q(w["key"], safe=""))
        for what, wait, do in changes(data, base):
            do()
            time.sleep(wait)
            for u in KEPT:
                got[f"{what} {u}"] = fetch(base + u)
        return got
    finally:
        p.terminate()
        p.wait()


def changes(data, base):
    """會讓留著的回答過期的事：名稱、等多久才整理好、怎麼做。"""
    def put(file, sql, *args):
        with closing(sqlite3.connect(data / file, timeout=60)) as db, db:
            db.execute(sql, args)
    with closing(sqlite3.connect(data / "library.db", timeout=60)) as db:
        tracks = [x[0] for x in db.execute("SELECT id FROM tracks ORDER BY id LIMIT 9")]
        people = [x[0] for x in db.execute("SELECT id FROM people WHERE n>0 ORDER BY n DESC,id LIMIT 60")]
        path, album, key = db.execute("SELECT t.path,a.id,a.key FROM tracks t JOIN albums a ON a.id=t.album_id WHERE t.id=?", (tracks[3],)).fetchone()
        who = db.execute("SELECT key FROM people WHERE id=?", (people[0],)).fetchone()[0]
    now = time.time() // 86400 * 86400
    yield "播完", .3, lambda: put("library.db", "INSERT INTO plays VALUES(?,?)", path, now)
    yield "最愛", .3, lambda: fetch(base + "/api/do/like", {"id": tracks[5], "on": False})
    yield "音量", .3, lambda: fetch(base + "/api/do/volume", {"to": 37})
    yield "封面", .3, lambda: put("external.db", "INSERT OR REPLACE INTO x_art VALUES(?,'0123456789abcdef0123')", key)
    yield "照片", .3, lambda: put("external.db", "INSERT OR REPLACE INTO x_item(kind,key,state,data,at) VALUES('wiki',?,'ok','{\"photo\":{\"cover\":\"0123456789abcdef0123\"}}',?)", who, now)
    yield "改專輯", 6, lambda: fetch(base + "/api/edit", {"kind": "album", "ids": [album], "set": {"title": "改過的名稱", "year": 1999, "genre": "Jazz"}})
    yield "改一首", 6, lambda: fetch(base + "/api/edit", {"kind": "track", "ids": [tracks[6]], "set": {"title": "改過的歌", "genre": "Rock; Jazz"}})
    yield "合併人物", 6, lambda: fetch(base + "/api/edit", {"kind": "person", "ids": [people[50]], "set": {"merge": people[40]}})


def fetch(u, body=None):
    try:
        u = u if body is None else urllib.request.Request(u, data=json.dumps(body).encode(), headers={"Content-Type": "application/json"})
        with urllib.request.urlopen(u, timeout=300) as r:
            return r.status, r.read()
    except urllib.error.HTTPError as e:
        return e.code, e.read()


def same(a, b):
    """小數加總的順序本來就不固定，只容許差在小數第六位以後。"""
    if a == b:
        return True
    near = lambda x: round(x, 6) if isinstance(x, float) else {k: near(v) for k, v in x.items()} if isinstance(x, dict) else [near(v) for v in x] if isinstance(x, list) else x
    try:
        return a[0] == b[0] and near(json.loads(a[1])) == near(json.loads(b[1]))
    except (TypeError, ValueError):
        return False


def where(a, b, at=""):
    """第一個不一樣的地方。"""
    if type(a) is not type(b):
        return f"{at}：{a!r} → {b!r}"
    if isinstance(a, dict):
        for k in [*a, *(k for k in b if k not in a)]:
            if a.get(k) != b.get(k):
                return where(a.get(k), b.get(k), f"{at}.{k}")
    if isinstance(a, list):
        for i, (x, y) in enumerate(zip(a, b)):
            if x != y:
                return where(x, y, f"{at}[{i}]")
        return f"{at}：{len(a)} 筆 → {len(b)} 筆"
    return f"{at}：{str(a)[:80]!r} → {str(b)[:80]!r}"


def main():
    a = argparse.ArgumentParser()
    a.add_argument("root", type=Path)
    a.add_argument("old")
    a.add_argument("new")
    a.add_argument("--quick", action="store_true")
    a.add_argument("--port", type=int, default=7890)
    a = a.parse_args()
    with tempfile.TemporaryDirectory(dir=a.root) as d:
        got = []
        for i, tool in enumerate((a.old, a.new)):
            # 縮圖資料夾只讀不改，用連結就好
            home = Path(d) / str(i)
            home.mkdir()
            for f in (a.root / "data").iterdir():
                if f.is_file():
                    shutil.copy2(f, home / f.name)
            (home / "covers").symlink_to(a.root / "data" / "covers")
            # 規則改過的版本第一次整理會整個重建，下面放的特例就不見了；兩邊都先用自己的規則重建，重建的結果也一起比到
            subprocess.run([tool, "rebuild", str(home)], stdout=subprocess.DEVNULL, check=True)
            fill(home)
            if i == 0:
                with closing(sqlite3.connect(home / "library.db")) as db:
                    urls = asks(db, a.quick)
            got.append(answers(tool, home, a.port + i, urls))
    old, new = got
    bad, ok = [u for u in old if not same(old[u], new.get(u))], sum(x[0] == 200 for x in old.values())
    for u in bad[:20]:
        try:
            print("不同", u[:120], where(json.loads(old[u][1]), json.loads(new[u][1])))
        except (KeyError, ValueError):
            print("不同", u[:120], old[u][0], new.get(u, ("沒有",))[0])
    print(f"比了 {len(old)} 項（{ok} 項有內容，{sum(len(x[1]) for x in old.values()) / 1e6:.0f} MB），不同 {len(bad)} 項")
    print("沒有內容的：", sorted({u.split("?")[0] for u in old if old[u][0] != 200}))
    sys.exit(bool(bad))


if __name__ == "__main__":
    main()
