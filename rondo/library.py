"""音樂庫：掃描資料夾、建立專輯與人物索引、查詢。

files 存每個檔案的原始 tag；albums / tracks / people / credits 全由 files 推導，
所以改進人名解析後只要重建索引，不必重讀音檔。
"""
import json
import os
import re
import sqlite3
import time
import unicodedata
from collections import Counter, defaultdict
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

from . import names, tags

SCHEMA = """
CREATE TABLE IF NOT EXISTS files(id INTEGER PRIMARY KEY, path TEXT UNIQUE, mtime REAL, size INT, tags TEXT, added REAL);
CREATE TABLE IF NOT EXISTS albums(id INTEGER PRIMARY KEY, key TEXT UNIQUE, title TEXT, artist TEXT, year INT, label TEXT,
  catalog TEXT, folder TEXT, cover TEXT, cover_sig TEXT, added REAL, n INT DEFAULT 0, dur REAL, norm TEXT);
CREATE TABLE IF NOT EXISTS tracks(id INTEGER PRIMARY KEY, album_id INT, title TEXT, artist TEXT, disc INT, no INT, dur REAL,
  rate INT, bits INT, ext TEXT, path TEXT, added REAL, norm TEXT);
CREATE TABLE IF NOT EXISTS people(id INTEGER PRIMARY KEY, key TEXT UNIQUE, name TEXT, is_char INT DEFAULT 0, n INT DEFAULT 0, norm TEXT);
CREATE TABLE IF NOT EXISTS credits(track_id INT, person_id INT, role TEXT, char_id INT, pos INT);
CREATE TABLE IF NOT EXISTS album_artists(album_id INT, person_id INT, char_id INT, pos INT);
CREATE INDEX IF NOT EXISTS t_album ON tracks(album_id);
CREATE INDEX IF NOT EXISTS c_track ON credits(track_id);
CREATE INDEX IF NOT EXISTS c_person ON credits(person_id, role);
CREATE INDEX IF NOT EXISTS c_char ON credits(char_id);
CREATE INDEX IF NOT EXISTS aa_album ON album_artists(album_id);
CREATE INDEX IF NOT EXISTS aa_person ON album_artists(person_id);
CREATE TABLE IF NOT EXISTS likes(path TEXT PRIMARY KEY, at REAL);
CREATE TABLE IF NOT EXISTS plays(path TEXT, at REAL);
CREATE INDEX IF NOT EXISTS p_path ON plays(path);
CREATE TABLE IF NOT EXISTS kv(k TEXT PRIMARY KEY, v TEXT);
"""
ROLES = ("artist", "composer", "lyricist", "arranger")
_DISC_DIR = re.compile(r"^(?:disc|disk|cd)[\s._-]*(\d{1,4})\b", re.I)
_DISC_TAIL = re.compile(r"[\s\[(（_-]*(?:disc|disk|cd)[\s._-]*\d{1,2}\s*[\])）]?\s*$", re.I)


def norm(s: str) -> str:
    return re.sub(r"\s+", "", unicodedata.normalize("NFKC", s or "")).casefold()


def connect(path) -> sqlite3.Connection:
    db = sqlite3.connect(path, timeout=30)
    db.row_factory = sqlite3.Row
    db.execute("PRAGMA journal_mode=WAL")
    db.execute("PRAGMA synchronous=NORMAL")
    db.executescript(SCHEMA)
    return db


def kv_get(db, k, default=None):
    r = db.execute("SELECT v FROM kv WHERE k=?", (k,)).fetchone()
    return json.loads(r[0]) if r else default


def kv_set(db, k, v):
    db.execute("INSERT INTO kv VALUES(?,?) ON CONFLICT(k) DO UPDATE SET v=excluded.v", (k, json.dumps(v, ensure_ascii=False)))
    db.commit()


# ---------- 掃描 ----------

def _walk(root):
    stack = [root]
    while stack:
        try:
            for e in os.scandir(stack.pop()):
                if e.is_dir(follow_symlinks=False):
                    stack.append(e.path)
                elif os.path.splitext(e.name)[1].lower() in tags.EXTS:
                    st = e.stat()
                    yield os.path.normpath(e.path), st.st_mtime, st.st_size
        except OSError:
            continue


def scan(db_path, cache, roots, progress=lambda stage, done, total: None, workers=None):
    db = connect(db_path)
    try:
        workers = workers or max(2, min(8, (os.cpu_count() or 4) // 2))
        progress("list", 0, 0)
        known = {r["path"]: (r["mtime"], r["size"]) for r in db.execute("SELECT path,mtime,size FROM files")}
        live = [os.path.normpath(r) for r in roots if os.path.isdir(r)]
        found, todo = set(), []
        for root in live:
            for path, mt, size in _walk(root):
                if path in found:
                    continue
                found.add(path)
                if known.get(path) != (mt, size):
                    todo.append((path, mt, size))
        # 讀不到的磁碟不算「檔案被刪」；從清單移除的資料夾才清掉
        offline = tuple(os.path.normpath(r).rstrip(os.sep) + os.sep for r in roots if not os.path.isdir(r))
        gone = [p for p in known if p not in found and not (offline and p.startswith(offline))]
        db.executemany("DELETE FROM files WHERE path=?", [(p,) for p in gone])
        meta, now, done, errors = {p: (m, s) for p, m, s in todo}, time.time(), 0, 0
        chunks = [[x[0] for x in todo[i:i + 40]] for i in range(0, len(todo), 40)]
        progress("tags", 0, len(todo))
        with ProcessPoolExecutor(workers) as ex:
            for res in ex.map(tags.read_many, chunks):
                for p, t in res:
                    errors += not t["ok"]
                    db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,?,?,?,?) ON CONFLICT(path) DO UPDATE "
                               "SET mtime=excluded.mtime,size=excluded.size,tags=excluded.tags",
                               (p, *meta[p], json.dumps(t, ensure_ascii=False), now))
                done += len(res)
                db.commit()
                progress("tags", done, len(todo))
            progress("index", 0, 0)
            rebuild(db, live + [r for r in roots if r not in live])
            covers(db, cache, ex, progress)
        return {"added": len(todo), "removed": len(gone), "errors": errors, "total": len(found)}
    finally:
        db.close()


def rebuild(db, roots):
    roots = [os.path.normpath(r) for r in roots]
    groups, info = defaultdict(list), {}
    for r in db.execute("SELECT id,path,tags,added FROM files"):
        t, p = tags.sane(json.loads(r["tags"])), Path(r["path"])
        folder, disc = p.parent, t.get("disc")
        m = _DISC_DIR.match(folder.name)
        if m and str(folder) not in roots:
            disc, folder = int(m[1]), folder.parent
        album = t.get("album") or folder.name
        base = _DISC_TAIL.sub("", album) or album
        groups[f"{folder}|{norm(base)}".lower()].append((r["id"], r["path"], t, disc or 1, r["added"]))
        info[f"{folder}|{norm(base)}".lower()] = (str(folder), base)

    db.commit()
    db.execute("BEGIN")
    for t in ("tracks", "credits", "album_artists"):
        db.execute(f"DELETE FROM {t}")
    db.execute("UPDATE albums SET n=0")
    db.execute("UPDATE people SET n=0,is_char=0")
    ids = {r["key"]: r["id"] for r in db.execute("SELECT id,key FROM people")}
    spell, chars = defaultdict(Counter), set()

    def person(name):
        k = names.key(name)
        if k not in ids:
            ids[k] = db.execute("INSERT INTO people(key,name) VALUES(?,?)", (k, name)).lastrowid
        spell[ids[k]][name] += 1
        return ids[k]

    def link(c):
        ch = person(c.character) if c.character else None
        if ch:
            chars.add(ch)
        return person(c.name), ch

    for key, items in groups.items():
        folder, title = info[key]
        aa = Counter(" , ".join(t["albumartist"]) for *_, t, _, _ in items if t.get("albumartist"))
        artists = Counter(" , ".join(t["artist"]) for *_, t, _, _ in items if t.get("artist"))
        text = aa.most_common(1)[0][0] if aa else ""
        who = names.parse(text, True)
        if not who and artists:
            top, n = artists.most_common(1)[0]
            if n >= len(items) * 0.6:
                text, who = top, names.parse(top, True)
        first = lambda k: next((t[k] for *_, t, _, _ in items if t.get(k)), None)
        years = [t["year"] for *_, t, _, _ in items if t.get("year")]
        shown = text.replace(" , ", ", ") if who else "Various Artists"
        db.execute("INSERT INTO albums(key,title) VALUES(?,?) ON CONFLICT(key) DO NOTHING", (key, title))
        aid = db.execute("SELECT id FROM albums WHERE key=?", (key,)).fetchone()[0]
        db.execute("UPDATE albums SET title=?,artist=?,year=?,label=?,catalog=?,folder=?,added=?,n=?,dur=?,norm=? WHERE id=?",
                   (title, shown, Counter(years).most_common(1)[0][0] if years else None, first("label"), first("catalog"),
                    folder, min(i[4] for i in items), len(items), sum(i[2].get("dur") or 0 for i in items),
                    norm(title + " " + shown), aid))
        for pos, c in enumerate(who):
            db.execute("INSERT INTO album_artists VALUES(?,?,?,?)", (aid, *link(c), pos))
        for fid, path, t, disc, added in items:
            db.execute("INSERT INTO tracks VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)",
                       (fid, aid, t["title"], ", ".join(t.get("artist", [])), disc, t.get("track"), t.get("dur"), t.get("rate"),
                        t.get("bits"), Path(path).suffix[1:].lower(), path, added,
                        norm(t["title"] + " " + " ".join(t.get("artist", [])))))
            pos = 0
            for role in ROLES:
                for c in names.parse(t.get(role, []), role == "artist"):
                    pid, ch = link(c)
                    db.execute("INSERT INTO credits VALUES(?,?,?,?,?)", (fid, pid, role, ch, pos))
                    pos += 1
    for pid, c in spell.items():
        name = c.most_common(1)[0][0]
        db.execute("UPDATE people SET name=?,is_char=?,norm=? WHERE id=?", (name, pid in chars, norm(name), pid))
    db.execute("""UPDATE people SET n=c.n FROM (SELECT pid, COUNT(DISTINCT track_id) n FROM
        (SELECT person_id pid,track_id FROM credits UNION ALL SELECT char_id,track_id FROM credits WHERE char_id IS NOT NULL)
        GROUP BY pid) c WHERE people.id=c.pid""")
    db.commit()


def covers(db, cache, ex, progress):
    jobs, sigs = [], {}
    paths = defaultdict(list)
    for r in db.execute("SELECT album_id,path FROM tracks ORDER BY disc,no"):
        if len(paths[r["album_id"]]) < 3:
            paths[r["album_id"]].append(r["path"])
    mt = {r["path"]: r["mtime"] for r in db.execute("SELECT path,mtime FROM files")}
    for a in db.execute("SELECT id,folder,cover_sig FROM albums WHERE n>0"):
        sig = json.dumps([[p, mt[p]] for p in paths[a["id"]]], ensure_ascii=False)
        if sig != a["cover_sig"]:
            sigs[a["id"]] = sig
            jobs.append((a["id"], paths[a["id"]], a["folder"], str(cache)))
    progress("covers", 0, len(jobs))
    for i, (aid, h) in enumerate(ex.map(tags.cover, jobs, chunksize=4), 1):
        db.execute("UPDATE albums SET cover=?,cover_sig=? WHERE id=?", (h, sigs[aid], aid))
        if i % 25 == 0 or i == len(jobs):
            db.commit()
            progress("covers", i, len(jobs))
    db.commit()


# ---------- 查詢 ----------

ALBUM = "a.id,a.title,a.artist,a.year,a.cover,a.n,a.added"
TRACK = ("t.id,t.title,t.artist,t.disc,t.no,t.dur,t.rate,t.bits,t.ext,t.album_id,a.title album,a.cover,"
         "EXISTS(SELECT 1 FROM likes l WHERE l.path=t.path) liked,(SELECT COUNT(*) FROM plays p WHERE p.path=t.path) plays")
FROM = "FROM tracks t JOIN albums a ON a.id=t.album_id"
ORDER = "a.year DESC,a.title,t.disc,t.no,t.title"


def _rows(cur):
    return [dict(r) for r in cur]


def _q(n):
    return ",".join("?" * n)


def with_credits(db, tracks):
    by = {t["id"]: t for t in tracks}
    for t in tracks:
        t["credits"] = []
    ids = list(by)
    for i in range(0, len(ids), 900):
        part = ids[i:i + 900]
        for r in db.execute(f"""SELECT c.track_id,c.role,p.id,p.name,ch.id char_id,ch.name char FROM credits c
                JOIN people p ON p.id=c.person_id LEFT JOIN people ch ON ch.id=c.char_id
                WHERE c.track_id IN ({_q(len(part))}) ORDER BY c.track_id,c.pos""", part):
            d = dict(r)
            by[d.pop("track_id")]["credits"].append(d)
    return tracks


def tracks_by_id(db, ids):
    got = {}
    for i in range(0, len(ids), 900):
        part = ids[i:i + 900]
        got |= {t["id"]: t for t in _rows(db.execute(f"SELECT {TRACK} {FROM} WHERE t.id IN ({_q(len(part))})", part))}
    return with_credits(db, [dict(got[i]) for i in ids if i in got])


def albums(db):
    return _rows(db.execute(f"SELECT {ALBUM} FROM albums a WHERE n>0 ORDER BY a.added DESC,a.title"))


def album(db, aid):
    a = db.execute("SELECT id,title,artist,year,label,catalog,cover,n,dur,folder FROM albums WHERE id=? AND n>0", (aid,)).fetchone()
    if not a:
        return None
    a = dict(a)
    a["artists"] = _rows(db.execute("""SELECT p.id,p.name,ch.id char_id,ch.name char FROM album_artists x JOIN people p ON
        p.id=x.person_id LEFT JOIN people ch ON ch.id=x.char_id WHERE x.album_id=? ORDER BY x.pos""", (aid,)))
    a["tracks"] = with_credits(db, _rows(db.execute(f"SELECT {TRACK} {FROM} WHERE t.album_id=? ORDER BY t.disc,t.no,t.title", (aid,))))
    a["people"] = _rows(db.execute("""SELECT p.id,p.name,c.role,COUNT(DISTINCT c.track_id) n FROM credits c JOIN tracks t ON
        t.id=c.track_id JOIN people p ON p.id=c.person_id WHERE t.album_id=? GROUP BY p.id,c.role ORDER BY n DESC,p.name""", (aid,)))
    return a


def person(db, pid):
    p = db.execute("SELECT id,name,is_char,n FROM people WHERE id=?", (pid,)).fetchone()
    if not p:
        return None
    p = dict(p)
    p["roles"] = {r["role"]: r["n"] for r in db.execute(
        "SELECT role,COUNT(DISTINCT track_id) n FROM credits WHERE person_id=? GROUP BY role", (pid,))}
    p["characters"] = _rows(db.execute("""SELECT ch.id,ch.name,COUNT(DISTINCT c.track_id) n FROM credits c JOIN people ch ON
        ch.id=c.char_id WHERE c.person_id=? GROUP BY ch.id ORDER BY n DESC""", (pid,)))
    p["voices"] = _rows(db.execute("""SELECT p.id,p.name,COUNT(DISTINCT c.track_id) n FROM credits c JOIN people p ON
        p.id=c.person_id WHERE c.char_id=? GROUP BY p.id ORDER BY n DESC""", (pid,)))
    p["albums"] = _rows(db.execute(f"""SELECT {ALBUM} FROM albums a WHERE n>0 AND id IN (SELECT album_id FROM album_artists
        WHERE person_id=? OR char_id=?) ORDER BY year DESC,title""", (pid, pid)))
    p["appears"] = _rows(db.execute(f"""SELECT {ALBUM},COUNT(DISTINCT t.id) hit FROM credits c JOIN tracks t ON t.id=c.track_id
        JOIN albums a ON a.id=t.album_id WHERE (c.person_id=? OR c.char_id=?) AND a.id NOT IN (SELECT album_id FROM album_artists
        WHERE person_id=? OR char_id=?) GROUP BY a.id ORDER BY a.year DESC,a.title""", (pid,) * 4))
    p["with"] = _rows(db.execute("""SELECT p.id,p.name,COUNT(DISTINCT x.track_id) n FROM (SELECT DISTINCT track_id FROM credits
        WHERE person_id=? OR char_id=?) m JOIN credits x ON x.track_id=m.track_id JOIN people p ON p.id=x.person_id
        WHERE p.id<>? GROUP BY p.id ORDER BY n DESC,p.name LIMIT 24""", (pid, pid, pid)))
    return p


def person_tracks(db, pid, role=None, limit=200, offset=0, ids=False):
    cond, args = "(c.person_id=? OR c.char_id=?)", [pid, pid]
    if role in ROLES:
        cond, args = "c.person_id=? AND c.role=?", [pid, role]
    cur = db.execute(f"""SELECT {'t.id' if ids else TRACK} {FROM} WHERE t.id IN (SELECT track_id FROM credits c WHERE {cond})
        ORDER BY {ORDER} LIMIT ? OFFSET ?""", (*args, limit, offset))
    return [r[0] for r in cur] if ids else with_credits(db, _rows(cur))


def people(db, role=None):
    if role == "char":
        return _rows(db.execute("SELECT id,name,n FROM people WHERE n>0 AND is_char=1 ORDER BY n DESC,name"))
    if role in ROLES:
        return _rows(db.execute("""SELECT p.id,p.name,COUNT(DISTINCT c.track_id) n FROM credits c JOIN people p ON p.id=c.person_id
            WHERE c.role=? GROUP BY p.id ORDER BY n DESC,p.name""", (role,)))
    return _rows(db.execute("SELECT id,name,n FROM people WHERE n>0 ORDER BY n DESC,name"))


def tracks(db, kind="all", limit=200, offset=0, ids=False):
    cols = "t.id" if ids else TRACK
    if kind == "liked":
        sql = f"SELECT {cols} {FROM} JOIN likes k ON k.path=t.path ORDER BY k.at DESC"
    elif kind == "recent":
        sql = f"SELECT {cols},k.last {FROM} JOIN (SELECT path,MAX(at) last FROM plays GROUP BY path) k ON k.path=t.path ORDER BY k.last DESC"
    else:
        sql = f"SELECT {cols} {FROM} ORDER BY t.title,t.id"
    cur = db.execute(sql + " LIMIT ? OFFSET ?", (limit, offset))
    return [r[0] for r in cur] if ids else with_credits(db, _rows(cur))


def search(db, q):
    words = [w for w in (norm(x) for x in q.split()) if w]
    if not words:
        return {"people": [], "albums": [], "tracks": []}
    like = [f"%{w.replace(chr(92), chr(92) * 2).replace('%', chr(92) + '%').replace('_', chr(92) + '_')}%" for w in words]
    cond = lambda c: " AND ".join([f"{c} LIKE ? ESCAPE '\\'"] * len(like))
    return {
        "people": _rows(db.execute(f"SELECT id,name,n,is_char FROM people p WHERE n>0 AND {cond('p.norm')} ORDER BY p.norm<>?,n DESC LIMIT 24",
                                   (*like, "".join(words)))),
        "albums": _rows(db.execute(f"SELECT {ALBUM} FROM albums a WHERE n>0 AND {cond('a.norm')} ORDER BY a.year DESC LIMIT 24", like)),
        "tracks": with_credits(db, _rows(db.execute(f"SELECT {TRACK} {FROM} WHERE {cond('t.norm')} ORDER BY plays DESC,t.title LIMIT 60", like))),
    }


def like(db, tid, on):
    r = db.execute("SELECT path FROM tracks WHERE id=?", (tid,)).fetchone()
    if r:
        if on:
            db.execute("INSERT OR IGNORE INTO likes VALUES(?,?)", (r[0], time.time()))
        else:
            db.execute("DELETE FROM likes WHERE path=?", (r[0],))
        db.commit()
