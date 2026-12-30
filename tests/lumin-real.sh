#!/bin/bash
# 拿真的 OpenHome 播放機（upmpdcli + mpd）對照 lumin/ 的協定層，和模擬的跑同一份檢查。
# 用法：bash tests/lumin-real.sh [重複幾次]
#
# 沒有裝就略過。Ubuntu 上：mpd、ffmpeg 在 apt，upmpdcli 在
#   https://ppa.launchpadcontent.net/jean-francois-dockes/upnpp1/ubuntu
# 自己開一台新的，設定、清單、紀錄都在暫存資料夾；聲音輸出是 null，不出聲，也不動別人的音量。
# 只停自己開的。
set -u
cd "$(dirname "$0")/.." || exit 1
for x in mpd upmpdcli ffmpeg; do
    command -v $x >/dev/null || { echo "沒有 $x，略過"; exit 0; }
done
if pgrep -x upmpdcli >/dev/null; then
    echo "已經有一台 upmpdcli 在跑，先停掉它再來（不拿別人正在用的試）"
    exit 1
fi
IP=${LUMIN_IP:-$(hostname -I | tr ' ' '\n' | grep -m1 -E '^[0-9.]+$')}
[ -n "$IP" ] || { echo "沒有網路位址，略過"; exit 0; }

T=$(mktemp -d)
MPD= ; UP=
stop() {
    # upmpdcli 收到 TERM 不一定會停，等三秒再硬關
    for p in $UP $MPD; do
        kill "$p" 2>/dev/null
        for _ in $(seq 30); do kill -0 "$p" 2>/dev/null || break; sleep 0.1; done
        kill -9 "$p" 2>/dev/null
    done
    wait 2>/dev/null
    rm -rf "$T"
}
trap stop EXIT
trap 'exit 1' INT TERM
# upmpdcli 用 root 開會自己換成別的使用者，要寫得進去
chmod 777 "$T"
mkdir -m 777 "$T"/{music,lists,cache,files}

tone() { ffmpeg -v error -y -f lavfi -i "sine=$1:duration=6:sample_rate=$2" -ac 2 -af volume=0.1 "${@:3}"; }
tone 440 96000 -sample_fmt s32 "$T/files/a.flac"
tone 660 48000 "$T/files/b.wav"
tone 880 44100 -b:a 192k "$T/files/c.mp3"

PORT=$((20000 + RANDOM % 10000))
cat > "$T/mpd.conf" <<X
zeroconf_enabled "no"
music_directory "$T/music"
playlist_directory "$T/lists"
db_file "$T/db"
state_file "$T/state"
bind_to_address "127.0.0.1"
port "$PORT"
audio_output {
    type "null"
    name "null"
    mixer_type "software"
}
X
cat > "$T/up.conf" <<X
friendlyname = RondoReal-$$
mpdhost = 127.0.0.1
mpdport = $PORT
cachedir = $T/cache
pidfile = $T/cache/pid
logfilename = $T/cache/log
loglevel = 2
checkcontentformat = 1
upnpip = $IP
X
mpd --no-daemon --stderr "$T/mpd.conf" 2> "$T/mpd.log" &
MPD=$!
for _ in $(seq 50); do (: < /dev/tcp/127.0.0.1/$PORT) 2>/dev/null && break; sleep 0.1; done
upmpdcli -c "$T/up.conf" > "$T/up.log" 2>&1 &
UP=$!
sleep 3
kill -0 $MPD 2>/dev/null && kill -0 $UP 2>/dev/null || { echo "開不起來："; cat "$T/mpd.log" "$T/up.log"; exit 1; }
upmpdcli -v

export LUMIN_REAL=$IP LUMIN_NAME=RondoReal-$$ LUMIN_FILES=$T/files
for i in $(seq "${1:-1}"); do
    cargo test -j2 -p rondo-lumin --features fake --test same -- --exact real --nocapture || { tail -20 "$T/cache/log"; exit 1; }
    # 接上播放佇列再來一次
    cargo test -j2 -p rondo-core --test far -- --exact real --nocapture || { tail -20 "$T/cache/log"; exit 1; }
done
