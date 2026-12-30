"""讀單一音檔的 tag。只讀不寫。會在子行程裡執行。"""
import hashlib
import io
import os
import re
import struct
from pathlib import Path

import mutagen
from mutagen.id3 import ID3

EXTS = {".flac", ".wav", ".dsf", ".dff", ".m4a", ".mp3", ".ogg", ".opus", ".aif", ".aiff", ".ape", ".wv"}

_ID3 = {"title": "TIT2", "artist": "TPE1", "album": "TALB", "albumartist": "TPE2", "composer": "TCOM",
        "lyricist": "TEXT", "track": "TRCK", "disc": "TPOS", "genre": "TCON", "label": "TPUB", "isrc": "TSRC", "copyright": "TCOP"}
_ID3X = {"catalog": ("CATALOGNUMBER",), "arranger": ("ARRANGER",), "mb_album": ("MusicBrainz Album Id",),
         "mb_artist": ("MusicBrainz Artist Id",)}
_VORBIS = {"title": ("title",), "artist": ("artist",), "album": ("album",),
           "albumartist": ("albumartist", "album artist", "album_artist"), "composer": ("composer",),
           "lyricist": ("lyricist", "writer"), "arranger": ("arranger",), "track": ("tracknumber", "track"),
           "disc": ("discnumber", "disc"), "genre": ("genre",), "label": ("organization", "label", "publisher"),
           "isrc": ("isrc",), "copyright": ("copyright",), "catalog": ("catalognumber",), "date": ("originalyear", "date", "year"),
           "mb_album": ("musicbrainz_albumid",), "mb_artist": ("musicbrainz_artistid",),
           "mb_track": ("musicbrainz_trackid",)}
_MP4 = {"title": "\xa9nam", "artist": "\xa9ART", "album": "\xa9alb", "albumartist": "aART", "composer": "\xa9wrt",
        "genre": "\xa9gen", "date": "\xa9day", "copyright": "cprt"}


def _clean(values):
    out = []
    for v in values:
        v = str(v).replace("\ufeff", "").strip().strip("\0").strip()
        if v and "\ufffd" not in v:
            out.append(v)
    return out


def _collect(f):
    t, r = f.tags, {}
    if t is None:
        return r
    if isinstance(t, ID3):
        for k, fid in _ID3.items():
            r[k] = [x for fr in t.getall(fid) for x in fr.text]
        for k, names in _ID3X.items():
            r[k] = [x for fr in t.getall("TXXX") if fr.desc.lower() in [n.lower() for n in names] for x in fr.text]
        r["date"] = [x for fid in ("TDOR", "TDRC", "TYER") for fr in t.getall(fid) for x in fr.text]
        r["mb_track"] = [fr.data.decode("ascii", "ignore") for fr in t.getall("UFID") if "musicbrainz" in fr.owner]
    elif hasattr(f, "info") and type(f).__name__ == "MP4":
        for k, a in _MP4.items():
            r[k] = list(t.get(a, []))
        for k, a in (("track", "trkn"), ("disc", "disk")):
            if t.get(a):
                r[k] = [str(t[a][0][0])]
    else:
        low = {}
        for k in t.keys():
            v = t[k]
            low.setdefault(k.lower(), []).extend(v if isinstance(v, list) else [str(v)])
        for k, names in _VORBIS.items():
            for n in names:
                if _clean(low.get(n, [])):
                    r[k] = low[n]
                    break
    return r


def _dff_text(path):
    """DSDIFF 沒有 ID3 時，從 DIIN 區塊讀 Shift-JIS 的曲名與演出者。"""
    r = {}
    with open(path, "rb") as f:
        size = os.fstat(f.fileno()).st_size
        f.seek(16)
        while len(h := f.read(12)) == 12:
            cid, n = h[:4], struct.unpack(">Q", h[4:])[0]
            if n > size - f.tell():  # 長度是檔案自己寫的，不能相信
                return r
            if cid == b"DIIN":
                end = f.tell() + n
                while f.tell() + 12 <= end:
                    sid, sn = struct.unpack(">4sQ", f.read(12))
                    if sn > end - f.tell():
                        return r
                    nxt = f.tell() + sn + (sn & 1)
                    body = f.read(min(sn, 65536)) if sid in (b"DITI", b"DIAR") else b""
                    f.seek(nxt)
                    if len(body) >= 4:
                        ln = struct.unpack(">I", body[:4])[0]
                        try:
                            r["title" if sid == b"DITI" else "artist"] = [body[4:4 + ln].decode("cp932")]
                        except UnicodeDecodeError:
                            pass
                return r
            f.seek(n + (n & 1), 1)
    return r


def _num(values):
    m = re.match(r"\s*(\d{1,6})(?!\d)", values[0]) if values else None
    return int(m[1]) if m else None


def sane(t: dict) -> dict:
    """檔案裡的數字可能大到存不進資料庫；不合理的一律當作沒有。"""
    for k, top in (("dur", 1e7), ("rate", 100_000_000), ("bits", 64)):
        if not 0 <= (t.get(k) or 0) <= top:
            t[k] = 0
    for k in ("track", "disc", "year"):
        if not 0 <= (t.get(k) or 0) < 1_000_000:
            t[k] = None
    return t


def read(path: str) -> dict:
    p = Path(path)
    out = {"ok": True}
    try:
        f = mutagen.File(path)
        raw = _collect(f) if f is not None else {}
        i = getattr(f, "info", None)
        out["dur"] = round(getattr(i, "length", 0) or 0, 2)
        out["rate"] = getattr(i, "sample_rate", 0) or 0
        out["bits"] = getattr(i, "bits_per_sample", 0) or 0
        if p.suffix.lower() in (".dsf", ".dff"):
            out["bits"] = 1
    except Exception as e:  # 壞檔不該讓整次掃描停下來
        raw, out["ok"], out["err"] = {}, False, f"{type(e).__name__}: {e}"
    if p.suffix.lower() == ".dff" and not _clean(raw.get("title", [])):
        try:
            raw.update(_dff_text(path))
        except (OSError, struct.error):
            pass
    t = {k: _clean(v) for k, v in raw.items()}
    for k in ("artist", "albumartist", "composer", "lyricist", "arranger"):
        if t.get(k):
            out[k] = t[k]
    for k in ("title", "album", "genre", "label", "catalog", "isrc", "mb_album", "mb_artist", "mb_track"):
        if t.get(k):
            out[k] = t[k][0]
    out["track"], out["disc"] = _num(t.get("track")), _num(t.get("disc"))
    m = re.search(r"(?:19|20)\d\d", " ".join(t.get("date", []) or t.get("copyright", [])))
    out["year"] = int(m[0]) if m else None
    m = re.match(r"^\(?(?:(\d{1,2})[_-])?(\d{1,3})\)?(?:\s*[-._]\s*|\s+)(.+)$", p.stem)
    if m:
        out["track"] = out["track"] or int(m[2])
        out["disc"] = out["disc"] or (int(m[1]) if m[1] else None)
    out.setdefault("title", m[3].strip() if m else p.stem)
    return out


def read_many(paths):
    return [(p, read(p)) for p in paths]


def picture(path: str) -> bytes | None:
    try:
        f = mutagen.File(path)
    except Exception:
        return None
    if f is None:
        return None
    if getattr(f, "pictures", None):
        pics = sorted(f.pictures, key=lambda x: x.type != 3)
        return pics[0].data
    if isinstance(f.tags, ID3):
        pics = sorted(f.tags.getall("APIC"), key=lambda x: x.type != 3)
        return pics[0].data if pics else None
    if f.tags and "covr" in f.tags and f.tags["covr"]:
        return bytes(f.tags["covr"][0])
    return None


def cover(job):
    """job = (album_id, [音檔], 資料夾, 快取資料夾) -> (album_id, 封面代號 或 None)"""
    from PIL import Image
    aid, tracks, folder, cache = job
    data = next((d for d in map(picture, tracks) if d), None)
    if data is None:
        try:
            imgs = [e for e in os.scandir(folder) if e.name.lower().endswith((".jpg", ".jpeg", ".png", ".webp"))]
        except OSError:
            imgs = []
        imgs.sort(key=lambda e: (not re.match(r"(?i)cover|folder|front|jacket", e.name), e.name))
        if imgs:
            data = Path(imgs[0].path).read_bytes()
    if not data:
        return aid, None
    h = hashlib.sha1(data).hexdigest()[:20]
    big, small = Path(cache) / f"{h}_l.jpg", Path(cache) / f"{h}_s.jpg"
    if not small.exists():
        try:
            im = Image.open(io.BytesIO(data)).convert("RGB")
            for dst, size in ((big, 900), (small, 320)):
                x = im.copy()
                x.thumbnail((size, size * 2), Image.LANCZOS)
                x.save(dst, quality=86)
        except Exception:
            return aid, None
    return aid, h
