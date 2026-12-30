"""用真正的 mpv（無聲輸出）測播放佇列。需要 mpv 與 ffmpeg。"""
import asyncio
import shutil
import subprocess

import pytest

from rondo.__main__ import find_mpv
from rondo.player import Player

if not shutil.which("ffmpeg"):
    pytest.skip("需要 ffmpeg", allow_module_level=True)


@pytest.fixture(scope="module")
def songs(tmp_path_factory):
    d = tmp_path_factory.mktemp("音")
    for i in range(1, 5):
        subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", f"sine=f={i * 200}:d=1.2", str(d / f"{i} 曲.flac")], check=True)
    return {i: (str(d / f"{i} 曲.flac"), "flac") for i in range(1, 5)}


async def until(fn, t=6):
    for _ in range(int(t / 0.02)):
        if fn():
            return
        await asyncio.sleep(0.02)
    raise AssertionError("等不到預期狀態")


def run(songs, body):
    async def go():
        played = []
        p = Player(find_mpv(), songs.__getitem__, lambda q: None, played.append, null_audio=True)
        await p.start()
        try:
            await body(p, played)
        finally:
            await p.stop()
    asyncio.run(go())


def test_plays_through_in_order_and_counts(songs):
    async def body(p, played):
        await p.play([3, 1, 2])
        await until(lambda: p.index == 2)
        await until(lambda: p.idle and len(played) == 3)
        assert played == [3, 1, 2]
    run(songs, body)


def test_queue_edits_change_what_plays_next(songs):
    async def body(p, played):
        await p.play([1, 2, 3])
        await until(lambda: p._next == 1)
        await p.add([4], after=True)
        assert p.queue == [1, 4, 2, 3]
        await until(lambda: p.index == 1)
        assert p.queue[p.index] == 4
        await p.remove(0)
        assert p.queue[p.index] == 4 and p.index == 0
        await until(lambda: p.index == 1)
        assert p.queue[p.index] == 2
    run(songs, body)


def test_next_prev_repeat(songs):
    async def body(p, played):
        await p.play([1, 2])
        await until(lambda: p.index == 0 and p.pos > 0.1)
        await p.next()
        await until(lambda: p.index == 1 and p.pos > 0.1)
        await p.prev()
        await until(lambda: p.index == 0 and p.pos > 0.1)
        await p.set_repeat("one")
        await until(lambda: played.count(1) >= 2)
        assert p.index == 0
        await p.set_repeat("all")
        await until(lambda: p.index == 1)
        await until(lambda: p.index == 0)
    run(songs, body)


def test_pause_seek_and_missing_file(songs):
    async def body(p, played):
        songs[9] = (r"C:\沒有這個檔案.flac", "flac")
        await p.play([9, 1])
        await until(lambda: p.index == 1 and p.pos > 0.1)
        await p.toggle()
        await until(lambda: p.paused)
        await p.seek(0.5)
        await asyncio.sleep(0.2)
        assert abs(p.pos - 0.5) < 0.3  # 暫停時 mpv 回報的位置會扣掉輸出緩衝
    run(songs, body)


def test_finished_queue_stays_silent_until_asked(songs):
    async def body(p, played):
        await p.play([1])
        await until(lambda: p.idle and p.finished)
        await p.add([2])
        await p.set_repeat("all")
        await asyncio.sleep(0.5)
        assert p.idle and p.queue == [1, 2]
        await p.toggle()
        await until(lambda: p.pos > 0.1)
        assert p.queue[p.index] == 2
    run(songs, body)
