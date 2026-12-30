"""產生對照測試用的音樂庫：涵蓋各格式、各種 tag 寫法與損壞的檔案。需要 ffmpeg。"""
import io
import shutil
import struct
import subprocess
from pathlib import Path

from mutagen.aiff import AIFF
from mutagen.apev2 import APEv2
from mutagen.dsf import DSF
from mutagen.flac import FLAC, Picture
from mutagen.id3 import (APIC, COMM, ID3, TALB, TCOM, TCON, TCOP, TDOR, TDRC, TEXT, TIT2, TPE1, TPE2, TPOS, TPUB, TRCK, TSRC, TXXX, TYER,
                         UFID)
from mutagen.mp3 import MP3
from mutagen.mp4 import MP4, MP4Cover, MP4FreeForm
from mutagen.oggopus import OggOpus
from mutagen.oggvorbis import OggVorbis
from mutagen.wave import WAVE
from PIL import Image

CV = "くろむ (CV. 東山奈央)"
MANY = "くろむ(CV.東山奈央)、しらたま（CV：花澤香菜）, 小倉唯・ジャヤ(CV. 五十嵐裕美)"


def ffmpeg(*args):
    subprocess.run(["ffmpeg", "-v", "error", "-y", *map(str, args)], check=True, stdin=subprocess.DEVNULL)


def image(color, fmt="JPEG", size=(1200, 1100)):
    b = io.BytesIO()
    im = Image.new("RGB", size, color)
    im.paste((255 - color[0], 128, 40), (100, 100, size[0] // 2, size[1] // 2))
    im.save(b, fmt)
    return b.getvalue()


# ---- DSD ----

def silence(n):
    return b"\x69" * n


def dsf(path, seconds=0.5, rate=2822400):
    blocks = max(1, round(seconds * rate / 8 / 4096))
    data = silence(blocks * 4096 * 2)
    fmt = struct.pack("<4sQIIIIIIQII", b"fmt ", 52, 1, 0, 2, 2, rate, 1, int(seconds * rate), 4096, 0)
    body = fmt + struct.pack("<4sQ", b"data", 12 + len(data)) + data
    path.write_bytes(struct.pack("<4sQQQ", b"DSD ", 28, 28 + len(body), 0) + body)


def chunk(cid, body):
    return cid + struct.pack(">Q", len(body)) + body + b"\0" * (len(body) % 2)


def dff(path, title=None, artist=None, id3=None, seconds=0.5, rate=2822400):
    prop = chunk(b"PROP", b"SND " + chunk(b"FS  ", struct.pack(">I", rate)) + chunk(b"CHNL", struct.pack(">H", 2) + b"SLFTSRGT")
                 + chunk(b"CMPR", b"DSD " + b"\x0enot compressed\0"))
    diin = b""
    for cid, text in ((b"DIAR", artist), (b"DITI", title)):
        if text:
            raw = text.encode("cp932")
            diin += chunk(cid, struct.pack(">I", len(raw)) + raw)
    body = b"DSD " + chunk(b"FVER", b"\1\5\0\0") + prop + chunk(b"DSD ", silence(int(seconds * rate / 8) * 2))
    if diin:
        body += chunk(b"DIIN", diin)
    if id3:
        body += chunk(b"ID3 ", id3)
    path.write_bytes(b"FRM8" + struct.pack(">Q", len(body)) + body)


# ---- ID3 ----

def frames(tags, enc=3, **t):
    known = {"title": TIT2, "artist": TPE1, "album": TALB, "albumartist": TPE2, "composer": TCOM, "lyricist": TEXT, "track": TRCK, "disc": TPOS,
             "genre": TCON, "label": TPUB, "isrc": TSRC, "copyright": TCOP, "date": TDRC, "original": TDOR, "year": TYER}
    for k, v in t.items():
        if k in known:
            tags.add(known[k](encoding=enc, text=v if isinstance(v, list) else [v]))
        elif k == "cover":
            tags.add(APIC(encoding=0, mime="image/jpeg", type=4, desc="back", data=b"no"))
            tags.add(APIC(encoding=0, mime="image/jpeg", type=3, desc="front", data=v))
        else:
            tags.add(TXXX(encoding=enc, desc=k, text=v if isinstance(v, list) else [v]))


def id3_bytes(version=4, **t):
    b, tags = io.BytesIO(), ID3()
    frames(tags, **t)
    if version == 3:
        tags.update_to_v23()
    tags.save(b, v2_version=version)
    return b.getvalue()


def id3v22(**t):
    """ID3v2.2 只有三個字母的欄位名稱，現成的函式庫不會寫。"""
    names = {"title": b"TT2", "artist": b"TP1", "album": b"TAL", "albumartist": b"TP2", "track": b"TRK", "year": b"TYE", "composer": b"TCM"}
    body = b""
    for k, v in t.items():
        data = b"\0JPG\3front\0" + v if k == "cover" else b"\1" + v.encode("utf-16")
        body += (b"PIC" if k == "cover" else names[k]) + len(data).to_bytes(3, "big") + data
    return b"ID3\2\0\0" + syncsafe(len(body)) + body


def syncsafe(n):
    return bytes((n >> s) & 127 for s in (21, 14, 7, 0))


def unsynced(**t):
    """整個 tag 做過 unsynchronisation 的 ID3v2.3。"""
    names = {"title": b"TIT2", "artist": b"TPE1", "album": b"TALB"}
    body = b"".join(names[k] + struct.pack(">IH", 1 + len(d := v.encode("utf-16")), 0) + b"\1" + d for k, v in t.items())
    body = body.replace(b"\xff\x00", b"\xff\x00\x00").replace(b"\xff\xfe", b"\xff\x00\xfe")
    return b"ID3\3\0\x80" + syncsafe(len(body)) + body


def build(root: Path):
    root.mkdir(parents=True)
    red, blue, green = image((200, 30, 30)), image((20, 40, 200), "PNG", (400, 1500)), image((30, 160, 60), "WEBP", (700, 700))
    src = root.parent / "src"
    src.mkdir(exist_ok=True)
    for name, args in {
        "a.flac": [], "24.flac": ["-ar", "96000", "-sample_fmt", "s32", "-bits_per_raw_sample", "24"], "a.wav": [],
        "24.wav": ["-ar", "48000", "-c:a", "pcm_s24le"], "f.wav": ["-c:a", "pcm_f32le"], "a.aiff": [], "aac.m4a": ["-c:a", "aac"],
        "alac.m4a": ["-c:a", "alac"], "alac24.m4a": ["-c:a", "alac", "-ar", "96000", "-sample_fmt", "s32p"],
        "cbr.mp3": ["-b:a", "128k", "-write_xing", "0"], "vbr.mp3": ["-q:a", "4"], "low.mp3": ["-ar", "22050", "-ac", "1"],
        "a.ogg": ["-c:a", "libvorbis"], "a.opus": ["-c:a", "libopus"], "a.wv": ["-c:a", "wavpack"],
    }.items():
        ffmpeg("-f", "lavfi", "-i", "sine=f=440:d=0.7:r=44100", "-ac", 2, "-map_metadata", -1, "-fflags", "+bitexact", *args, src / name)

    def put(name, to):
        p = root / to
        p.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src / name, p)
        return p

    def flac(to, base="a.flac", pic=None, **t):
        p = put(base, to)
        f = FLAC(p)
        f.add_tags() if f.tags is None else None
        for k, v in t.items():
            f[k.replace("__", " ")] = v
        for kind, data in pic or ():
            x = Picture()
            x.type, x.data, x.mime = kind, data, "image/jpeg"
            f.add_picture(x)
        f.save()
        return p

    def id3(to, base, cls, version=4, enc=3, **t):
        p = put(base, to)
        f = cls(p)
        if f.tags is None:
            f.add_tags()
        frames(f.tags, enc, **t)
        if version == 3:
            f.tags.update_to_v23()
        f.save(v2_version=version)
        return p

    # 多碟、角色與聲優、同名不同寫法
    a = "ご注文はうさぎですか？ 作品集"
    flac(f"{a}/DISC1/01 - 一.flac", title="一", artist=CV, album=f"{a} Disc 1", albumartist="V.A.", tracknumber="1/12", date="2014-05-28",
         organization="レーベル", catalognumber="GNCA-1", composer="川田瑠夏;石原夏織", lyricist="畑亜貴", arranger="川田瑠夏", pic=[(0, b"x"), (3, red)])
    flac(f"{a}/DISC1/02 - 二.flac", title="二", artist=MANY, album=f"{a} Disc 1", albumartist="V.A.", tracknumber="2", date="2014", composer="Ｋｏｈ")
    flac(f"{a}/disc 2/1-03 三.flac", title="三", artist="東山 奈央", album=f"{a} (Disc 2)", albumartist="V.A.", composer="作曲：Koh")
    flac(f"{a}/CD１２/01.flac", title="全形碟號", artist="Koh feat. 東山奈央 & 水樹奈々", album=a, albumartist="V.A.", discnumber="0")
    # 多值欄位、大小寫、BOM、壞字元、別名
    flac("多值/01.flac", ARTIST=["東山奈央", "小倉 唯", " \ufeff "], Album="多值", TITLE=["\ufeff標題\0", "第二個"], ALBUM__ARTIST="東山奈央",
         WRITER=["作詞者", "另一人"], LYRICIST="", ORIGINALYEAR="1999", DATE="2011", YEAR="2012", GENRE=["Anime", "Pop"], LABEL="L", ISRC="JPX")
    flac("多值/02.flac", ARTIST=["東山奈央"], ALBUM="多值", TITLE="壞\ufffd字", COPYRIGHT="(P) 2003 Company", TRACKNUMBER="007", DISCNUMBER="x")
    flac("多值/(03) 括號.flac", base="24.flac", artist="東山奈央", album="多值")
    flac("多值/05.flac", title="團名", artist=["22/7", "ハロー、ハッピーワールド！", "MYTH & ROID"], album="多值", composer="Bank of Innovation, Inc. / +α/あるふぁきゅん。")
    flac("多值/1_04.檔名.flac", artist="ｸﾛﾑ", album="多值", tracknumber="9" * 30)
    # 沒有 tag、封面放在資料夾裡、平手
    for i, who in enumerate(("甲", "乙", "甲", "乙"), 1):
        flac(f"平手/{i:02}. 曲 {i}.flac", artist=who, date=f"200{i % 2}")
    (root / "平手" / "back.png").write_bytes(blue)
    (root / "平手" / "Folder.webp").write_bytes(green)
    put("a.flac", "無標籤/檔名 只有.flac")
    (root / "無標籤" / "圖.png").write_bytes(blue)
    put("a.flac", "03 - 根目錄.flac")
    flac("壞圖/a.flac", title="封面壞掉", pic=[(3, b"\xff\xd8\xff\xe0broken")])
    (root / "壞圖" / "cover.jpg").write_bytes(red)
    # FLAC 前面多了 ID3
    p = flac("前置/ID3 在前.flac", title="FLAC 標題", artist="Vorbis")
    p.write_bytes(id3_bytes(title="ID3 標題", artist="ID3") + p.read_bytes())
    # WAV：只認 id3 區塊
    full = dict(title="波形", artist=[CV, "小倉唯"], album="WAV 專輯", albumartist="Rondo", track="3/9", disc="2/2", composer="Koh", lyricist="畑亜貴",
                genre="(17)", label="廠牌", isrc="JP1", date="2020-01-02", original="2018", cover=red, CATALOGNUMBER="ABC-1", arranger="編曲 太郎",
                **{"MusicBrainz Album Id": "mb-1", "MusicBrainz Artist Id": "mb-2"})
    id3("WAV/01.wav", "a.wav", WAVE, **full)
    id3("WAV/02.wav", "24.wav", WAVE, version=3, enc=1, **full)
    id3("WAV/03.wav", "f.wav", WAVE, enc=2, title="UTF-16BE", artist="花澤香菜", album="WAV 專輯", albumartist="Rondo")
    ffmpeg("-i", src / "a.wav", "-metadata", "title=INFO title", "-metadata", "artist=INFO", root / "WAV/04 只有 INFO.wav")
    # DSD
    for i, rate in enumerate((2822400, 5644800, 11289600), 1):
        p = root / f"DSD/0{i} 曲.dsf"
        p.parent.mkdir(exist_ok=True)
        dsf(p, rate=rate)
    f = DSF(root / "DSD/01 曲.dsf")
    f.add_tags()
    frames(f.tags, title="DSF 曲名", artist=MANY, album="DSD", albumartist="オーケストラ", year="2001", track="1", cover=red)
    f.save()
    dff(root / "DSD/04 DIIN.dff", "日本語の曲名～", "東山奈央")
    dff(root / "DSD/05 ID3.dff", "DIIN 曲名", "DIIN", id3_bytes(title="ID3 曲名", artist=CV, album="DSD", cover=red))
    dff(root / "DSD/06 沒有標題.dff", "補上的曲名", None, id3_bytes(artist="小倉唯", album="DSD"), rate=5644800)
    dff(root / "DSD/07 空的.dff")
    # M4A
    for i, base in enumerate(("aac.m4a", "alac.m4a", "alac24.m4a"), 1):
        f = MP4(put(base, f"M4A/0{i}.m4a"))
        f["\xa9nam"], f["\xa9ART"], f["\xa9alb"], f["aART"] = [f"曲{i}"], [CV, "小倉唯"], ["M4A 専輯 CD1"], ["ClariS"]
        f["\xa9wrt"], f["\xa9gen"], f["\xa9day"], f["cprt"] = ["Koh"], ["Anime"], ["2016-07-01T07:00:00Z"], ["2015"]
        f["trkn"], f["disk"] = [(i, 3)], [(1, 2)]
        f["covr"] = [MP4Cover(blue, MP4Cover.FORMAT_PNG)]
        f["----:com.apple.iTunes:iTunNORM"] = [MP4FreeForm(b"x")]
        f.save()
    ffmpeg("-i", src / "aac.m4a", "-c", "copy", "-movflags", "+faststart", "-metadata", "title=前置", "-metadata", "genre=Rock", root / "M4A/04.m4a")
    # MP3 的各種 ID3
    id3("MP3/01.mp3", "cbr.mp3", MP3, title="二點四", artist=[CV, "Koh"], album="MP3", genre=["17", "Anime"], date="2010-05")
    id3("MP3/02.mp3", "vbr.mp3", MP3, version=3, enc=1, title="二點三", artist=["甲", "乙"], album="MP3", date="2009", genre="(4)(17)Mix", cover=red)
    id3("MP3/03.mp3", "low.mp3", MP3, enc=0, title="Caf\xe9", artist="Latin/Slash", album="MP3")
    p = put("cbr.mp3", "MP3/04.mp3")
    audio = p.read_bytes()
    p.write_bytes(id3v22(title="二點二", artist="ID3v2.2", album="MP3", track="4", year="1998", cover=red) + audio)
    (root / "MP3/05.mp3").write_bytes(unsynced(title="去同步", artist="\u00ff甲", album="MP3") + audio)
    v1 = b"TAG" + b"V1 title".ljust(30, b"\0") + b"V1 artist".ljust(30, b" ") + b"MP3".ljust(30, b"\0") + b"1997" + b"c".ljust(28, b"\0") + b"\0\x06\x11"
    (root / "MP3/06.mp3").write_bytes(audio + v1)
    (root / "MP3/07.mp3").write_bytes(audio + v1.replace(b"V1 title", "Déjà Vu".encode("cp1252").ljust(8, b"\0")))
    f = MP3(put("vbr.mp3", "MP3/08.mp3"))
    if f.tags is None:
        f.add_tags()
    frames(f.tags, title="UFID", artist="甲/乙", album="MP3")
    f.tags.add(UFID(owner="http://musicbrainz.org", data=b"mb-track"))
    f.tags.add(COMM(encoding=3, lang="jpn", desc="", text=["註解"]))
    f.save()
    # 其他格式
    for name, cls in (("a.ogg", OggVorbis), ("a.opus", OggOpus)):
        f = cls(put(name, f"其他/{name}"))
        f["title"], f["artist"], f["album"], f["tracknumber"] = "Ogg 曲", [CV, "乙"], "其他", "5"
        f["comment"] = "長" * 40000  # 跨越多個 Ogg 分頁
        f["date"] = "2005"
        f.save()
    id3("其他/a.aiff", "a.aiff", AIFF, title="AIFF 曲", artist=CV, album="其他", cover=red)
    p = put("a.wv", "其他/a.wv")
    f = APEv2()
    f["Title"], f["Artist"], f["Album"], f["Track"], f["Year"] = "WavPack 曲", "甲", "其他", "7/8", "2007"
    f.save(p)
    # 損壞、假的副檔名、空檔
    bad = root / "壞檔"
    bad.mkdir()
    whole = (root / "多值/01.flac").read_bytes()
    (bad / "截斷.flac").write_bytes(whole[:60])
    (bad / "清單.flac").write_text("#EXTM3U\nhttp://127.0.0.1:9/x\n")
    for e in ("flac", "wav", "dsf", "dff", "m4a", "mp3", "ogg", "opus", "aif", "ape", "wv"):
        (bad / f"空 {e}.{e}").write_bytes(b"")
        (bad / f"亂碼 {e}.{e}").write_bytes(bytes(i * 37 % 251 for i in range(3000)))
    m4a = (root / "M4A/01.m4a").read_bytes()
    (bad / "半個.m4a").write_bytes(m4a[:len(m4a) // 2])
    (bad / "其實是 mp3.wav").write_bytes(audio)
    (root / "不是音樂.txt").write_text("x")
    return root


def mended(root: Path, src: Path):
    """Rust 版用寬鬆的方法才讀得到文字的檔案，全部列在這裡；`src` 是 `build` 做好的音樂庫。回傳每個檔名的歌名、演出者、專輯。"""
    root.mkdir(parents=True)
    song = ("星の歌", ["東山奈央"], "星たち")
    tag = id3_bytes(title=song[0], artist=song[1], album=song[2])
    tag += b"\0" * (len(tag) % 2)
    wav, mp3 = (src.parent / "src/a.wav").read_bytes(), (src.parent / "src/cbr.mp3").read_bytes()
    part = lambda name, body: name + struct.pack("<I", len(body)) + body
    riff = lambda body: part(b"RIFF", body)
    ape = b"".join(struct.pack("<II", len(v.encode()), 0) + k + b"\0" + v.encode() for k, v in ((b"Title", song[0]), (b"Artist", song[1][0]), (b"Album", song[2])))
    ape += b"APETAGEX" + struct.pack("<IIII", 2000, len(ape) + 32, 3, 0) + bytes(8)
    files = {
        "大寫.wav": riff(wav[8:] + part(b"ID3 ", tag)), "外層長度沒更新.wav": wav + part(b"id3 ", tag), "標籤在最後.wav": riff(wav[8:] + tag),
        "標籤在前面.wav": tag + wav, "單數沒補.wav": riff(wav[8:] + part(b"junk", b"abc") + part(b"id3 ", tag)),
        "只有 APE.mp3": mp3 + ape, "前一個沒有文字.mp3": b"ID3\3\0\0" + syncsafe(12) + b"TSSE\0\0\0\2\0\0\0x" + tag + mp3,
        "其實是 flac.mp3": (src / "多值/01.flac").read_bytes(),
    }
    for name, data in files.items():
        (root / name).write_bytes(data)
    return {name: ("標題", ["東山奈央", "小倉 唯"], "多值") if "flac" in name else song for name in files}


def recoded(root: Path, src: Path):
    """標籤寫著 Latin-1（ID3v2 的編碼 0、ID3v1）、其實是別的編碼的 MP3，以及 APE 標籤和 ID3v1 並存的 MP3。
    Python 版照標準當成西歐文字，也不看 APE，所以是亂碼或切斷的字；Rust 版讀得對的全部列在這裡。回傳同 `mended`。"""
    root.mkdir(parents=True)
    mp3 = (src.parent / "src/cbr.mp3").read_bytes()
    songs = {"cp932": ("日本", ["東山奈央"], "星たち"), "big5": ("藉口", ["周杰倫"], "七里香"), "gbk": ("故乡", ["许巍"], "那一年"), "cp949": ("서른 즈음에", ["김광석"], "다시 부르기"),
             "euc_jp": ("魂のルフラン", ["高橋洋子"], "残酷な天使のテーゼ"), "utf-8": ("藉口", ["周杰倫"], "七里香"), "cp1252": ("It’s My Life", ["Bon Jovi"], "Crush")}
    want = {}
    for enc, song in songs.items():
        raw = [x.encode(enc) for x in (song[0], song[1][0], song[2])]
        body = b"".join(k + struct.pack(">IH", 1 + len(x), 0) + b"\0" + x for k, x in zip((b"TIT2", b"TPE1", b"TALB"), raw))
        old = b"TAG" + b"".join(x.ljust(30, b"\0") for x in raw) + b"2004" + bytes(30) + b"\xff"
        (root / f"{enc} v2.mp3").write_bytes(b"ID3\3\0\0" + syncsafe(len(body)) + body + mp3)
        (root / f"{enc} v1.mp3").write_bytes(mp3 + old)
        want |= {f"{enc} v2.mp3": song, f"{enc} v1.mp3": song}
    song = ("很長的歌名在ID3v1裡放不下一定會切斷", ["周杰倫"], "七里香")
    ape = b"".join(struct.pack("<II", len(v.encode()), 0) + k + b"\0" + v.encode() for k, v in ((b"Title", song[0]), (b"Artist", song[1][0]), (b"Album", song[2])))
    ape += b"APETAGEX" + struct.pack("<IIII", 2000, len(ape) + 32, 3, 0) + bytes(8)
    (root / "APE 與 ID3v1.mp3").write_bytes(mp3 + ape + b"TAG" + b"".join(x.encode("big5")[:30].ljust(30, b"\0") for x in (song[0], song[1][0], song[2])) + b"2004" + bytes(30) + b"\xff")
    return want | {"APE 與 ID3v1.mp3": song}


def torn(root: Path, src: Path, bad: bool):
    """APE 標籤多了一項不是 UTF-8 的 WavPack 與 Monkey's Audio；`bad` 是 False 時沒有那一項，其他完全相同。
    Python 版有那一項就整個檔案讀不到，Rust 版只少那一項。"""
    root.mkdir(parents=True)
    song = [(b"Title", "星の歌"), (b"Artist", "東山奈央"), (b"Album", "星たち"), (b"Track", "3")]
    sound = {"wv": (src.parent / "src/a.wv").read_bytes(), "ape": b"MAC " + struct.pack("<H", 3990) + bytes(50) + struct.pack("<IIIHHI", 44100, 44100, 200, 16, 2, 44100)}
    for ext, data in sound.items():
        for name, x in {"切斷": "註解".encode()[:-1], "Big5": "註解".encode("big5"), "圖標成文字": b"a.jpg\0\xff\xd8\xff\xe0"}.items():
            items = [(k, v.encode()) for k, v in song] + [(b"Comment", x)] * bad
            body = b"".join(struct.pack("<II", len(v), 0) + k + b"\0" + v for k, v in items)
            (root / f"{name}.{ext}").write_bytes(data + body + b"APETAGEX" + struct.pack("<IIII", 2000, len(body) + 32, len(items), 0) + bytes(8))


def fields(root: Path, src: Path):
    """Python 版沒有讀的欄位、沒有拆開的值，全部列在這裡。回傳每個檔名在 Rust 版不同的內容。"""
    root.mkdir(parents=True)
    own = lambda **t: {"----:com.apple.iTunes:" + k.replace("_", " "): [MP4FreeForm(x.encode()) for x in v] for k, v in t.items()}
    want = {}
    for name, tags, more in (
        ("Picard.m4a", own(LYRICIST=["畑亜貴", "川田瑠夏"], LABEL=["廠牌"], CATALOGNUMBER=["GNCA-1"], ISRC=["JPX"], MusicBrainz_Album_Id=["mb-1"], MusicBrainz_Artist_Id=["mb-2"], MusicBrainz_Track_Id=["mb-3"], MusicBrainz_Release_Track_Id=["mb-4"]),
         {"lyricist": ["畑亜貴", "川田瑠夏"], "label": "廠牌", "catalog": "GNCA-1", "isrc": "JPX", "mb_album": "mb-1", "mb_artist": "mb-2", "mb_track": "mb-3"}),
        ("Mp3tag.m4a", {"\xa9pub": ["廠牌"]} | own(ARRANGER=["川田瑠夏"]), {"label": "廠牌", "arranger": ["川田瑠夏"]}),
        ("dBpoweramp.m4a", own(ORGANIZATION=["廠牌"]), {"label": "廠牌"}),
        ("沒有.m4a", {}, {}),
    ):
        shutil.copyfile(src.parent / "src/aac.m4a", root / name)
        f = MP4(root / name)
        for k, v in ({"\xa9nam": ["曲"], "\xa9ART": ["東山奈央"], "\xa9alb": ["欄位"]} | tags).items():
            f[k] = v
        f.save()
        want[name] = more
    # APE 標籤的好幾個值用 \0 隔開，Python 版讀到的是一整串
    shutil.copyfile(src.parent / "src/a.wv", root / "好幾個值.wv")
    f = APEv2()
    f["Title"], f["Artist"], f["Album"], f["Genre"] = "曲", ["東山奈央", "小倉唯"], "欄位", ["Anime", "J-Pop"]
    f.save(root / "好幾個值.wv")
    return want | {"好幾個值.wv": {"artist": ["東山奈央", "小倉唯"], "genre": "Anime"}}
