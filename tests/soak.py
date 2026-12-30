"""長時間實測：不出聲地連續播放，途中混合換歌、跳轉、電台、搜尋、手機連線與斷線、重新掃描，判斷資源是否持續增加、播放是否中斷。

用法：python tests/soak.py <rondo-tool> [--minutes 180] [--every 10] [--out 資料夾]
要測哪個版本就給哪個版本的 rondo-tool。只用自製音檔，不連外部網站。需要 ffmpeg、mpv、aiohttp、psutil。
結果：0 沒有發現問題，1 有問題，2 時間太短無法判斷。每次記錄存在 <資料夾>/samples.csv。
"""
import argparse
import asyncio
import concurrent.futures
import csv
import json
import os
import random
import statistics
import struct
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import aiohttp
import psutil

# 名稱、最少要增加多少才算
WATCH = {"memory": ("記憶體 MB", 8), "handles": ("檔案／控制代碼", 40), "threads": ("執行緒", 6),
         "mpv_memory": ("mpv 記憶體 MB", 15), "mpv_handles": ("mpv 檔案／控制代碼", 40), "mpv_threads": ("mpv 執行緒", 6)}
STALL = 10  # 位置幾秒沒有前進算中斷；重新開輸出與載入本來就要一點時間


def growth(values, least):
    """去掉剛開始的五分之一，分成 8 段取中位數。整體有增加、多數時候往上、後半段仍在增加，三者都成立才算；資料不夠回 None。"""
    x = values[len(values) // 5:]
    if len(x) < 16:
        return None
    m = [statistics.median(x[i * len(x) // 8:(i + 1) * len(x) // 8]) for i in range(8)]
    up = sum((b > a) - (b < a) for i, a in enumerate(m) for b in m[i + 1:])
    need = max(least, m[0] * 0.1)
    return m[0], m[-1], m[-1] - m[0] > need and up >= 20 and m[-1] - m[4] > need / 4


# ---------- 自製音樂 ----------

def wav(path, seconds, rate=8000):
    n = int(seconds * rate) * 2
    path.write_bytes(b"RIFF" + struct.pack("<I", 36 + n) + b"WAVEfmt " + struct.pack("<IHHIIHH", 16, 1, 1, rate, rate * 2, 2, 16) + b"data" + struct.pack("<I", n) + bytes(n))


def make_music(root, tagged, plain):
    r = random.Random(1)
    singers, writers = [f"歌手{i}" for i in range(40)], [f"作家{i}" for i in range(15)]
    jobs = []
    for i in range(tagged):
        a = i // 10
        d = root / f"專輯 {a:03}"
        d.mkdir(parents=True, exist_ok=True)
        tags = {"title": f"曲 {i}", "album": f"專輯 {a}", "artist": r.choice(singers), "album_artist": singers[a % 40], "composer": r.choice(writers), "date": 1990 + a % 30, "track": i % 10 + 1}
        cmd = ["ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i", f"sine=f={200 + i % 50 * 20}:d={r.choice([2, 3, 5, 8, 20, 60])}", "-ar", str(r.choice([44100, 44100, 48000, 96000]) if i % 3 == 0 else 44100)]
        jobs.append(cmd + [x for k, v in tags.items() for x in ("-metadata", f"{k}={v}")] + [str(d / f"{i:04}.{('flac', 'mp3', 'ogg')[i % 3]}")])
    with concurrent.futures.ThreadPoolExecutor(4) as ex:
        list(ex.map(lambda c: subprocess.run(c, check=True, stdin=subprocess.DEVNULL), jobs))
    for i in range(plain):
        d = root / f"資料夾 {i // 20:03}"
        d.mkdir(exist_ok=True)
        wav(d / f"{i:05}.wav", 1.5)


# ---------- 量測 ----------

class Meter:
    """Rondo（含它啟動的其他程序）與 mpv 分開算。"""
    def __init__(self, pid):
        self.root, self.seen, self.cpu, self.at = psutil.Process(pid), {}, {}, time.monotonic()

    def read(self):
        out, used, now = {}, {}, time.monotonic()
        for p in [self.root, *self.root.children(recursive=True)]:
            try:
                p = self.seen.setdefault(p.pid, p)
                pre = "mpv_" if p.name().lower().startswith("mpv") else ""
                # 私用記憶體：不受系統把閒置的部分換出去、或共用的檔案快取影響
                m = p.memory_info().private if psutil.WINDOWS else p.memory_full_info().uss
                for k, v in (("memory", m / 1048576), ("handles", p.num_handles() if psutil.WINDOWS else p.num_fds()), ("threads", p.num_threads())):
                    out[pre + k] = round(out.get(pre + k, 0) + v, 2)
                t = p.cpu_times()
                used[pre + "cpu"] = used.get(pre + "cpu", 0) + t.user + t.system
            except psutil.NoSuchProcess:
                if p.pid == self.root.pid:
                    raise
        for k, v in used.items():
            if k in self.cpu:
                out[k] = round(max(0, v - self.cpu[k]) / (now - self.at) * 100, 1)
        self.cpu, self.at = used, now
        return out


class Soak:
    def __init__(self, http, base, root, seconds):
        self.http, self.base, self.root, self.end = http, base, root, time.monotonic() + seconds
        self.r, self.n = random.Random(2), dict.fromkeys(("actions", "songs", "seeks", "radios", "searches", "phones", "scans", "stalls", "lost", "failed", "errors"), 0)
        self.state, self.pos, self.moved, self.stalled, self.notes = {}, None, time.monotonic(), False, []

    def left(self):
        return self.end - time.monotonic()

    def note(self, what, text):
        self.n[what] += 1
        if len(self.notes) < 40:
            self.notes.append(f"{time.strftime('%H:%M:%S')} {what}：{text}")

    async def call(self, path, body=None, base=None, http=None, ok=(200,)):
        try:
            async with (http or self.http).request("GET" if body is None else "POST", (base or self.base) + path, json=body, timeout=aiohttp.ClientTimeout(total=20)) as r:
                data = await r.read()
                if r.status not in ok:
                    self.note("failed", f"{path} {r.status} {data[:200].decode('utf-8', 'replace')}")
                return json.loads(data) if r.status == 200 and "json" in r.content_type else None
        except (aiohttp.ClientError, TimeoutError, OSError) as e:
            if self.left() > 0:
                self.note("failed", f"{path} {type(e).__name__}")

    async def listen(self):
        """電腦的介面：一直連著，看播放有沒有前進。"""
        while self.left() > 0:
            try:
                async with self.http.ws_connect(self.base + "/ws") as ws:
                    async for m in ws:
                        m = json.loads(m.data)
                        s = m.get("state", {})
                        if m["type"] == "state":
                            if s.get("index") != self.state.get("index"):
                                self.n["songs"] += 1
                            if s.get("error") and s["error"] != self.state.get("error"):
                                self.note("errors", s["error"])
                            self.state = s
                        now = (self.state.get("index"), (self.state.get("track") or {}).get("id"), m.get("pos", s.get("pos")))
                        if m["type"] in ("state", "pos") and now != self.pos:
                            self.pos, self.moved, self.stalled = now, time.monotonic(), False
            except (aiohttp.ClientError, OSError):
                pass
            if self.left() > 0:
                self.note("lost", "即時更新的連線中斷")
                await asyncio.sleep(1)

    async def watch(self):
        while self.left() > 0:
            await asyncio.sleep(1)
            if not self.stalled and time.monotonic() - self.moved > STALL:
                self.stalled = True
                self.note("stalls", json.dumps({k: self.state.get(k) for k in ("index", "count", "idle", "playing", "error")}))
                await self.call("/api/do/play", {"kind": "all", "shuffle": True})

    async def control(self):
        ids = await self.call("/api/ids?kind=all")
        people = [p["id"] for p in await self.call("/api/people")]
        albums = [a["id"] for a in await self.call("/api/albums")]
        await self.call("/api/do/auto", {"on": True})
        await self.call("/api/do/play", {"kind": "all", "shuffle": True})
        r = self.r

        async def act(name, **body):
            await self.call("/api/do/" + name, body)

        async def seek():
            self.n["seeks"] += 1
            await act("seek", to=r.random() * float(self.state.get("dur") or 1) * 0.8)

        async def radio():
            self.n["radios"] += 1
            await act("radio", **r.choice([{"track": r.choice(ids)}, {"album": r.choice(albums)}, {"person": r.choice(people)}]))

        async def look():
            self.n["searches"] += 1
            await self.call("/api/search?q=" + r.choice(["曲", "歌手1", "專輯", "沒有", str(r.randrange(500))]))
            await self.call(r.choice(["/api/home", "/api/browse/albums", "/api/browse/people", f"/api/people/{r.choice(people)}", f"/api/albums/{r.choice(albums)}", "/api/tracks?kind=recent"]), ok=(200, 404))

        async def pause():
            if self.state.get("playing"):
                await act("toggle")
                await asyncio.sleep(1)
                # 這一秒內手機按了下一首就已經在播，再按會變成一直暫停
                if not self.state.get("playing"):
                    await act("toggle")

        async def like():
            await act("like", id=r.choice(ids), on=r.random() < .5)

        todo = [(8, lambda: act("next")), (2, lambda: act("prev")), (6, seek), (2, radio), (8, look), (1, pause), (2, like), (1, lambda: act("volume", to=r.randrange(20, 100))),
                (2, lambda: act("goto", index=r.randrange(max(1, int(self.state.get("count") or 1))))), (1, lambda: act("shuffle")), (1, lambda: act("add", ids=r.sample(ids, 5), next=True)),
                (1, lambda: act("play", kind="all", shuffle=True)), (1, lambda: act("play", album=r.choice(albums)))]
        while self.left() > 0:
            await r.choices([f for _, f in todo], [w for w, _ in todo])[0]()
            self.n["actions"] += 1
            # 有時連按，有時讓它自己播一陣子
            await asyncio.sleep(r.choice([0.05, 0.3, 1, 2, 4, 8]))

    async def phones(self):
        """手機反覆配對、連線、操作、斷線、撤銷。"""
        remote = await self.call("/api/remote", {"on": True})
        while self.left() > 0:
            invite = await self.call("/api/remote/invite", {})
            if invite:
                # Host 要等於實際連到的位址；本機位址也算
                base = f"http://127.0.0.1:{remote['port']}"
                async with aiohttp.ClientSession(cookie_jar=aiohttp.CookieJar(unsafe=True)) as http:
                    await self.call("/pair", {"code": invite["code"]}, base, http)
                    try:
                        async with http.ws_connect(base + "/ws") as ws:
                            await ws.receive(timeout=10)
                            for path in ("/", "/api/home", "/api/queue", "/api/search?q=1", "/api/browse/albums"):
                                await self.call(path, base=base, http=http)
                            await self.call("/api/do/next", {}, base, http)
                            await asyncio.sleep(self.r.random() * 5)
                            if self.r.random() < .5:  # 沒有道別就斷線
                                ws._response.connection.transport.abort()
                        self.n["phones"] += 1
                    except (aiohttp.ClientError, TimeoutError, OSError, AttributeError) as e:
                        self.note("failed", f"手機 {type(e).__name__}")
                for p in (await self.call("/api/remote") or {}).get("phones", []):
                    await self.call("/api/remote/revoke", {"id": p["id"]})
            if self.r.random() < .1:
                await self.call("/api/remote", {"on": False})
                remote = await self.call("/api/remote", {"on": True}) or remote
            await asyncio.sleep(min(10, max(0, self.left())))

    async def scans(self):
        files = sorted(self.root.rglob("*.wav"))
        while self.left() > 0:
            await asyncio.sleep(min(45, max(0, self.left())))
            # 有些檔案換了時間要重讀，有些新增，有些消失
            for f in self.r.sample(files, 40):
                if f.exists():
                    os.utime(f)
            extra = self.root / "新的.wav"
            extra.unlink() if extra.exists() else wav(extra, 1.5)
            await self.call("/api/scan", {})
            self.n["scans"] += 1

    async def sample(self, meter, every, out):
        rows, start = [], time.monotonic()
        with open(out, "w", newline="", encoding="utf-8") as f:
            w = None
            while self.left() > 0:
                row = {"seconds": round(time.monotonic() - start, 1), **dict.fromkeys(("cpu", "mpv_cpu")), **meter.read()}
                for k, path in (("queue_ms", "/api/queue"), ("search_ms", "/api/search?q=1")):
                    t = time.perf_counter()
                    await self.call(path)
                    row[k] = round((time.perf_counter() - t) * 1000, 1)
                row.update(self.n)
                w = w or csv.DictWriter(f, [*row, *(k for k in WATCH if k not in row)])
                if not rows:
                    w.writeheader()
                w.writerow(row)
                f.flush()
                rows.append(row)
                await asyncio.sleep(min(every, max(0, self.left())))
        return rows


async def drive(p, base, root, seconds, every, out):
    async with aiohttp.ClientSession() as http:
        s = Soak(http, base, root, seconds)
        await s.call("/api/folders", {"folders": [str(root)]})
        while (await s.call("/api/settings"))["tracks"] == 0:
            await asyncio.sleep(0.5)
        work = [asyncio.create_task(x) for x in (s.listen(), s.watch(), s.control(), s.phones(), s.scans())]
        try:
            rows = await s.sample(Meter(p.pid), every, out / "samples.csv")
        finally:
            for t in work:
                t.cancel()
            got = await asyncio.gather(*work, return_exceptions=True)
        for e in got:
            if isinstance(e, Exception) and not isinstance(e, asyncio.CancelledError):
                raise e
        return s, rows


def report(s, rows):
    bad, sure = bool(s.n["stalls"] or s.n["lost"] or s.n["failed"] or s.n["errors"]), False
    print(f"記錄 {len(rows)} 次，共 {rows[-1]['seconds'] / 60:.0f} 分鐘")
    for k, (name, least) in WATCH.items():
        g = growth([r[k] for r in rows if k in r], least)
        if g is None:
            print(f"{name}：資料不夠，無法判斷")
            continue
        sure = sure or k == "memory"
        bad = bad or g[2]
        print(f"{name}：{g[0]:.0f} → {g[1]:.0f}　{'持續增加' if g[2] else '沒有持續增加'}（最高 {max(r[k] for r in rows if k in r):.0f}）")
    for k, name in (("queue_ms", "佇列"), ("search_ms", "搜尋")):
        x, half = sorted(r[k] for r in rows), len(rows) // 2
        print(f"{name}回應：p50 {x[len(x) // 2]} 毫秒，p95 {x[int(len(x) * .95)]} 毫秒，最慢 {x[-1]}；前半中位數 {statistics.median(r[k] for r in rows[:half or 1])}，後半 {statistics.median(r[k] for r in rows[half:])}")
    for k, name in (("cpu", "Rondo"), ("mpv_cpu", "mpv")):
        x = [r[k] for r in rows if r[k] is not None]
        print(f"{name} CPU：平均 {statistics.mean(x or [0]):.1f}%")
    print("　".join(f"{k} {v}" for k, v in s.n.items()))
    print("\n".join(s.notes))
    print("結論：" + ("有問題" if bad else "沒有發現問題" if sure else "時間太短，無法判斷"))
    return 1 if bad else 0 if sure else 2


def main(argv=None):
    a = argparse.ArgumentParser()
    a.add_argument("tool", type=Path)
    a.add_argument("--minutes", type=float, default=180)
    a.add_argument("--every", type=float, default=10)
    a.add_argument("--tracks", type=int, default=3000)
    a.add_argument("--out", type=Path, default=None)
    a = a.parse_args(argv)
    sys.stdout.reconfigure(encoding="utf-8")
    out = a.out or Path(tempfile.mkdtemp(prefix="rondo-soak-"))
    out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="rondo-soak-", ignore_cleanup_errors=True) as tmp:
        root, data = Path(tmp).resolve() / "音樂", Path(tmp).resolve() / "資料"
        root.mkdir(), data.mkdir()
        make_music(root, a.tracks // 8, a.tracks - a.tracks // 8)
        cmd = [sys.executable, str(a.tool)] if a.tool.suffix == ".py" else [str(a.tool.resolve())]
        with open(out / "rondo.log", "wb") as log:
            p = subprocess.Popen([*cmd, "serve", "--data", str(data), "--port", "0", "--null-audio", "--offline"], stdout=subprocess.PIPE, stderr=log, text=True)
            try:
                base = p.stdout.readline().strip().rstrip("/")
                if not base:
                    raise SystemExit((out / "rondo.log").read_text("utf-8", "replace"))
                try:
                    s, rows = asyncio.run(drive(p, base, root, a.minutes * 60, a.every, out))
                except psutil.NoSuchProcess:
                    print(f"Rondo 在量測途中結束了，記錄在 {out}")
                    return 1
            finally:
                # 包裝過的程式要連裡面的一起結束
                for x in [*psutil.Process(p.pid).children(recursive=True), p] if psutil.pid_exists(p.pid) else []:
                    x.kill()
        print(f"記錄在 {out}")
        return report(s, rows)


if __name__ == "__main__":
    sys.exit(main())
