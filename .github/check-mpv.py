"""內附的 mpv 與 FFmpeg 有沒有已公開、還沒判斷過的弱點。查 osv.dev；有就失敗並列出。用法：python .github/check-mpv.py"""
import json
import os
import re
import sys
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
# 確認過碰不到的，附上原因。理由依賴 core/src/player.rs 啟動 mpv 的參數，那裡改了要重新判斷
REVIEWED = {
    "CVE-2026-123095": "問題在 ytdl_hook；Rondo 用 --ytdl=no 與 --load-scripts=no，也不開網址",
    "OSV-2026-728": "問題在自動載入旁邊的字幕與封面；--sub-auto=no、--cover-art-auto=no，--audio-file-auto 預設也是 no，三個都關時函式一開始就返回",
}
FFMPEG = (ROOT / ".github/reviewed-ffmpeg.txt").read_text("utf-8")
REVIEWED |= dict.fromkeys(re.findall(r"^!?([A-Z]+-[\w-]+)", FFMPEG, re.M), "見 reviewed-ffmpeg.txt")
REACHABLE = re.findall(r"^!(.+)", FFMPEG, re.M)
# 判斷時允許的格式與解碼器；多了任何一個都要重新判斷。每一段的最後一行是只給 .tak、.tta、.wma、.mpc、.aac、.mka 的（player.rs 的 wider）
ALLOWED = {
    "format_whitelist": "flac,wav,w64,dsf,iff,mov,mp3,ogg,aiff,ape,wv,"
                        "tak,tta,asf,mpc,mpc8,aac,matroska",
    "codec_whitelist": "flac,alac,aac,mp3float,mp3,mp2float,mp2,mp1float,mp1,vorbis,opus,libopus,ape,wavpack,ac3,eac3,dca,dst,dsd_lsbf,dsd_msbf,dsd_lsbf_planar,"
                       "dsd_msbf_planar,pcm_u8,pcm_s8,pcm_s16le,pcm_s16be,pcm_s24le,pcm_s24be,pcm_s32le,pcm_s32be,pcm_f32le,pcm_f32be,pcm_f64le,pcm_f64be,"
                       "pcm_alaw,pcm_mulaw,adpcm_ms,adpcm_ima_wav,adpcm_ima_qt,"
                       "tak,tta,mpc7,mpc8,wmav1,wmav2,wmapro,wmalossless,wmavoice,truehd,mlp",
}
# 手機串流轉檔用的編碼器與輸出格式
ENCODE = {"oac": {"libmp3lame", "flac", "pcm_s24le"}, "of": {"mp3", "flac", "s24le"}}
FLAGS = ("--ytdl=no", "--load-scripts=no", "--sub-auto=no", "--cover-art-auto=no", "--no-config")


def fetch(url, body=None, **head):
    req = urllib.request.Request(url, json.dumps(body).encode() if body else None, {"Content-Type": "application/json", **head})
    with urllib.request.urlopen(req, timeout=30) as r:
        return json.load(r)


def osv(query):
    found, token = [], None
    while True:
        r = fetch("https://api.osv.dev/v1/query", {**query, **({"page_token": token} if token else {})})
        found += r.get("vulns", [])
        if not (token := r.get("next_page_token")):
            return found


def unknown(vulns, reviewed=REVIEWED):
    """還沒判斷過的；同一個弱點可能有好幾個編號。"""
    return [v for v in vulns if not reviewed.keys() & {v["id"], *v.get("aliases", [])}]


def main():
    text = (ROOT / "app/get-mpv.ps1").read_text("utf-8")
    version = re.search(r"mpv-(\d+\.\d+\.\d+)-x86_64\.7z", text)[1]
    short = re.search(r"FFmpeg .*（(?:版本 )?([0-9a-f]{7,40})）", (ROOT / "app/licenses/mpv/README.txt").read_text("utf-8"))[1]
    player, stream, loudness = ((ROOT / f"core/src/{n}.rs").read_text("utf-8") for n in ("player", "stream", "loudness"))
    for name, code in (("player", player), ("stream", stream), ("loudness", loudness)):
        if lost := [f for f in FLAGS if f'"{f}"' not in code] + ([] if re.search(r"\bSAFE_OPEN\b|\bsafe_open\(", code) else ["safe_open"]):
            sys.exit(f"{name}.rs 啟動 mpv 時少了 {lost}，REVIEWED 的理由要重新判斷")
    for name, judged in ENCODE.items():
        found = set(re.findall(rf'"--{name}=(\w+)"', stream))
        if not found or found - judged:
            sys.exit(f"stream.rs 的 --{name} 是 {found or '找不到'}，reviewed-ffmpeg.txt 要重新判斷")
    for name, judged in ALLOWED.items():
        found = re.findall(name + r"=\[([\w,]*)", player.split("\nmod tests {")[0].replace("\\\n", ""))
        if not any(found) or (more := {x for f in found for x in f.split(",")} - {*judged.split(","), ""}):
            sys.exit(f"{name} 不見了" if not any(found) else f"{name} 多了 {more}，reviewed-ffmpeg.txt 要重新判斷")
    auth = {"Authorization": f"Bearer {t}"} if (t := os.environ.get("GH_TOKEN")) else {}
    ffmpeg = short if len(short) == 40 else fetch(f"https://api.github.com/repos/FFmpeg/FFmpeg/commits/{short}", **auth)["sha"]
    bad = 0
    for name, query in ((f"mpv {version}", {"package": {"name": "https://github.com/mpv-player/mpv", "ecosystem": "GIT"}, "version": f"v{version}"}),
                        (f"FFmpeg {short}", {"commit": ffmpeg})):
        all_ = osv(query)
        new = unknown(all_)
        bad += len(new)
        print(f"{name}：已公開 {len(all_)} 個，還沒判斷 {len(new)} 個")
        for v in new:
            print(f"  {v['id']}　{(v.get('summary') or v.get('details', '')).splitlines()[0][:160]}　https://osv.dev/vulnerability/{v['id']}")
    for x in REACHABLE:
        print(f"::warning title=內附的 FFmpeg 有碰得到的弱點，等 mpv 更新::{x}")
    sys.exit(bool(bad))


if __name__ == "__main__":
    main()
