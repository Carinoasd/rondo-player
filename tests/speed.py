"""五萬首的快慢：同一套量法量兩個版本，前後才比得準。只用自製的音檔。

  python tests/speed.py make <資料夾> [--tracks 50000]     做一次就好，約 2 GB
  python tests/speed.py run <資料夾> <rondo-tool>... [--rounds 5] [--only 開啟,搜尋,掃描,頁面,閒置]

給兩個以上的 rondo-tool 時輪流量，取中位數；最後一欄是最後一個和第一個的差別。
「冷」是先清掉系統的檔案快取（只有 Linux 的 root 做得到），像剛開機的時候。不在這裡量畫面，見 speed.mjs。
"""
import argparse
import json
import os
import random
import shutil
import sqlite3
import statistics as st
import subprocess
import tempfile
import time
import urllib.parse
import urllib.request
from concurrent.futures import ProcessPoolExecutor
from contextlib import closing
from pathlib import Path

PORT = 7830
SEI = "東山 花澤 小倉 水樹 佐藤 鈴木 高橋 田中 伊藤 渡辺 早見 悠木 能登 茅野 上坂 種田 雨宮 水瀬 佐倉 内田 沢城 坂本 林原 南條 三森".split()
MEI = "奈央 香菜 唯 奈々 聡美 真礼 彩 美咲 綾音 碧 陽子 梨沙 すみれ 愛衣 天 いのり 沙織 みゆき 真綾 めぐみ 愛乃 鈴子".split()
WORD = "夢 風 星 約束 涙 手紙 夜明け 放課後 列車 月面 喫茶 虹 時計 奇跡 旅人 蒼い 境界線 キミ スター Love Wind Traveler Brand-new Shiny Blue Memory 物語 永遠 桜 雪 海 翼".split()
QUERIES = ["水", "a", "み", "早見", "love", "brand new", "きせき", "ほうかご", "hayami", "東山奈央", "夢と風", "月面喫茶へようこそ", "ないものzz"]
PAGES = ["/api/home", "/api/tracks?limit=200", "/api/ids?kind=all", "/api/browse/albums", "/api/browse/people", "/api/browse/works", "/api/browse/yomi", "/api/pl", "/api/stats"]


# ---------- 做音樂庫 ----------
def album(job):
    root, base, n, count = job
    from mutagen.flac import FLAC, Picture
    from mutagen.id3 import APIC, ID3, TALB, TCOM, TCON, TDRC, TEXT, TIT2, TPE1, TPE2, TPOS, TRCK
    from mutagen.mp4 import MP4, MP4Cover
    from PIL import Image, ImageDraw
    r = random.Random(n)
    name = lambda x: SEI[x % len(SEI)] + MEI[x // len(SEI) % len(MEI)] + ("" if x < 550 else str(x // 550))
    who, words = name(int(r.paretovariate(.6)) % 4000), lambda: "".join(r.sample(WORD, r.choice([1, 2, 2, 3])))
    kind = r.random()
    title = f"TVアニメ「{words()}」オリジナルサウンドトラック" if kind < .12 else f"ゲーム「{words()}」ボーカルコレクション {n}" if kind < .2 else f"{words()} {n}"
    at = Path(root) / f"{who[:1]}" / who / f"{n:05} {title.replace('/', '_')}"
    at.mkdir(parents=True, exist_ok=True)
    img = Image.new("RGB", (800, 800), tuple(r.randrange(256) for _ in range(3)))
    d = ImageDraw.Draw(img)
    for _ in range(60):
        x, y = r.randrange(800), r.randrange(800)
        d.ellipse((x, y, x + r.randrange(20, 300), y + r.randrange(20, 300)), fill=tuple(r.randrange(256) for _ in range(3)))
    img.save(at / "cover.jpg", quality=85)
    art = (at / "cover.jpg").read_bytes()
    inside = r.random() < .7
    if inside:
        (at / "cover.jpg").unlink()
    ext, year, genre = r.choices([".flac", ".mp3", ".m4a"], [7, 2, 1])[0], r.randrange(1980, 2027), r.choice(["Anime", "Game", "J-Pop", "Soundtrack", "Rock"])
    for t in range(count):
        f = at / f"{t + 1:02} {words()}{ext}"
        shutil.copyfile(Path(base) / ("a" + ext), f)
        song, artist = f"{words()} {r.choice(['', '', '(TV size)', '~instrumental~'])}".strip(), who if r.random() < .6 else f"{words()} (CV. {name(r.randrange(4000))})" if r.random() < .5 else f"{who} feat. {name(r.randrange(4000))}"
        made = {k: name(r.randrange(1500) + 300) for k in ("composer", "lyricist", "arranger")}
        if ext == ".flac":
            x = FLAC(f)
            x.update({"title": song, "album": title, "artist": artist, "albumartist": who, "tracknumber": str(t + 1), "discnumber": "1", "date": str(year), "genre": genre, **made})
            if inside:
                p = Picture()
                p.type, p.mime, p.data = 3, "image/jpeg", art
                x.add_picture(p)
            x.save()
        elif ext == ".mp3":
            x = ID3()
            for k, v in ((TIT2, song), (TALB, title), (TPE1, artist), (TPE2, who), (TRCK, str(t + 1)), (TPOS, "1"), (TDRC, str(year)), (TCON, genre), (TCOM, made["composer"]), (TEXT, made["lyricist"])):
                x.add(k(encoding=3, text=v))
            if inside:
                x.add(APIC(encoding=3, mime="image/jpeg", type=3, desc="", data=art))
            x.save(f)
        else:
            x = MP4(f)
            x.update({"\xa9nam": song, "\xa9alb": title, "\xa9ART": artist, "aART": who, "trkn": [(t + 1, count)], "disk": [(1, 1)], "\xa9day": str(year), "\xa9gen": genre, "\xa9wrt": made["composer"]})
            if inside:
                x["covr"] = [MP4Cover(art)]
            x.save()
        # 時間錯開，像不同天放進來的
        when = 1.6e9 + n * 9000 + t
        os.utime(f, (when, when))
    return count


def make(root, tracks):
    base = Path(tempfile.mkdtemp())
    for i, args in enumerate((["a.flac"], ["-c:a", "libmp3lame", "-b:a", "128k", "-id3v2_version", "0", "a.mp3"], ["-c:a", "aac", "a.m4a"])):
        subprocess.run(["ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i", "sine=f=440:d=0.3:r=44100", *args[:-1], str(base / args[-1])], check=True)
    r, jobs, left = random.Random(1), [], tracks
    while left:
        c = min(left, r.choice([1, 1, 2, 4, 8, 10, 12, 12, 14, 16, 24]))
        jobs.append((str(root / "music"), str(base), len(jobs), c))
        left -= c
    with ProcessPoolExecutor() as ex:
        print(sum(ex.map(album, jobs, chunksize=20)), "首", len(jobs), "張")


# ---------- 量 ----------
class App:
    def __init__(self, tool, data, port):
        self.base, self.tool, self.data, self.port = f"http://127.0.0.1:{port}", tool, data, port

    def __enter__(self):
        t = time.perf_counter()
        self.p = subprocess.Popen([self.tool, "serve", "--data", str(self.data), "--port", str(self.port), "--null-audio", "--offline"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        while True:
            try:
                self.get("/")
                break
            except OSError:
                if self.p.poll() is not None:
                    raise SystemExit(f"{self.tool} 打不開")
                time.sleep(.002)
        self.up = (time.perf_counter() - t) * 1000
        return self

    def __exit__(self, *_):
        self.p.terminate()
        self.p.wait()

    def get(self, path, body=None):
        q = urllib.request.Request(self.base + path, data=None if body is None else json.dumps(body).encode(), headers={"Content-Type": "application/json"})
        t = time.perf_counter()
        with urllib.request.urlopen(q, timeout=300) as r:
            self.last = r.read()
        return (time.perf_counter() - t) * 1000

    def proc(self):
        s = dict(x.split(":", 1) for x in Path(f"/proc/{self.p.pid}/status").read_text().splitlines())
        c = Path(f"/proc/{self.p.pid}/stat").read_text().rsplit(")", 1)[1].split()
        return {"rss": int(s["VmRSS"].split()[0]) / 1024, "peak": int(s["VmHWM"].split()[0]) / 1024, "cpu": (int(c[11]) + int(c[12])) / os.sysconf("SC_CLK_TCK")}


def cold():
    os.sync()
    Path("/proc/sys/vm/drop_caches").write_text("3")


def warm(home, tool):
    """前一輪可能剛清過快取；先讀過一次才算一般的情況。"""
    for f in (*home.glob("*.db*"), Path(tool), *Path(os.environ.get("RONDO_MPV", tool)).parent.glob("*")):
        if f.is_file():
            f.read_bytes()
    with App(tool, home, PORT):
        time.sleep(1)


def measure(tool, root, home, only, port):
    out, want = {}, lambda k: not only or k in only
    if want("開啟"):
        # 視窗要 0.3 秒以上才會來要首頁；馬上就要的是最壞的情況
        for name, prep, wait in (("開啟", lambda: warm(home, tool), 0), ("開啟（冷）", cold, 0), ("開啟（冷，視窗 0.3 秒後）", cold, .3)):
            prep()
            with App(tool, home, port) as a:
                time.sleep(max(0, wait - a.up / 1000))
                a.up = max(a.up, wait * 1000)
                out[name + " 畫面可以要資料"] = a.up
                out[name + " 首頁好"] = a.up + a.get("/api/home")
                time.sleep(max(0, 1 - out[name + " 首頁好"] / 1000))
                out[name + " 1 秒後第一次搜尋"] = a.get("/api/search?q=" + urllib.parse.quote("水"))
                time.sleep(1.5)
    if want("搜尋") or want("頁面") or want("閒置"):
        with App(tool, home, port) as a:
            time.sleep(4)
            if want("搜尋"):
                for q in QUERIES:
                    u = "/api/search?q=" + urllib.parse.quote(q)
                    out["搜尋 " + q] = st.median(a.get(u) for _ in range(7))
            if want("頁面"):
                for u in PAGES:
                    out["頁面 " + u] = st.median(a.get(u) for _ in range(7))
                a.get("/api/browse/albums")
                al = [x["id"] for x in json.loads(a.last)]
                a.get("/api/browse/people")
                pe = [x["id"] for x in json.loads(a.last)]
                r = random.Random(3)
                out["頁面 專輯（20 張）"] = st.median(a.get(f"/api/albums/{i}") for i in r.sample(al, 20))
                out["頁面 人物（最多歌的 20 位）"] = st.median(a.get(f"/api/people/{i}") for i in pe[:20])
                out["頁面 封面"] = st.median(a.get("/cover/" + x) for x in covers(home, 20))
            if want("閒置"):
                x = a.proc()
                time.sleep(20)
                y = a.proc()
                out["閒置 20 秒的 CPU 毫秒"], out["記憶體 MB"], out["記憶體最高 MB"] = (y["cpu"] - x["cpu"]) * 1000, y["rss"], y["peak"]
    if want("掃描"):
        scan = lambda d: subprocess.run([tool, "scan", "--data", str(d), str(root / "music")], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
        for name, prep in (("掃描 沒有變動", lambda: None), ("掃描 沒有變動（冷）", cold)):
            prep()
            t = time.perf_counter()
            scan(home)
            out[name] = (time.perf_counter() - t) * 1000
    if only and "第一次" in only:
        for name, prep in (("第一次掃描", lambda: None), ("第一次掃描（冷）", cold)):
            with tempfile.TemporaryDirectory(dir=root) as d:
                prep()
                t = time.perf_counter()
                subprocess.run([tool, "scan", "--data", d, str(root / "music")], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
                out[name] = (time.perf_counter() - t) * 1000
    return out


def fill(home):
    """平常用了一陣子的樣子：聽過的、最愛、播放清單、少播，以及已經查到的線上資料。每次做出來都一樣。"""
    now, r = time.time() // 86400 * 86400, random.Random(5)
    with closing(sqlite3.connect(home / "library.db", timeout=60)) as db, db, closing(sqlite3.connect(home / "external.db", timeout=60)) as x, x:
        paths = [q[0] for q in db.execute("SELECT path FROM files ORDER BY path")]
        often = r.sample(paths, min(6000, len(paths)))
        db.executemany("INSERT INTO plays VALUES(?,?)", sorted(((often[min(len(often) - 1, int(r.expovariate(1 / 900)))], now - r.random() * 6e7) for _ in range(40_000)), key=lambda q: q[1]))
        db.executemany("INSERT OR IGNORE INTO likes VALUES(?,?)", [(q, now - i * 5000) for i, q in enumerate(often[:1500])])
        db.executemany("INSERT OR IGNORE INTO taste VALUES(?,?,?)", [(q, r.choice([-1, 1]), now) for q in often[2000:2060]])
        songs = r.sample(paths, min(12_000, len(paths)))
        db.executemany("""INSERT INTO pl_song(id,path,title,artist,album,disc,no,dur,size,at) SELECT ?,t.path,t.title,t.artist,a.title,t.disc,t.no,t.dur,f.size,1
            FROM tracks t JOIN albums a ON a.id=t.album_id JOIN files f ON f.id=t.id WHERE t.path=?""", list(enumerate(songs, 1)))
        for n in range(60):
            i = db.execute("INSERT INTO pl_list(name,at,changed) VALUES(?,?,?)", (f"清單 {n}", now + n, now + n)).lastrowid
            db.executemany("INSERT INTO pl_item(list,song,pos) VALUES(?,?,?)", [(i, r.randint(1, len(songs)), k) for k in range(5000 if n == 0 else r.randint(10, 300))])
        put = lambda kind, k, ref, data, state="ok": x.execute("INSERT OR REPLACE INTO x_item(kind,key,state,ref,by,data,options,at,due,tries) VALUES(?,?,?,?,'auto',?,'[]',?,?,0)", (kind, k, state, ref, json.dumps(data, ensure_ascii=False), now, now + 1e8))
        rel = lambda t, n: {"type": t, "back": False, "ref": "", "name": n, "ended": False}
        who = db.execute("SELECT name,key FROM people WHERE is_char=0 ORDER BY n DESC,id").fetchall()
        for i, (name, k) in enumerate(who):
            ref = f"00000000-0000-4000-8000-{i:012}"
            if i % 3 == 2:
                put("person", k, "", {}, "none")
                continue
            put("person", k, ref, {"name": name, "type": "Person", "begin": "1990-02-25", "end": None, "area": "東京都", "aliases": [name + "別名", f"Demo Name {i}"], "rels": [rel("collaboration", who[(i + 1) % len(who)][0])] + [rel("voice actor", f"{c}役の少女") for c in WORD[:14]]})
            put("wiki", k, f"Q{i + 1}", {"mbid": ref, "bio": {"text": f"{name}是虛構的歌手，這段文字全部是編的。\n" * 12, "lang": "zh-Hant", "title": name, "url": "https://zh.wikipedia.org/wiki/x"}})
        for i, (k, t) in enumerate(db.execute("SELECT key,title FROM albums WHERE n>0 ORDER BY id").fetchall()):
            if i % 4 == 3:
                put("album", k, "", {}, "none")
                continue
            put("album", k, f"00000000-0000-4000-9000-{i:012}", {"title": t, "first": "2017-06-07", "date": "2017-06-07", "country": "JP", "types": ["Album"], "formats": [["CD", 1]], "edition": True,
                "staff": [{"role": q, "name": r.choice(who)[0], "ref": ""} for q in ("producer", "mix", "mastering", "violin", "electric guitar", "liner notes")]})


def covers(home, n):
    return [x.name for x in sorted((home / "covers").iterdir())[:n]]


def run(root, tools, rounds, only):
    homes, got = [], [{} for _ in tools]
    for i, tool in enumerate(tools):
        # 掃描一次就好，其他版本從同一份複製，編號才會一樣
        home, first = root / f"data-{i}-{Path(tool).name}", root / "data"
        if not (first / "library.db").exists():
            first.mkdir(exist_ok=True)
            subprocess.run([tool, "scan", "--data", str(first), str(root / "music")], stdout=subprocess.DEVNULL, check=True)
            with App(tool, first, PORT):
                time.sleep(5)
            fill(first)
        if not (home / "library.db").exists():
            shutil.copytree(first, home)
        with App(tool, home, PORT):
            time.sleep(12)
        homes.append(home)
    for n in range(rounds):
        for i in sorted(range(len(tools)), reverse=n % 2 == 1):
            for k, v in measure(tools[i], root, homes[i], only, PORT + 1 + i).items():
                got[i].setdefault(k, []).append(v)
    for k in got[0]:
        m = [st.median(g[k]) for g in got]
        print(f"{k:<34}" + "".join(f"{x:>10.1f}" for x in m) + (f"{(m[-1] / m[0] - 1) * 100:>+8.0f}%" if len(m) > 1 and m[0] else "") + "".join(f"   {min(g[k]):.0f}–{max(g[k]):.0f}" for g in got), flush=True)


if __name__ == "__main__":
    a = argparse.ArgumentParser()
    a.add_argument("what", choices=["make", "run"])
    a.add_argument("root", type=Path)
    a.add_argument("tools", nargs="*")
    a.add_argument("--tracks", type=int, default=50000)
    a.add_argument("--rounds", type=int, default=5)
    a.add_argument("--only", default="")
    a = a.parse_args()
    a.root.mkdir(parents=True, exist_ok=True)
    make(a.root, a.tracks) if a.what == "make" else run(a.root.resolve(), [str(Path(t).resolve()) for t in a.tools], a.rounds, set(filter(None, a.only.split(","))))
