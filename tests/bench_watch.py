"""五萬首真的檔案：閒置時用多少 CPU 與硬碟、新專輯寫完多久出現。CI 在 Windows 上跑，不合標準就失敗。
用法：python tests/bench_watch.py <rondo-tool> <暫存資料夾> [曲數]。Linux 版的監看是測試用的輪詢，閒置的數字不算。"""
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import time
import urllib.request
from pathlib import Path


def text(k, v):
    b = v.encode() + b"\0"
    return k + len(b).to_bytes(4, "little") + b + b"\0" * (len(b) % 2)


def wav(path, title, artist, album, no, sec=1):
    """很小的無聲 WAV，附曲名等 tag。"""
    info = b"INFO" + text(b"INAM", title) + text(b"IART", artist) + text(b"IPRD", album) + text(b"ITRK", str(no))
    data = b"\x80" * (800 * sec)
    body = b"WAVEfmt " + (16).to_bytes(4, "little") + b"\1\0\1\0" + (800).to_bytes(4, "little") * 2 + b"\1\0\x08\0" + b"LIST" + len(info).to_bytes(4, "little") + info + b"data" + len(data).to_bytes(4, "little") + data
    path.write_bytes(b"RIFF" + len(body).to_bytes(4, "little") + body)


def used(pid):
    """用掉的 CPU 秒數，以及檔案讀寫的位元組與次數。"""
    if os.name != "nt":
        s = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
        io = dict(x.split(": ") for x in Path(f"/proc/{pid}/io").read_text().splitlines())
        return (int(s[11]) + int(s[12])) / os.sysconf("SC_CLK_TCK"), int(io["read_bytes"]) + int(io["write_bytes"]), int(io["syscr"]) + int(io["syscw"])
    from ctypes import byref, c_uint64, windll, wintypes
    k = windll.kernel32
    k.OpenProcess.restype = wintypes.HANDLE
    k.CloseHandle.argtypes = [wintypes.HANDLE]
    k.GetProcessTimes.argtypes = [wintypes.HANDLE] + [wintypes.LPVOID] * 4
    k.GetProcessIoCounters.argtypes = [wintypes.HANDLE, wintypes.LPVOID]
    h, t, io = k.OpenProcess(0x1000, False, pid), [c_uint64() for _ in range(4)], (c_uint64 * 6)()
    assert h and k.GetProcessTimes(h, *map(byref, t)) and k.GetProcessIoCounters(h, byref(io))
    k.CloseHandle(h)
    return (t[2].value + t[3].value) / 1e7, io[3] + io[4], io[0] + io[1]


def moved(data, name):
    db = sqlite3.connect(data / "library.db")
    try:
        return db.execute("SELECT COUNT(*) FROM files WHERE instr(path,?)", (f"{os.sep}{name}{os.sep}",)).fetchone()[0]
    finally:
        db.close()


def main(tool, tmp, n):
    shutil.rmtree(tmp, ignore_errors=True)
    music, data = tmp / "音樂", tmp / "data"
    data.mkdir(parents=True)
    for a in range(n // 9):
        d = music / f"廠牌{a % 60}" / f"專輯 {a}"
        d.mkdir(parents=True)
        for i in range(9):
            wav(d / f"{i + 1:02}.wav", f"曲{a}-{i}", f"歌手{a % 900}", f"專輯 {a}", i + 1)
    p = subprocess.Popen([tool, "serve", "--data", str(data), "--port", "0", "--null-audio", "--offline"], stdout=subprocess.PIPE, encoding="utf-8")
    try:
        base = p.stdout.readline().strip()
        get = lambda u: json.load(urllib.request.urlopen(base + u))
        def until(f, limit):
            t = time.perf_counter()
            while not f():
                assert time.perf_counter() - t < limit, "等太久"
                time.sleep(.1)
            return time.perf_counter() - t
        t = time.perf_counter()
        urllib.request.urlopen(urllib.request.Request(base + "api/folders", json.dumps({"folders": [str(music)]}).encode(), {"Content-Type": "application/json"}))
        until(lambda: not get("api/library")["scanning"] and get("api/settings")["tracks"] >= n // 9 * 9, 300)
        print(f"第一次掃描 {time.perf_counter() - t:.1f} 秒")

        until(lambda: list((data / "backups").glob("*.rondo-backup")), 120)  # 啟動後的補查與第一份備份先做完
        until(lambda: (lambda a: time.sleep(3) or used(p.pid)[0] - a < .1)(used(p.pid)[0]), 120)
        a = used(p.pid); time.sleep(20); b = used(p.pid)
        cpu = (b[0] - a[0]) / 20 * 100
        print(f"閒置 20 秒：CPU {cpu:.2f}%，讀寫 {(b[1] - a[1]) / 1000:.0f} KB、{b[2] - a[2]} 次")
        assert os.name != "nt" or cpu < 1 and b[1] - a[1] < 1_000_000

        # 慢慢複製一張專輯：寫完之前不出現半張
        all, new = n // 9 * 9, music / "新到" / "新專輯"
        tracks, seen = lambda: get("api/settings")["tracks"], lambda: next(x["n"] for x in get("api/browse/albums") if x["title"] == "新專輯")
        new.mkdir(parents=True)
        for i in range(12):
            wav(new / f"{i + 1:02}.wav", f"新{i}", "新人", "新專輯", i + 1)
            time.sleep(.3)
        t = until(lambda: tracks() == all + 12, 60)
        assert seen() == 12
        print(f"寫完到出現 {t:.1f} 秒")
        assert os.name != "nt" or t < 10
        time.sleep(0 if os.name == "nt" else 5)  # 輪詢要先看過這個檔案，才會發現它不見
        (new / "12.wav").unlink()
        print(f"刪掉一首到消失 {until(lambda: tracks() == all + 11, 90):.1f} 秒")
        (music / "廠牌1").rename(music / "搬家")  # 幾百首一起搬
        t = until(lambda: not get("api/library")["scanning"] and moved(data, "搬家") and not moved(data, "廠牌1") and (os.name == "nt" or tracks() == all + 11), 120)  # 輪詢可能先看到舊的不見，下一輪才接回來
        print(f"{moved(data, '搬家')} 首一起搬家，{t:.1f} 秒")
        assert tracks() == all + 11 and seen() == 11
    finally:
        p.kill()


if __name__ == "__main__":
    main(sys.argv[1], Path(sys.argv[2]).resolve(), int(sys.argv[3]) if len(sys.argv) > 3 else 50_000)
