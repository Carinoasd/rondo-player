"""本機伺服器：只聽 127.0.0.1，提供網頁介面、查詢與播放控制。"""
import asyncio
import json
import re
import time
from pathlib import Path

from aiohttp import WSMsgType, web

from . import library as lib
from .player import Player

ROOT = Path(__file__).resolve().parent.parent
WEB = ROOT / "web"


@web.middleware
async def guard(request, handler):
    """別的網站不能透過瀏覽器控制播放器：檢查 Host、Origin，寫入一律要求 JSON。"""
    port = request.app["port"]
    hosts = {f"127.0.0.1:{port}", f"localhost:{port}"}
    origin = request.headers.get("Origin")
    if request.host not in hosts or (origin and origin not in {f"http://{h}" for h in hosts}):
        raise web.HTTPForbidden()
    if request.method == "POST" and request.content_type != "application/json":
        raise web.HTTPUnsupportedMediaType()
    resp = await handler(request)
    if not isinstance(resp, web.WebSocketResponse) and not request.path.startswith("/cover/"):
        resp.headers["Cache-Control"] = "no-cache"
    return resp


def js(data, status=200):
    return web.json_response(data, status=status, dumps=lambda x: json.dumps(x, ensure_ascii=False, separators=(",", ":")))


def make_app(data: Path, port: int, mpv: str, null_audio=False, idle_exit=0):
    data.mkdir(parents=True, exist_ok=True)
    cache, db_path = data / "covers", data / "library.db"
    cache.mkdir(exist_ok=True)
    app = web.Application(middlewares=[guard])
    app["port"] = port
    db = lib.connect(db_path)
    sockets, scan = set(), {"running": False}
    r = web.RouteTableDef()

    # ---- 即時狀態 ----
    pending = {"task": None, "queue": False}

    async def broadcast(msg):
        text = json.dumps(msg, ensure_ascii=False)
        for ws in list(sockets):
            try:
                await ws.send_str(text)
            except (ConnectionError, RuntimeError):
                sockets.discard(ws)

    async def flush():
        await asyncio.sleep(0.04)
        full, pending["queue"], pending["task"] = pending["queue"], False, None
        lib.kv_set(db, "player", player.settings())
        if full:
            lib.kv_set(db, "queue", {"ids": player.queue, "index": player.index})
        await broadcast({"type": "state", "state": snapshot(), "queue": full})

    def changed(queue):
        pending["queue"] |= queue
        if pending["task"] is None:
            pending["task"] = asyncio.ensure_future(flush())

    def snapshot():
        s = player.state()
        t = lib.tracks_by_id(db, [s["track"]]) if s["track"] else []
        s["track"] = t[0] if t else None
        return s

    def lookup(tid):
        x = db.execute("SELECT path,ext FROM tracks WHERE id=?", (tid,)).fetchone()
        if not x:
            raise RuntimeError("找不到這首歌")
        return x["path"], x["ext"]

    def played(tid):
        x = db.execute("SELECT path FROM tracks WHERE id=?", (tid,)).fetchone()
        if x:
            db.execute("INSERT INTO plays VALUES(?,?)", (x[0], time.time()))
            db.commit()

    player = Player(mpv, lookup, changed, played, lib.kv_get(db, "player"), null_audio)
    app["player"] = player
    q = lib.kv_get(db, "queue", {"ids": [], "index": -1})
    alive = {x[0] for x in db.execute("SELECT id FROM tracks")}
    if all(i in alive for i in q["ids"]):
        player.queue, player.index = q["ids"], q["index"]

    @r.get("/ws")
    async def ws(request):
        w = web.WebSocketResponse(heartbeat=25)
        await w.prepare(request)
        sockets.add(w)
        await w.send_json({"type": "state", "state": snapshot(), "queue": True})
        await w.send_json({"type": "scan", **scan})
        async for m in w:
            if m.type == WSMsgType.ERROR:
                break
        sockets.discard(w)
        return w

    # ---- 查詢 ----
    def page(request):
        n = lambda k, d, top: max(0, min(int(request.query.get(k, d)), top))
        return n("limit", 200, 1000), n("offset", 0, 10 ** 9)

    def found(x):
        return js(x) if x is not None else js({"error": "找不到"}, 404)

    @r.get("/api/albums")
    async def albums(_):
        return js(lib.albums(db))

    @r.get("/api/albums/{id:\\d+}")
    async def album(request):
        return found(lib.album(db, int(request.match_info["id"])))

    @r.get("/api/people")
    async def people(request):
        return js(lib.people(db, request.query.get("role")))

    @r.get("/api/people/{id:\\d+}")
    async def person(request):
        return found(lib.person(db, int(request.match_info["id"])))

    @r.get("/api/people/{id:\\d+}/tracks")
    async def person_tracks(request):
        return js(lib.person_tracks(db, int(request.match_info["id"]), request.query.get("role"), *page(request)))

    @r.get("/api/tracks")
    async def tracks(request):
        return js(lib.tracks(db, request.query.get("kind", "all"), *page(request)))

    @r.get("/api/search")
    async def search(request):
        return js(lib.search(db, request.query.get("q", "")[:200]))

    @r.get("/api/queue")
    async def queue(_):
        # 只取目前這首前後的範圍，五萬首的佇列也不會卡
        lo = max(0, player.index - 20)
        return js({"start": lo, "tracks": lib.tracks_by_id(db, player.queue[lo:lo + 320])})

    @r.get("/cover/{name}.jpg")
    async def cover(request):
        name = request.match_info["name"]
        f = cache / f"{name}.jpg"
        if not re.fullmatch(r"[0-9a-f]{20}_[sl]", name) or not f.exists():
            raise web.HTTPNotFound()
        return web.FileResponse(f, headers={"Cache-Control": "public, max-age=31536000, immutable"})

    # ---- 控制 ----
    def ids_of(b):
        """歌曲來源：直接給 ids，或給專輯 / 人物 / 清單，由這裡展開。"""
        if "ids" in b:
            return [int(i) for i in b["ids"]]
        if "album" in b:
            return [x[0] for x in db.execute("SELECT id FROM tracks WHERE album_id=? ORDER BY disc,no,title", (int(b["album"]),))]
        if "person" in b:
            return lib.person_tracks(db, int(b["person"]), b.get("role"), 10 ** 6, ids=True)
        if b.get("kind") in ("all", "liked", "recent"):
            return lib.tracks(db, b["kind"], 10 ** 6, ids=True)
        return []

    async def do_play(b):
        ids = ids_of(b)
        await player.play(ids, ids.index(b["start"]) if b.get("start") in ids else 0, bool(b.get("shuffle")))

    async def do_like(b):
        lib.like(db, int(b["id"]), bool(b["on"]))
        changed(False)

    actions = {
        "play": do_play,
        "add": lambda b: player.add(ids_of(b), bool(b.get("next"))),
        "toggle": lambda b: player.toggle(),
        "next": lambda b: player.next(),
        "prev": lambda b: player.prev(),
        "seek": lambda b: player.seek(b["to"]),
        "goto": lambda b: player.goto(int(b["index"])),
        "remove": lambda b: player.remove(int(b["index"])),
        "clear": lambda b: player.clear(),
        "shuffle": lambda b: player.shuffle_rest(),
        "repeat": lambda b: player.set_repeat(b["mode"]),
        "volume": lambda b: player.set_volume(b["to"]),
        "output": lambda b: player.set_output(b.get("device"), b.get("exclusive")),
        "like": do_like,
    }

    @r.post("/api/do/{action}")
    async def act(request):
        fn = actions.get(request.match_info["action"])
        if not fn:
            raise web.HTTPNotFound()
        try:
            await fn(await request.json())
        except (KeyError, TypeError, ValueError) as e:
            return js({"error": f"參數不正確：{e}"}, 400)
        except (RuntimeError, ConnectionError, asyncio.TimeoutError) as e:
            return js({"error": str(e) or "播放核心沒有回應"}, 500)
        return js({"ok": True})

    # ---- 設定與掃描 ----
    def folders():
        return lib.kv_get(db, "folders", [])

    async def run_scan():
        if scan["running"]:
            return
        loop, last = asyncio.get_running_loop(), {"t": 0.0, "s": ""}
        scan.update(running=True, stage="list", done=0, total=0, result=None, error=None)

        def progress(stage, done, total):
            now = time.time()
            if stage != last["s"] or now - last["t"] > 0.3 or done == total:
                last.update(t=now, s=stage)
                scan.update(stage=stage, done=done, total=total)
                asyncio.run_coroutine_threadsafe(broadcast({"type": "scan", **scan}), loop)

        try:
            scan["result"] = await asyncio.to_thread(lib.scan, db_path, cache, folders(), progress)
            await player.prune({x[0] for x in db.execute("SELECT id FROM tracks")})
        except Exception as e:
            scan["error"] = f"{type(e).__name__}: {e}"
        scan["running"] = False
        await broadcast({"type": "scan", **scan})

    @r.get("/api/settings")
    async def settings(_):
        n = db.execute("SELECT (SELECT COUNT(*) FROM tracks),(SELECT COUNT(*) FROM albums WHERE n>0),(SELECT COUNT(*) FROM people WHERE n>0)").fetchone()
        try:
            devices = await player.devices()
        except (RuntimeError, ConnectionError, OSError, asyncio.TimeoutError):
            devices = []
        return js({"folders": folders(), "devices": devices, "tracks": n[0], "albums": n[1], "people": n[2], **player.settings()})

    @r.post("/api/folders")
    async def set_folders(request):
        want = [str(Path(p)) for p in (await request.json()).get("folders", [])]
        new = [p for p in want if p not in folders()]
        bad = next((p for p in new if not Path(p).is_absolute() or not Path(p).is_dir()), None)
        if bad:
            return js({"error": f"找不到資料夾：{bad}"}, 400)
        if scan["running"]:
            return js({"error": "掃描進行中，完成後再改"}, 409)
        lib.kv_set(db, "folders", list(dict.fromkeys(want)))
        asyncio.ensure_future(run_scan())
        return js({"ok": True})

    @r.post("/api/scan")
    async def start_scan(_):
        asyncio.ensure_future(run_scan())
        return js({"ok": True})

    @r.get("/")
    async def index(_):
        return web.FileResponse(WEB / "index.html")

    app.add_routes(r)
    app.router.add_static("/", WEB)

    async def ticker():
        """播放中每秒送一次位置；視窗關掉又沒在播一陣子後自動結束。"""
        alone = time.time()
        while True:
            await asyncio.sleep(1)
            if sockets and not player.paused and not player.idle:
                await broadcast({"type": "pos", "pos": round(player.pos, 2), "dur": player.dur})
            if sockets or (not player.paused and not player.idle) or scan["running"]:
                alone = time.time()
            elif idle_exit and time.time() - alone > idle_exit:
                app["quit"].set()

    async def life(app):
        app["quit"] = asyncio.Event()
        await player.start()
        t = asyncio.ensure_future(ticker())
        yield
        t.cancel()
        for w in list(sockets):
            await w.close()
        await player.stop()
        db.close()

    app.cleanup_ctx.append(life)
    return app
