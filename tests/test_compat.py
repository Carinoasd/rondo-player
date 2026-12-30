"""兩版對照：Python 版與 Rust 版掃描同一批檔案，結果必須完全一致。需要 ffmpeg 與已編譯的 rondo-tool。"""
import json
import os
import re
import shutil
import subprocess
import sys
import urllib.parse
import urllib.request
from pathlib import Path

import pytest

from rondo import library as lib

EXE = "rondo-tool.exe" if sys.platform == "win32" else "rondo-tool"
ROOT = Path(__file__).resolve().parent.parent
TOOL = next((p for p in (os.environ.get("RONDO_TOOL"), ROOT / "target/release" / EXE, ROOT / "target/debug" / EXE) if p and Path(p).exists()), None)

if not (TOOL and shutil.which("ffmpeg")):
    # CI 設定 RONDO_REQUIRE，少了工具就是失敗，不會悄悄略過
    assert not os.environ.get("RONDO_REQUIRE"), "找不到 rondo-tool 或 ffmpeg"
    pytest.skip("需要 ffmpeg 與 rondo-tool", allow_module_level=True)


def tool(*args, code=0):
    r = subprocess.run([str(TOOL), *map(str, args)], capture_output=True, encoding="utf-8", timeout=120)
    assert r.returncode == code, r.stdout + r.stderr
    return r.stdout


def scan(data, root):
    (data / "covers").mkdir(parents=True, exist_ok=True)
    return lib.scan(data / "library.db", data / "covers", [str(root)], workers=2)


@pytest.fixture(scope="module")
def world(tmp_path_factory):
    from samples import build
    d = tmp_path_factory.mktemp("對照")
    root = build(d / "音樂 庫")
    before = {p: (p.read_bytes(), p.stat().st_mtime_ns) for p in root.rglob("*") if p.is_file()}
    result = scan(d / "python", root)
    assert result["added"] > 60
    print(tool("scan", "--data", d / "rust", root))
    # 兩版都不能動到音檔
    assert before == {p: (p.read_bytes(), p.stat().st_mtime_ns) for p in root.rglob("*") if p.is_file()}
    return d, root


def only_the_mended_cover(out, others=0):
    """Rust 版修得好檔尾壞掉的內嵌圖，Python 版讀不到，所以「壞圖」那張專輯的封面不同。除了這一項與 `others` 項，其他都要相同。"""
    assert re.search(r"壞圖\|壞圖\n +cover：A 0\n +cover：B 1\n", out) and f"共 {others + 1} 項差異" in out, out


def test_same_library(world):
    d, _ = world
    only_the_mended_cover(tool("compare", d / "python", d / "rust", "--all", code=1))


def test_same_ids_and_covers(world):
    d, _ = world
    a, b = lib.connect(d / "python/library.db"), lib.connect(d / "rust/library.db")
    for sql in ("SELECT id,path,mtime FROM files ORDER BY id", "SELECT id,key FROM albums ORDER BY id", "SELECT id,cover FROM albums WHERE key NOT LIKE '%|壞圖' ORDER BY id",
                "SELECT id,key,name,n FROM people ORDER BY id", "SELECT * FROM credits", "SELECT * FROM album_artists"):
        x, y = [tuple(r) for r in a.execute(sql)], [tuple(r) for r in b.execute(sql)]
        assert x == y, sql
    # Rust 版在同樣的記錄後面多寫了資料夾裡的圖與找不到的原因
    sigs = [[x[0] for x in c.execute("SELECT cover_sig FROM albums ORDER BY id")] for c in (a, b)]
    assert all(y == x or y.startswith(x + "|") for x, y in zip(*sigs, strict=True)), sigs
    mended = [c.execute("SELECT cover FROM albums WHERE key LIKE '%|壞圖'").fetchone()[0] for c in (a, b)]
    assert mended[0] is None and mended[1], mended
    a.close(), b.close()
    names = lambda p: sorted(f.name for f in (p / "covers").iterdir())
    assert names(d / "python") == names(d / "rust") != []


def test_compare_finds_differences(world, tmp_path):
    d, _ = world
    db = tmp_path / "library.db"
    shutil.copyfile(d / "rust/library.db", db)
    c = lib.connect(db)
    c.execute("UPDATE tracks SET title='改過' WHERE id=1")
    c.execute("DELETE FROM credits WHERE pos=0 AND track_id=(SELECT MAX(track_id) FROM credits)")
    c.commit(), c.close()
    out = tool("compare", d / "python", tmp_path, code=1)
    assert "改過" in out and "credits" in out
    only_the_mended_cover(out, 2)


def test_rust_continues_python_library(world, tmp_path):
    """Python 建的資料庫直接給 Rust 用：不必重讀音檔，最愛與播放紀錄都在。"""
    d, root = world
    tool("copy-data", d / "python", tmp_path / "data")
    path = tmp_path / "data/library.db"
    db = lib.connect(path)
    lib.like(db, 1, True)
    db.execute("INSERT INTO plays SELECT path,5 FROM tracks WHERE id=2")
    lib.kv_set(db, "queue", {"ids": [3, 1], "index": 1})
    keep = lambda: ([x["id"] for x in lib.tracks(db, "liked")], [x["id"] for x in lib.tracks(db, "recent")], lib.kv_get(db, "queue"))
    was = keep()
    assert was[0] == [1] and was[1] == [2]
    out = tool("scan", "--data", tmp_path / "data", root)
    # 封面用新的方法重找一次，之後就不再找
    assert "讀取 0，移除 0" in out and "covers 0/0" not in out, out
    again = tool("scan", "--data", tmp_path / "data", root)
    assert "讀取 0，移除 0" in again and "covers 0/0" in again, again
    assert keep() == was
    db.close()
    only_the_mended_cover(tool("compare", d / "python", tmp_path / "data", code=1))
    # 反過來，Python 版也能接著用 Rust 版掃描過的資料庫
    assert scan(d / "rust", root)["added"] == 0


@pytest.mark.parametrize("make", ["mended", "recoded"])
def test_only_these_names_are_read_better(world, tmp_path, make):
    """標籤寫法稍有不同、Python 版讀不到文字或讀成亂碼的檔案。只有文字不同，格式與長度相同；已經在音樂庫裡的更新後補讀一次。"""
    import samples
    _, src = world
    root = tmp_path / "補讀"
    want = getattr(samples, make)(root, src)
    before = {p: (p.read_bytes(), p.stat().st_mtime_ns) for p in root.iterdir()}
    assert scan(tmp_path / "python", root)["added"] == len(want)
    tool("copy-data", tmp_path / "python", tmp_path / "updated")
    out = tool("scan", "--data", tmp_path / "rust", root) + tool("scan", "--data", tmp_path / "updated", root)
    assert f"讀取 {len(want)}，" in out and "讀取 0，移除 0" in out, out
    assert "完全一致" in tool("compare", tmp_path / "rust", tmp_path / "updated")
    assert before == {p: (p.read_bytes(), p.stat().st_mtime_ns) for p in root.iterdir()}

    def tags(name):
        db = lib.connect(tmp_path / name / "library.db")
        rows = {Path(p).name: json.loads(t) for p, t in db.execute("SELECT path,tags FROM files")}
        db.close()
        return rows

    old, new = tags("python"), tags("rust")
    sound = lambda t: [t.get(k) for k in ("ok", "dur", "rate", "bits")]
    for name, song in want.items():
        # 大寫的區塊名稱 Python 版一直讀得到，是 Rust 版以前少讀了
        if name == "大寫.wav":
            assert old[name] == new[name]
        if make == "recoded":
            assert (old[name]["title"], old[name]["artist"], old[name]["album"]) != song, name
        else:
            assert name == "大寫.wav" or not {"artist", "album"} & old[name].keys(), name
        assert (new[name]["title"], new[name]["artist"], new[name]["album"]) == song, name
        assert sound(new[name]) == sound(old[name]), name


def test_only_the_bad_ape_item_is_lost(world, tmp_path):
    """APE 標籤有一項不是 UTF-8 時，Rust 版讀到的（含長度）和沒有那一項的檔案相同；已經在音樂庫裡的更新後再讀一次。"""
    import samples
    _, src = world
    tags = {}
    for name, bad in (("壞", True), ("好", False)):
        samples.torn(tmp_path / name, src, bad)
        assert scan(tmp_path / f"python{name}", tmp_path / name)["added"] == 6
    tool("copy-data", tmp_path / "python壞", tmp_path / "updated")
    for name in ("rust", "updated"):
        tool("scan", "--data", tmp_path / name, tmp_path / "壞")
    assert "完全一致" in tool("compare", tmp_path / "rust", tmp_path / "updated")
    for name in ("python壞", "python好", "updated"):
        db = lib.connect(tmp_path / name / "library.db")
        tags[name] = {Path(p).name: {k: v for k, v in json.loads(t).items() if v not in (None, [], "")} for p, t in db.execute("SELECT path,tags FROM files")}
        db.close()
    assert not any(t["ok"] or "dur" in t for t in tags["python壞"].values())
    assert tags["updated"] == tags["python好"]


def test_only_these_fields_differ(world, tmp_path):
    """Python 版沒有讀的欄位，Rust 版只差在這幾項；已經在音樂庫裡的更新後補讀一次。"""
    import samples
    _, src = world
    root = tmp_path / "欄位"
    want = samples.fields(root, src)
    assert scan(tmp_path / "python", root)["added"] == len(want)
    tool("copy-data", tmp_path / "python", tmp_path / "updated")
    for name in ("rust", "updated"):
        tool("scan", "--data", tmp_path / name, root)
    assert "完全一致" in tool("compare", tmp_path / "rust", tmp_path / "updated")
    old, new = {}, {}
    for name, rows in (("python", old), ("updated", new)):
        db = lib.connect(tmp_path / name / "library.db")
        rows.update({Path(p).name: json.loads(t) for p, t in db.execute("SELECT path,tags FROM files")})
        db.close()
    assert new == {name: old[name] | more for name, more in want.items()}


def test_same_answers(world, tmp_path):
    """同一個資料庫，Rust 伺服器的每個查詢都要和 Python 版的函式結果相同。"""
    d, _ = world
    tool("copy-data", d / "python", tmp_path / "data")
    db = lib.connect(tmp_path / "data/library.db")
    for i in (5, 2, 9):
        lib.like(db, i, True)
        db.execute("INSERT INTO plays SELECT path,? FROM tracks WHERE id=?", (i, i))
    lib.kv_set(db, "player", {"repeat": "all", "volume": 40, "device": "auto", "exclusive": False})
    lib.kv_set(db, "queue", {"ids": [3, 1, 2], "index": 1})
    p = subprocess.Popen([str(TOOL), "serve", "--data", str(tmp_path / "data"), "--port", "0", "--null-audio", "--offline"],
                         stdout=subprocess.PIPE, stderr=subprocess.PIPE, encoding="utf-8")
    try:
        base = p.stdout.readline().strip()
        if not base:
            assert not os.environ.get("RONDO_REQUIRE"), p.stderr.read()
            pytest.skip("需要 mpv")

        def get(path):
            with urllib.request.urlopen(base + path.lstrip("/"), timeout=20) as r:
                return json.load(r)

        same = lambda path, want: (got := get(path)) == want or pytest.fail(f"{path}\nRust   {got}\nPython {want}"[:3000])
        same("/api/albums", lib.albums(db))
        people = lib.people(db)
        assert len(people) > 20
        for a in lib.albums(db):
            same(f"/api/albums/{a['id']}", lib.album(db, a["id"]))
        for x in people:
            same(f"/api/people/{x['id']}", lib.person(db, x["id"]))
            same(f"/api/people/{x['id']}/tracks", lib.person_tracks(db, x["id"]))
            same(f"/api/people/{x['id']}/tracks?role=composer&limit=2&offset=1", lib.person_tracks(db, x["id"], "composer", 2, 1))
        for role in ("artist", "composer", "lyricist", "arranger", "char", "x"):
            same(f"/api/people?role={role}", lib.people(db, role))
        for kind in ("all", "liked", "recent"):
            same(f"/api/tracks?kind={kind}", lib.tracks(db, kind))
            same(f"/api/tracks?kind={kind}&limit=7&offset=2", lib.tracks(db, kind, 7, 2))
        for q in ("東山奈央", "奈央 くろむ", "ｃｌａｒｉｓ", "%", "_", "\\", "", "  曲　1 ", "KOH", "a'b"):
            # 排序與容錯是 Rust 版才有的；Python 版找得到的一定都要在
            got = get("/api/search?q=" + urllib.parse.quote(q))
            for kind, want in lib.search(db, q).items():
                here = {x["id"]: x for x in got[kind]}
                for x in want:
                    y = dict(here[x["id"]])
                    if kind == "albums":
                        y.pop("who")  # 人物連結也是 Rust 版才有的
                    assert y == x, (q, kind)
        same("/api/queue", {"start": 0, "tracks": lib.tracks_by_id(db, [3, 1, 2])})
        s = get("/api/settings")
        assert (s["repeat"], s["volume"], s["tracks"]) == ("all", 40, len(lib.tracks(db, "all", 9999)))
    finally:
        p.kill()
        p.wait()
        db.close()
