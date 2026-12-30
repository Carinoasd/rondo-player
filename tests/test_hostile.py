"""檔案內容不可信：損壞或刻意做壞的檔案，不能弄垮掃描，也不能讓播放器連網。"""
import http.server
import json
import shutil
import struct
import subprocess
import sys
import threading

import pytest

from rondo import library as lib
from rondo import __main__ as main
from rondo import tags
from rondo.__main__ import find_mpv
from rondo.player import SAFE_OPEN

# mpv 0.41 在 Windows 上的競爭：結束得比 SMTC 的視窗建好還快時，兩邊互相等，永遠不會結束
QUIET = ["--media-controls=no"] if sys.platform == "win32" else []


def test_huge_numbers():
    assert tags._num(["9" * 5000]) is None
    assert tags._num(["12345678901234567890"]) is None
    assert tags._num(["3/12"]) == 3


def test_sane():
    big = {"dur": float("inf"), "rate": 2**70, "bits": 2**70, "track": 2**70, "disc": -1, "year": 2**70}
    assert tags.sane(big) == {"dur": 0, "rate": 0, "bits": 0, "track": None, "disc": None, "year": None}
    assert tags.sane({"dur": float("nan")})["dur"] == 0
    ok = {"dur": 200.5, "rate": 11289600, "bits": 1, "track": 3, "disc": 1, "year": 2019}
    assert tags.sane(dict(ok)) == ok


def test_bad_stored_row_does_not_stop_rebuild(tmp_path):
    db = lib.connect(tmp_path / "l.db")
    for i, t in enumerate(({"title": "壞", "rate": 2**70, "dur": float("inf"), "track": 2**70}, {"title": "好", "rate": 44100})):
        db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,0,0,?,0)", (rf"X:\a\{i}.flac", json.dumps(t)))
    lib.rebuild(db, [])
    assert {t["title"] for t in lib.tracks(db)} == {"壞", "好"}
    db.close()


def test_mpv_not_taken_from_current_folder(tmp_path, monkeypatch):
    (tmp_path / "mpv.exe").write_bytes(b"")
    monkeypatch.chdir(tmp_path)
    monkeypatch.setenv("RONDO_MPV", "")
    real = main.Path.exists
    monkeypatch.setattr(main.Path, "exists", lambda p: False if str(p) == r"C:\tools\mpv\mpv.exe" else real(p))
    for path in ("", ".", str(tmp_path)):
        monkeypatch.setenv("PATH", path)
        with pytest.raises(SystemExit):
            find_mpv()


def dff(chunks):
    return b"FRM8" + struct.pack(">Q", 4 + len(chunks)) + b"DSD " + chunks


def chunk(cid, body, n=None):
    return cid + struct.pack(">Q", len(body) if n is None else n) + body + b"\0" * (len(body) % 2)


def test_dff_lengths(tmp_path):
    text = "曲名".encode("cp932")
    diti = struct.pack(">I", len(text)) + text
    p = tmp_path / "a.dff"
    p.write_bytes(dff(chunk(b"DIIN", chunk(b"XXXX", b"abc") + chunk(b"DITI", diti))))
    assert tags._dff_text(p) == {"title": ["曲名"]}
    for n in (2**64 - 1, 2**63, 2**40):
        p.write_bytes(dff(chunk(b"XXXX", b"ab", n)))
        assert tags.read(str(p))["title"] == "a"
        p.write_bytes(dff(chunk(b"DIIN", chunk(b"DITI", diti, n))))
        assert tags.read(str(p))["title"] == "a"


@pytest.mark.skipif(not shutil.which("ffmpeg"), reason="需要 ffmpeg")
def test_bad_file_does_not_stop_scan(tmp_path):
    root, cache = tmp_path / "m" / "CD99999999999999999999", tmp_path / "c"
    root.mkdir(parents=True), cache.mkdir()
    subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", "sine=d=0.2", "-metadata", "track=" + "9" * 30,
                    "-metadata", "title=好", str(root / "x.flac")], check=True, stdin=subprocess.DEVNULL)
    db_path = tmp_path / "l.db"
    assert lib.scan(db_path, cache, [str(tmp_path / "m")], workers=1)["errors"] == 0
    db = lib.connect(db_path)
    assert [t["title"] for t in lib.tracks(db)] == ["好"]
    db.close()


@pytest.mark.skipif(not shutil.which("ffmpeg"), reason="需要 ffmpeg")
def test_disguised_playlist_cannot_open_other_files(tmp_path):
    for n in ("seg.ts", "seg.mp4", "ok.flac"):
        subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", "sine=d=0.2", str(tmp_path / n)], check=True, stdin=subprocess.DEVNULL)
    u = tmp_path.as_uri()
    (tmp_path / "hls.flac").write_text(f"#EXTM3U\n#EXT-X-TARGETDURATION:5\n#EXTINF:0.2,\n{u}/seg.ts\n#EXT-X-ENDLIST\n")
    (tmp_path / "concat.flac").write_text("ffconcat version 1.0\nfile seg.ts\n")
    (tmp_path / "dash.flac").write_text(
        '<?xml version="1.0"?><MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT0.2S" '
        'profiles="urn:mpeg:dash:profile:isoff-on-demand:2011"><Period><AdaptationSet mimeType="audio/mp4">'
        f'<Representation id="1" bandwidth="1000"><BaseURL>{u}/seg.mp4</BaseURL></Representation></AdaptationSet></Period></MPD>')

    def opens(name, extra):
        return subprocess.run([find_mpv(), "--no-config", *QUIET, "--no-video", "--ao=null", "--no-terminal", *extra, str(tmp_path / name)],
                              stdin=subprocess.DEVNULL, timeout=15, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0)).returncode == 0

    assert opens("concat.flac", ["--demuxer=lavf"])  # 沒有防護時確實會開到別的檔案
    assert opens("ok.flac", SAFE_OPEN)
    assert not any(opens(n, SAFE_OPEN) for n in ("hls.flac", "concat.flac", "dash.flac"))


def test_disguised_playlist_stays_offline(tmp_path):
    hits = []

    class H(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            hits.append(self.path)
            self.send_error(404)

        def log_message(self, *a):
            pass

    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    u = f"http://127.0.0.1:{srv.server_port}"
    cases = {"m3u": f"#EXTM3U\n{u}/m3u\n", "pls": f"[playlist]\nFile1={u}/pls\nNumberOfEntries=1\n",
             "hls": f"#EXTM3U\n#EXT-X-TARGETDURATION:5\n#EXTINF:5,\n{u}/hls.ts\n#EXT-X-ENDLIST\n",
             "edl": f"# mpv EDL v0\n{u}/edl\n", "concat": f"ffconcat version 1.0\nfile {u}/concat\n"}
    base = [find_mpv(), "--no-config", *QUIET, "--no-video", "--ao=null", "--ytdl=no", "--load-scripts=no", "--no-terminal"]
    try:
        def run(extra, names):
            hits.clear()
            ps = [subprocess.Popen(base + extra + [str(tmp_path / f"{k}.flac")], stdin=subprocess.DEVNULL,
                                   creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0)) for k in names]
            for p in ps:
                try:
                    p.wait(10)
                except subprocess.TimeoutExpired:
                    p.kill()
            return list(hits)

        for k, v in cases.items():
            (tmp_path / f"{k}.flac").write_text(v)
        assert run([], ["m3u"])  # 沒有防護時確實會連網，表示這個測試有效
        assert run(SAFE_OPEN, cases) == []
    finally:
        srv.shutdown()
