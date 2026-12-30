import argparse
import asyncio
import logging
import os
import shutil
import socket
import subprocess
import urllib.request
import webbrowser
from pathlib import Path

from aiohttp import web

from .server import ROOT, make_app


def find_mpv():
    os.environ["NoDefaultCurrentDirectoryInExePath"] = "1"  # Windows 預設會先找目前資料夾，不執行那裡的 mpv
    found = shutil.which("mpv")
    if found and (not Path(found).is_absolute() or os.path.samefile(Path(found).parent, Path.cwd())):
        found = None
    for p in (os.environ.get("RONDO_MPV"), r"C:\tools\mpv\mpv.exe", found):
        if p and Path(p).exists():
            return p
    raise SystemExit("找不到 mpv，請安裝後設定環境變數 RONDO_MPV")


def open_window(url):
    """用 Chrome / Edge 的應用程式視窗開啟，沒有網址列。"""
    for base in (os.environ.get("ProgramFiles"), os.environ.get("ProgramFiles(x86)"), os.environ.get("LOCALAPPDATA")):
        for exe in (r"Google\Chrome\Application\chrome.exe", r"Microsoft\Edge\Application\msedge.exe"):
            if base and (p := Path(base) / exe).exists():
                subprocess.Popen([str(p), f"--app={url}", "--window-size=1440,900"])
                return
    webbrowser.open(url)


def running(port):
    try:
        with urllib.request.urlopen(f"http://127.0.0.1:{port}/", timeout=2) as r:
            return b"<title>Rondo" in r.read(2000)
    except OSError:
        return False


async def serve(a):
    app = make_app(Path(a.data), a.port, find_mpv(), a.null_audio, 0 if a.keep else 120)
    runner = web.AppRunner(app, access_log=None)
    await runner.setup()
    await web.TCPSite(runner, "127.0.0.1", a.port).start()
    if not a.no_window:
        open_window(f"http://127.0.0.1:{a.port}/")
    try:
        await app["quit"].wait()
    finally:
        await runner.cleanup()


def main():
    p = argparse.ArgumentParser(prog="rondo")
    p.add_argument("--port", type=int, default=7474)
    p.add_argument("--data", default=str(ROOT / "data"))
    p.add_argument("--no-window", action="store_true")
    p.add_argument("--keep", action="store_true", help="視窗關閉後仍持續執行")
    p.add_argument("--null-audio", action="store_true", help="測試用，不輸出聲音")
    a = p.parse_args()
    Path(a.data).mkdir(parents=True, exist_ok=True)
    logging.basicConfig(filename=Path(a.data) / "rondo.log", level=logging.WARNING, encoding="utf-8",
                        format="%(asctime)s %(levelname)s %(message)s")
    with socket.socket() as s:
        busy = s.connect_ex(("127.0.0.1", a.port)) == 0
    if busy:
        if running(a.port):
            return open_window(f"http://127.0.0.1:{a.port}/")
        raise SystemExit(f"連接埠 {a.port} 被其他程式占用")
    try:
        asyncio.run(serve(a))
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
