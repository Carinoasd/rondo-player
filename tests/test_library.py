import shutil
import subprocess

import pytest

from rondo import library as lib

if not shutil.which("ffmpeg"):
    pytest.skip("需要 ffmpeg", allow_module_level=True)


def make(path, **tags):
    path.parent.mkdir(parents=True, exist_ok=True)
    meta = [x for k, v in tags.items() for x in ("-metadata", f"{k}={v}")]
    subprocess.run(["ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i", "sine=d=0.2", *meta, str(path)], check=True, stdin=subprocess.DEVNULL)


def test_scan_rescan_and_removal(tmp_path):
    root, db_path, cache = tmp_path / "音樂", tmp_path / "l.db", tmp_path / "covers"
    cache.mkdir()
    make(root / "A" / "DISC1" / "01.flac", title="一", artist="くろむ (CV. 東山奈央)", album="A", album_artist="X", track="1")
    make(root / "A" / "DISC2" / "01.flac", title="二", artist="東山 奈央", album="A", album_artist="X", track="1")
    make(root / "B" / "03 - 無標題.flac")
    scan = lambda: lib.scan(db_path, cache, [str(root)], workers=2)
    assert scan() == {"added": 3, "removed": 0, "errors": 0, "total": 3}
    db = lib.connect(db_path)
    a = next(x for x in lib.albums(db) if x["title"] == "A")
    assert a["n"] == 2
    tracks = lib.album(db, a["id"])["tracks"]
    assert [(t["disc"], t["title"]) for t in tracks] == [(1, "一"), (2, "二")]
    p = lib.search(db, "東山奈央")["people"][0]
    assert p["n"] == 2 and [c["name"] for c in lib.person(db, p["id"])["characters"]] == ["くろむ"]
    assert lib.search(db, "無標題")["tracks"][0]["no"] == 3

    lib.like(db, tracks[0]["id"], True)
    before = (root / "A" / "DISC1" / "01.flac").read_bytes()
    assert scan()["added"] == 0  # 沒有變動也要能重新掃描
    assert [t["id"] for t in lib.tracks(db, "liked")] == [tracks[0]["id"]]
    assert (root / "A" / "DISC1" / "01.flac").read_bytes() == before

    (root / "A" / "DISC2" / "01.flac").unlink()
    assert scan()["removed"] == 1
    assert lib.album(db, a["id"])["n"] == 1

    # 磁碟沒接上時，不能把整個音樂庫清空
    root.rename(tmp_path / "moved")
    scan()
    assert len(lib.albums(db)) == 2
    db.close()
