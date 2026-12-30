"""換歌多快，播放中與閒置時用了多少處理器與硬碟：同一套量法量兩個版本，前後才比得準。只用自製的音檔。

  python tests/speed_play.py make <speed.py 做好的資料夾> <自己的資料夾>     做一次就好，約 300 MB
  python tests/speed_play.py run <自己的資料夾> <rondo-tool>... [--rounds 5] [--only 換歌,寫入,播放,閒置,背景] [--secs 60]

給兩個以上的 rondo-tool 時輪流量，取中位數；最後一欄是最後一個和第一個的差別。
speed.py 的音檔只有 0.3 秒，所以 `make` 把五萬首的路徑全部換成同樣三個 60 秒音檔（用 --secs 改長度）的硬連結，資料庫跟著改，原來的不動。
換歌：從送出要求算到「回覆」、「畫面」（即時連線送來新的狀態）與「出聲」（mpv 說真的開始播了）。
寫入：每個操作寫進檔案多少、確實寫到硬碟幾次，用 strace 數。閒置要量得久，請用 --secs 300。只有 Linux 能用，需要 aiohttp、ffmpeg、strace。
"""
import argparse
import asyncio
import hashlib
import json
import os
import re
import shutil
import signal
import socket
import sqlite3
import statistics as st
import subprocess
import tempfile
import time
from contextlib import closing
from pathlib import Path

import aiohttp

PORT = 7870
MPV = os.environ.get("RONDO_MPV") or shutil.which("mpv")


# ---------- 做音樂庫 ----------
def make(old, new, secs):
    new.mkdir(parents=True, exist_ok=True)
    songs, data, was = {}, new / "data", str(old / "music") + "/"
    for ext, args in ((".flac", []), (".mp3", ["-b:a", "256k"]), (".m4a", ["-c:a", "aac", "-b:a", "256k"])):
        f = songs[ext] = new / ("song" + ext)
        # 有強弱的雜音加上正弦波，壓縮後的大小像真的歌
        subprocess.run(["ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i", f"anoisesrc=d={secs}:c=pink:r=44100:a=0.3:seed=1", "-f", "lavfi", "-i", f"sine=f=440:d={secs}:r=44100",
                        "-filter_complex", "[0][1]amix,tremolo=f=0.2:d=0.7,aformat=sample_fmts=s16|fltp:channel_layouts=stereo", *args, str(f)], check=True)
    shutil.copytree(old / "data", data, ignore=shutil.ignore_patterns("covers"))
    (data / "covers").symlink_to((old / "data/covers").resolve())
    here = str(new / "music") + "/"
    with closing(sqlite3.connect(data / "library.db")) as db, db:
        for (t,) in db.execute("SELECT name FROM sqlite_master WHERE type='table'").fetchall():
            if any(c[1] == "path" for c in db.execute(f"PRAGMA table_info({t})")):
                db.execute(f"UPDATE {t} SET path=replace(path,?,?)", (was, here))
        for ext, f in songs.items():
            s = f.stat()
            for t in ("files", "yomi"):
                db.execute(f"UPDATE {t} SET mtime=?,size=? WHERE path LIKE ?", (s.st_mtime_ns / 1e9, s.st_size, "%" + ext))
        db.execute("UPDATE tracks SET dur=?", (secs,))
        rows = db.execute("SELECT path,mtime,size FROM files").fetchall()
        # 音量與波形都當作算好了；要量背景工作時才清掉
        db.executemany("INSERT OR REPLACE INTO au_loud(path,mtime,size,lufs,peak,at) VALUES(?,?,?,-14,-1,?)", [(*r, time.time()) for r in rows])
    with closing(sqlite3.connect(data / "waves.db")) as db, db:
        db.executescript("PRAGMA page_size=16384; PRAGMA user_version=1; CREATE TABLE wave(id INTEGER PRIMARY KEY, mtime REAL, size INT, at REAL, data BLOB); CREATE INDEX wave_same ON wave(size,mtime);")
        db.executemany("INSERT INTO wave VALUES(?,?,?,?,?)", [(int.from_bytes(hashlib.sha256(p.encode()).digest()[:8], "little", signed=True), m, s, time.time(), bytes(range(200)) * 4) for p, m, s in rows])
    for p, _, _ in rows:
        Path(p).parent.mkdir(parents=True, exist_ok=True)
        os.link(songs[Path(p).suffix], p)
    print(len(rows), "首")


# ---------- 量 ----------
def cpu(pid):
    """用掉的處理器時間（毫秒），比 /proc/PID/stat 的 10 毫秒一格細。"""
    return time.clock_gettime((~pid << 3) | 2) * 1000


def tasks(pid):
    """每個執行緒的處理器毫秒，以及自己醒來幾次。"""
    out = {}
    for t in Path(f"/proc/{pid}/task").iterdir():
        try:
            s = dict(x.split(":\t", 1) for x in (t / "status").read_text().splitlines())
            out[t.name] = (s["Name"], int((t / "schedstat").read_text().split()[0]) / 1e6, int(s["voluntary_ctxt_switches"]))
        except (OSError, ValueError):
            pass
    return out


class App:
    def __init__(self, tool, data, box, port):
        self.tool, self.data, self.box, self.port, self.base = tool, data, box, port, f"http://127.0.0.1:{port}"
        self.states, self.sounds, self.got, self.phone = [], [], [0, 0], None

    async def __aenter__(self):
        mpv, (self.ear, end) = self.box / "mpv", socket.socketpair()
        # 多接一條線聽 mpv 什麼時候真的出聲；背景解碼也用同一個檔案，那些不必聽
        mpv.write_text(f'#!/bin/bash\n[[ " $* " == *" --idle=yes "* ]] && set -- "--input-ipc-client=fd://{end.fileno()}" "$@"\nexec {MPV} "$@"\n')
        mpv.chmod(0o755)
        self.ear.setblocking(False)
        asyncio.get_running_loop().add_reader(self.ear, self.heard)
        self.p = subprocess.Popen([self.tool, "serve", "--data", str(self.data), "--port", str(self.port), "--null-audio", "--offline"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                  env={**os.environ, "RONDO_MPV": str(mpv)}, pass_fds=[end.fileno()])
        end.close()
        self.http, self.jobs = aiohttp.ClientSession(), []
        while True:
            try:
                await self.call("/")
                break
            except OSError:
                if self.p.poll() is not None:
                    raise SystemExit(f"{self.tool} 打不開")
                await asyncio.sleep(.01)
        while not self.mpv():
            await asyncio.sleep(.05)
        return self

    async def __aexit__(self, *_):
        await self.leave()
        await self.http.close()
        asyncio.get_running_loop().remove_reader(self.ear)
        self.p.terminate()
        self.p.wait()
        self.ear.close()

    def heard(self):
        now = time.perf_counter()
        self.sounds += [now] * self.ear.recv(65536).count(b'"playback-restart"')

    def mpv(self):
        """播放用的那個 mpv。"""
        for x in Path(f"/proc/{self.p.pid}/task/{self.p.pid}/children").read_text().split():
            if b"--idle=yes" in Path(f"/proc/{x}/cmdline").read_bytes():
                return int(x)

    async def call(self, path, body=None, http=None, base=None):
        async with (http or self.http).request("GET" if body is None else "POST", (base or self.base) + path, json=body) as r:
            data = await r.read()
            if r.status != 200:
                raise SystemExit(f"{path} {r.status} {data.decode()}")
            return data

    async def watch(self, phone=False):
        """開一個畫面。"""
        http, base = self.http, self.base
        if phone:
            on = json.loads(await self.call("/api/remote", {"on": True}))
            code = json.loads(await self.call("/api/remote/invite", {}))["code"]
            http, base = aiohttp.ClientSession(cookie_jar=aiohttp.CookieJar(unsafe=True)), f"http://127.0.0.1:{on['port']}"
            await self.call("/pair", {"code": code}, http, base)
            self.phone = http
        ws = await http.ws_connect(base + "/ws")

        async def read():
            async for m in ws:
                now = time.perf_counter()
                self.got = [self.got[0] + 1, self.got[1] + len(m.data)]
                m = json.loads(m.data)
                if m["type"] == "state" and not phone:
                    self.states.append((now, m["state"]))
        self.jobs.append((ws, asyncio.create_task(read())))
        await asyncio.sleep(.5)

    async def leave(self):
        for ws, job in self.jobs:
            await ws.close()
            await job
        self.jobs = []
        if self.phone:
            await self.phone.close()
            for p in json.loads(await self.call("/api/remote"))["phones"]:
                await self.call("/api/remote/revoke", {"id": p["id"]})
            await self.call("/api/remote", {"on": False})
            self.phone = None

    async def act(self, name, body, song):
        """送出一個操作，回傳到回覆、畫面、出聲各幾毫秒。"""
        self.states.clear()
        self.sounds.clear()
        old, t = getattr(self, "last", {}), time.perf_counter()
        await self.call("/api/do/" + name, body)
        out = {"回覆": time.perf_counter() - t}
        fresh = lambda s: s != old and (not song or s["track"] and (s["index"], s["count"]) == song(old, s) or name == "play")
        while not (seen := next((x for x in self.states if fresh(x[1])), None)):
            if time.perf_counter() - t > 5:
                raise SystemExit(f"{name} 的畫面沒有更新")
            await asyncio.sleep(.001)
        out["畫面"] = seen[0] - t
        if song or name == "seek":
            while not self.sounds:
                if time.perf_counter() - t > 5:
                    raise SystemExit(f"{name} 沒有出聲")
                await asyncio.sleep(.001)
            out["出聲"] = self.sounds[0] - t
        await asyncio.sleep(.4)
        self.last = self.states[-1][1]
        return {**{k: v * 1000 for k, v in out.items()}, "畫面更新幾次": len(self.states)}


def steps(album, long):
    """`album` 是一張專輯與裡面的一首。每一步是（名稱、操作、內容、換到哪一首；沒有換歌的是空的）"""
    n = 25_000 if long else 8
    to = lambda d: lambda old, new: (old["index"] + d, new["count"])
    return [("播放", "play", {"kind": "all", "shuffle": True} if long else {"album": album[0]}, lambda old, new: (0, new["count"])), ("下一首", "next", {}, to(1)), ("上一首", "prev", {}, to(-1)),
            ("跳到中間", "goto", {"index": n}, lambda old, new: (n, new["count"])), ("拖動進度", "seek", {"to": 30}, None)] + ([("從一首開始播", "play", {"kind": "all", "start": album[1]}, lambda old, new: None)] if long else [])


async def switching(tool, data, box, album, out, port):
    async with App(tool, data, box, port) as a:
        await a.watch()
        await asyncio.sleep(3)
        for name, long in (("一張專輯", False), ("五萬首", True)):
            got = {}
            for _ in range(5):
                for what, act, body, song in steps(album, long):
                    x = cpu(a.p.pid)
                    for k, v in (await a.act(act, body, song)).items():
                        got.setdefault(f"{name} {what} {k}", []).append(v)
                    got.setdefault(f"{name} {what} 處理器", []).append(cpu(a.p.pid) - x)
            out.update({k: st.median(v) for k, v in got.items()})


async def writing(tool, data, box, album, out, port):
    async with App(tool, data, box, port) as a:
        await a.watch()
        await asyncio.sleep(3)
        log = box / "strace"
        s = subprocess.Popen(["strace", "-f", "-ttt", "-s", "0", "-e", "trace=pwrite64,write,fsync,fdatasync", "-y", "-p", str(a.p.pid), "-o", str(log)], stderr=subprocess.DEVNULL)
        await asyncio.sleep(1)
        marks = []
        for name, long in (("一張專輯", False), ("五萬首", True)):
            track = json.loads(await a.call(f"/api/ids?kind=all"))[5:15]
            more = [("加十首", "add", {"ids": track}, None), ("移動一首", "move", None, None), ("改音量", "volume", {"to": 50}, None), ("改回音量", "volume", {"to": 100}, None), ("暫停", "toggle", {}, None), ("繼續", "toggle", {}, None)]
            for what, act, body, song in steps(album, long) + more:
                if act == "move":
                    s_ = a.last
                    q = json.loads(await a.call("/api/queue"))
                    body = {"index": s_["index"] + 3, "id": q["tracks"][s_["index"] + 3 - q["start"]]["id"], "to": s_["index"] + 1}
                marks.append((time.time(), f"寫入 {name} {what}"))
                await a.act(act, body, song)
                await asyncio.sleep(.5)
        marks.append((time.time(), None))
        s.send_signal(signal.SIGINT)
        s.wait()
        rows = []
        for x in log.read_text().splitlines():
            m = re.match(r"\d+ +([\d.]+) (?:<\.\.\. )?(\w+)(.*)", x)
            if not m or "unfinished" in x:
                continue
            if m[2] == "pwrite64" and (n := re.search(r"= (\d+)$", x)):
                rows.append((float(m[1]), int(n[1]), 0))
            elif "sync" in m[2]:
                rows.append((float(m[1]), 0, 1))
        for (t, name), (end, _) in zip(marks, marks[1:]):
            out[name + " KB"] = sum(r[1] for r in rows if t <= r[0] < end) / 1024
            out[name + " 同步次數"] = sum(r[2] for r in rows if t <= r[0] < end)


async def spend(a, name, secs, out, threads=False):
    """這段時間用掉多少；換算成一分鐘。"""
    child = lambda: sum(map(int, Path(f"/proc/{a.p.pid}/stat").read_text().rsplit(")", 1)[1].split()[13:15])) * 10
    io = lambda: int(re.search(r"\nwrite_bytes: (\d+)", Path(f"/proc/{a.p.pid}/io").read_text())[1])
    done = lambda: a.call("/api/loudness")
    m, first = a.mpv(), json.loads(await done())["done"]
    was, x, t = (cpu(a.p.pid), cpu(m), io(), child(), *a.got), tasks(a.p.pid), time.perf_counter()
    y = tasks(m)
    await asyncio.sleep(secs)
    now, k = (cpu(a.p.pid), cpu(m), io(), child(), *a.got), 60 / (time.perf_counter() - t)
    d = [(n - w) * k for n, w in zip(now, was)]
    out[name + " Rondo 處理器毫秒"], out[name + " mpv 處理器毫秒"], out[name + " 寫入 KB"] = d[0], d[1], d[2] / 1024
    if d[3]:
        out[name + " 背景解碼 處理器毫秒"] = d[3]
    if d[4]:
        out[name + " 即時連線 則數"], out[name + " 即時連線 KB"] = d[4], d[5] / 1024
    wakes = lambda new, old: sum(v[2] - old.get(i, (0, 0, 0))[2] for i, v in new.items()) * k
    end = tasks(a.p.pid)
    out[name + " Rondo 醒來次數"], out[name + " mpv 醒來次數"] = wakes(end, x), wakes(tasks(m), y)
    if threads:
        n = (json.loads(await done())["done"] - first) * k
        out[name + " 量好幾首"], out[name + " 每首 處理器毫秒"] = n, (d[0] + d[3]) / n if n else 0
        for who in ("loudness", "wave"):
            out[f"{name} {who} 執行緒毫秒"] = sum(v[1] - x.get(i, (0, 0, 0))[1] for i, v in end.items() if v[0] == who) * k


async def playing(tool, data, box, album, out, port, secs):
    async with App(tool, data, box, port) as a:
        await asyncio.sleep(3)
        await a.call("/api/do/play", {"kind": "all", "shuffle": True})
        for name, phone in (("播放中 沒有畫面", None), ("播放中 電腦", False), ("播放中 電腦＋手機", True)):
            if phone is not None:
                await a.watch(phone)
            await asyncio.sleep(3)
            await spend(a, name, secs, out)


async def idle(tool, data, box, album, out, port, secs):
    async with App(tool, data, box, port) as a:
        await a.watch()
        await asyncio.sleep(20)
        await spend(a, "閒置 剛開", secs, out)
        await a.call("/api/do/play", {"album": album[0]})
        await asyncio.sleep(3)
        await a.call("/api/do/toggle", {})
        await asyncio.sleep(5)
        await spend(a, "閒置 暫停著", secs, out)


async def behind(tool, data, box, album, out, port, secs):
    """音量平衡打開、整個音樂庫都還沒算過。"""
    with closing(sqlite3.connect(data / "library.db")) as db, db:
        db.execute("DELETE FROM au_loud")
        db.execute("INSERT OR REPLACE INTO kv VALUES('loudness','{\"mode\":\"track\",\"paused\":false}')")
    for f in data.glob("waves.db*"):
        f.unlink()
    async with App(tool, data, box, port) as a:
        await a.watch()
        await asyncio.sleep(5)
        await a.call("/api/do/play", {"kind": "all", "shuffle": True})
        await asyncio.sleep(15)
        await spend(a, "背景 播放中", secs, out, True)
        await a.call("/api/do/toggle", {})
        await asyncio.sleep(10)
        await spend(a, "背景 閒置", secs, out, True)


async def backed_up(tool, root, port):
    """每天一份的備份在開啟半分鐘後做，會蓋過平常的樣子：先有今天的。"""
    keep = root / "data/backups"
    if any(time.time() - f.stat().st_mtime < 80_000 for f in keep.glob("*.rondo-backup")):
        return
    shutil.rmtree(keep, ignore_errors=True)
    with tempfile.TemporaryDirectory(dir=root) as d:
        d = Path(d)
        shutil.copytree(root / "data", d / "data", symlinks=True)
        async with App(tool, d / "data", d, port):
            while not (made := list((d / "data/backups").glob("*.rondo-backup"))):
                await asyncio.sleep(1)
        keep.mkdir()
        for f in made:
            shutil.copy2(f, keep)


async def run(root, tools, rounds, only, secs, port):
    got = [{} for _ in tools]
    with closing(sqlite3.connect(root / "data/library.db")) as db:
        album = db.execute("SELECT album_id,MIN(id) FROM tracks WHERE ext='flac' GROUP BY 1 HAVING COUNT(*)=12 ORDER BY 1 LIMIT 1").fetchone()
    if not only or only - {"換歌", "寫入"}:
        await backed_up(tools[0], root, port)
    for n in range(rounds):
        for i in sorted(range(len(tools)), reverse=n % 2 == 1):
            for name, f in (("換歌", switching), ("寫入", writing), ("播放", playing), ("閒置", idle), ("背景", behind)):
                if only and name not in only:
                    continue
                with tempfile.TemporaryDirectory(dir=root) as d:
                    d, out = Path(d), {}
                    shutil.copytree(root / "data", d / "data", symlinks=True)
                    os.sync()
                    await f(tools[i], d / "data", d, album, out, port, *([secs] if f in (playing, idle, behind) else []))
                    for k, v in out.items():
                        got[i].setdefault(k, []).append(v)
    for k in got[0]:
        m = [st.median(g[k]) if k in g else 0 for g in got]
        print(f"{k:<34}" + "".join(f"{x:>10.1f}" for x in m) + (f"{(m[-1] / m[0] - 1) * 100:>+8.0f}%" if len(m) > 1 and m[0] else "") + "".join(f"   {min(g[k]):.1f}–{max(g[k]):.1f}" for g in got if k in g), flush=True)


if __name__ == "__main__":
    a = argparse.ArgumentParser()
    a.add_argument("what", choices=["make", "run"])
    a.add_argument("root", type=Path)
    a.add_argument("rest", nargs="+")
    a.add_argument("--rounds", type=int, default=5)
    a.add_argument("--only", default="")
    a.add_argument("--secs", type=float, default=60)
    a.add_argument("--port", type=int, default=PORT)
    a = a.parse_args()
    signal.signal(signal.SIGTERM, lambda *_: exit(1))
    if a.what == "make":
        make(a.root.resolve(), Path(a.rest[0]).resolve(), a.secs)
    else:
        asyncio.run(run(a.root.resolve(), [str(Path(t).resolve()) for t in a.rest], a.rounds, set(filter(None, a.only.split(","))), a.secs, a.port))
