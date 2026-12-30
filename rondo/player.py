"""播放核心：用具名管道控制 mpv。

mpv 的播放清單只放「現在這首」和「下一首」，讓它能無縫銜接；完整佇列由這裡管理。
"""
import asyncio
import json
import os
import random
import subprocess
import tempfile
import time

# 只當音檔開啟：偽裝成音檔的播放清單不會被解析，也不會連網或去開網路芳鄰上的檔案
SAFE_OPEN = ["--access-references=no", "--demuxer=lavf", "--demuxer-lavf-o=protocol_whitelist=[file],"
             "format_whitelist=[flac,wav,w64,dsf,iff,mov,mp3,ogg,aiff,ape,wv]"]
DSD_RATE = "176400"  # mpv 會把 DSD 轉成 PCM；轉到多數 DAC 都支援的 44.1k 倍數


class _Pipe(asyncio.Protocol):
    def __init__(self, on_msg, on_lost):
        self.buf, self.on_msg, self.on_lost = b"", on_msg, on_lost

    def data_received(self, data):
        self.buf += data
        *lines, self.buf = self.buf.split(b"\n")
        for ln in lines:
            if ln.strip():
                self.on_msg(json.loads(ln.decode("utf-8", "replace")))

    def connection_lost(self, exc):
        self.on_lost()


class Player:
    def __init__(self, mpv, lookup, changed, played, saved=None, null_audio=False):
        self.mpv, self.lookup, self.changed, self.played = mpv, lookup, changed, played
        self.null_audio = null_audio
        self.queue, self.index = [], -1
        s = saved or {}
        self.repeat, self.volume = s.get("repeat", "off"), s.get("volume", 100)
        self.device, self.exclusive = s.get("device", "auto"), s.get("exclusive", False)
        self.pos, self.dur, self.paused, self.idle = 0.0, 0.0, True, True
        self.out, self.error = {}, None
        self.proc = self.tr = None
        self._req, self._wait = 0, {}
        self._entry, self._next = {}, None   # mpv entry id -> 佇列位置；已預載的下一首
        self._counted, self._lock, self._fails = False, asyncio.Lock(), 0
        self._early = None                   # 比 loadfile 回覆更早到的 start-file
        self.live, self.finished = False, False  # 佇列正在進行；佇列已自然播完

    # ---- mpv 連線 ----
    async def start(self):
        # 具名管道只有 Windows 有，其他系統用 Unix socket
        name = f"rondo-{os.getpid()}-{int(time.time())}"
        name = rf"\\.\pipe\{name}" if os.name == "nt" else os.path.join(tempfile.gettempdir(), name + ".sock")
        args = [self.mpv, "--idle=yes", "--no-video", "--no-config", "--no-terminal", "--force-window=no", "--audio-display=no",
                "--gapless-audio=weak", "--input-default-bindings=no", "--input-media-keys=no", "--load-scripts=no", "--ytdl=no",
                "--cover-art-auto=no", *SAFE_OPEN, "--sub-auto=no", "--audio-client-name=Rondo", "--volume-max=100",
                f"--input-ipc-server={name}", f"--volume={self.volume}", f"--audio-device={self.device}",
                f"--audio-exclusive={'yes' if self.exclusive else 'no'}"]
        if self.null_audio:
            args.append("--ao=null")
        self.proc = subprocess.Popen(args, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        loop = asyncio.get_running_loop()
        connect = loop.create_pipe_connection if os.name == "nt" else loop.create_unix_connection
        for _ in range(100):
            try:
                self.tr, _ = await connect(lambda: _Pipe(self._msg, self._lost), name)
                if os.name != "nt":
                    os.remove(name)  # 連上之後就用不到了
                break
            except (FileNotFoundError, OSError):
                await asyncio.sleep(0.05)
        else:
            raise RuntimeError("無法連上 mpv")
        for i, p in enumerate(("time-pos", "duration", "pause", "idle-active", "audio-params", "audio-out-params", "current-ao"), 1):
            await self.cmd("observe_property", i, p)

    def _lost(self):
        self.tr = None
        self.live, self.idle = False, True
        for f in self._wait.values():
            if not f.done():
                f.set_exception(ConnectionError("mpv 已結束"))
        self._wait.clear()

    async def _alive(self):
        if self.tr is None:
            self._entry, self._next = {}, None
            await self.start()

    async def cmd(self, *args):
        if self.tr is None:
            raise ConnectionError("mpv 未執行")
        self._req += 1
        fut = asyncio.get_running_loop().create_future()
        self._wait[self._req] = fut
        self.tr.write(json.dumps({"command": list(args), "request_id": self._req}, ensure_ascii=False).encode() + b"\n")
        r = await asyncio.wait_for(fut, 10)
        if r.get("error") != "success":
            raise RuntimeError(f"mpv {args[0]}: {r.get('error')}")
        return r.get("data")

    def _msg(self, m):
        if "request_id" in m and "event" not in m:
            f = self._wait.pop(m["request_id"], None)
            if f and not f.done():
                f.set_result(m)
            return
        ev = m.get("event")
        if ev == "property-change":
            self._prop(m["name"], m.get("data"))
        elif ev == "start-file":
            eid = m.get("playlist_entry_id")
            if eid in self._entry:
                self._started(self._entry[eid])
            else:
                self._early = eid
        elif ev == "file-loaded":
            self._fails, self.error = 0, None
        elif ev == "end-file":
            if m.get("reason") == "eof":
                self._count(True)
                self._check_end()
            elif m.get("reason") == "error":
                self.error = m.get("file_error", "無法播放")
                self._fails += 1
                self._check_end()
                self.changed(True)

    def _started(self, i):
        self.index, self._counted, self.pos = i, False, 0.0
        if self._next == i:
            self._next = None
        asyncio.ensure_future(self._preload())
        self.changed(True)

    def _check_end(self):
        if self._following() is None or self._fails >= 5:
            self.live, self.finished = False, True

    def _prop(self, name, v):
        if name == "time-pos":
            if v is not None:
                self.pos = v
                self._count(False)
            return
        if name == "duration":
            self.dur = v or 0.0
        elif name == "pause":
            self.paused = bool(v)
        elif name == "idle-active":
            self.idle = bool(v)
        elif name == "audio-params":
            self.out["in"] = v
        elif name == "audio-out-params":
            self.out["out"] = v
        elif name == "current-ao":
            self.out["ao"] = v
        self.changed(False)

    def _count(self, ended):
        """聽超過一半或四分鐘，或播到結尾，算一次播放。"""
        if not self._counted and 0 <= self.index < len(self.queue) and (
                ended or (self.dur > 5 and self.pos >= min(self.dur / 2, 240))):
            self._counted = True
            self.played(self.queue[self.index])

    # ---- 佇列 ----
    def _following(self):
        if not self.queue:
            return None
        if self.repeat == "one":
            return self.index
        if self.index + 1 < len(self.queue):
            return self.index + 1
        return 0 if self.repeat == "all" else None

    async def _load(self, i, mode):
        path, ext = self.lookup(self.queue[i])
        opts = {"audio-samplerate": DSD_RATE} if ext in ("dsf", "dff") else {}
        r = await self.cmd("loadfile", path, mode, -1, opts)
        eid = r["playlist_entry_id"]
        self._entry[eid] = i
        if self._early == eid:
            self._early = None
            self._started(i)

    async def _preload(self):
        async with self._lock:
            if self.tr is None or self.index < 0 or not self.live:
                return
            n = self._following()
            if n == self._next and n is not None:
                return
            await self.cmd("playlist-clear")
            self._next = None
            if n is not None:
                self._next = n
                await self._load(n, "append-play")

    async def _jump(self, i, paused=False):
        async with self._lock:
            await self._alive()
            self._entry, self._next, self.index, self.pos = {}, None, i, 0.0
            self._fails, self.live, self.finished = 0, True, False
            await self.cmd("set_property", "pause", paused)
            await self._load(i, "replace")
        self.changed(True)

    async def play(self, ids, index=0, shuffle=False):
        if not ids:
            return
        self.queue, index = list(ids), max(0, min(index, len(ids) - 1))
        if shuffle:
            random.shuffle(self.queue)
            index = 0
        self._counted = True
        await self._jump(index)

    async def add(self, ids, after=False):
        if not self.queue:
            return await self.play(ids)
        at = self.index + 1 if after else len(self.queue)
        self.queue[at:at] = ids
        await self._requeue()

    async def _requeue(self):
        async with self._lock:
            if self.tr is not None:
                await self.cmd("playlist-clear")
            self._next = None
        await self._preload()
        self.changed(True)

    async def remove(self, i):
        if not 0 <= i < len(self.queue):
            return
        current = i == self.index
        del self.queue[i]
        if not self.queue:
            return await self.clear()
        if i < self.index:
            self.index -= 1
        if current and not self.live:
            self.index = min(i, len(self.queue) - 1)
            return self.changed(True)
        if current:
            return await self._jump(min(i, len(self.queue) - 1), self.paused)
        await self._requeue()

    async def clear(self):
        self.queue, self.index, self._entry, self._next = [], -1, {}, None
        self.live = self.finished = False
        if self.tr is not None:
            await self.cmd("stop")
        self.changed(True)

    async def prune(self, alive):
        """重新掃描後，拿掉已經不存在的歌。"""
        for i in range(len(self.queue) - 1, -1, -1):
            if self.queue[i] not in alive:
                if self.live or i != self.index:
                    await self.remove(i)
                else:
                    return await self.clear()

    async def shuffle_rest(self):
        rest = self.queue[self.index + 1:]
        random.shuffle(rest)
        self.queue[self.index + 1:] = rest
        await self._requeue()

    async def goto(self, i):
        if 0 <= i < len(self.queue):
            await self._jump(i)

    async def next(self):
        if self.index + 1 < len(self.queue):
            await self._jump(self.index + 1)
        elif self.repeat == "all" and self.queue:
            await self._jump(0)

    async def prev(self):
        if self.pos > 4 or self.index <= 0:
            await self.seek(0)
        else:
            await self._jump(self.index - 1)

    async def toggle(self):
        if self.tr is None or self.idle:
            if self.queue:
                more = self.finished and self.index + 1 < len(self.queue)
                await self._jump(max(0, self.index + more))
            return
        await self.cmd("set_property", "pause", not self.paused)

    async def seek(self, t):
        if self.tr is not None and not self.idle:
            await self.cmd("seek", max(0, float(t)), "absolute+exact")
            self.pos = float(t)
            self.changed(False)

    async def set_repeat(self, mode):
        self.repeat = mode if mode in ("off", "all", "one") else "off"
        await self._preload()
        self.changed(False)

    async def set_volume(self, v):
        self.volume = max(0, min(100, float(v)))
        await self._alive()
        await self.cmd("set_property", "volume", self.volume)
        self.changed(False)

    async def devices(self):
        await self._alive()
        return await self.cmd("get_property", "audio-device-list")

    async def set_output(self, device=None, exclusive=None):
        await self._alive()
        if exclusive is not None:
            self.exclusive = bool(exclusive)
            await self.cmd("set_property", "audio-exclusive", self.exclusive)
        if device is not None:
            self.device = str(device)
        await self.cmd("set_property", "audio-device", self.device)
        await self.cmd("ao-reload")
        self.changed(False)

    def settings(self):
        return {"repeat": self.repeat, "volume": self.volume, "device": self.device, "exclusive": self.exclusive}

    def state(self):
        cur = self.queue[self.index] if 0 <= self.index < len(self.queue) else None
        return {"track": cur, "index": self.index, "count": len(self.queue), "pos": round(self.pos, 2), "dur": self.dur,
                "playing": not self.paused and not self.idle, "idle": self.idle, "out": self.out, "error": self.error, **self.settings()}

    async def stop(self):
        """在事件迴圈裡關閉；從別的執行緒寫管道會讓迴圈收不了尾。"""
        tr = self.tr
        if tr is not None:
            try:
                await self.cmd("quit")
            except (ConnectionError, RuntimeError, asyncio.TimeoutError):
                pass
        if self.proc:
            for _ in range(60):
                if self.proc.poll() is not None:
                    break
                await asyncio.sleep(0.05)
            else:
                self.proc.kill()
        if tr is not None:
            tr.close()
            await asyncio.sleep(0)
