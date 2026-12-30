#!/bin/bash
# 拿真的 OpenHome 播放機（upmpdcli + mpd）跑一次小檢查（check/）。約七分鐘。
# 用法：bash tests/check-real.sh
#
# 需要的東西與 tests/lumin-real.sh 一樣。有 minidlna 就當作 L2 的音樂伺服器，有 smbd 就當作它的網路資料夾，沒有就略過那一段。
# 全部開在自己的埠與暫存資料夾，聲音輸出是 null；同時有別人的 upmpdcli 也沒關係。只停自己開的。
set -u
cd "$(dirname "$0")/.." || exit 1
for x in mpd upmpdcli ffmpeg; do
    command -v $x >/dev/null || { echo "沒有 $x，略過"; exit 0; }
done
IP=${LUMIN_IP:-$(hostname -I | tr ' ' '\n' | grep -m1 -E '^[0-9.]+$')}
[ -n "$IP" ] || { echo "沒有網路位址，略過"; exit 0; }

T=$(mktemp -d)
ALL=
stop() {
    for p in $ALL; do
        kill "$p" 2>/dev/null
        for _ in $(seq 30); do kill -0 "$p" 2>/dev/null || break; sleep 0.1; done
        kill -9 "$p" 2>/dev/null
    done
    wait 2>/dev/null
    rm -rf "$T"
}
trap stop EXIT
trap 'exit 1' INT TERM
chmod 777 "$T"
mkdir -m 777 "$T"/{music,lists,cache,l2,l2db,smb}
BASE=$((20000 + RANDOM % 10000))
for i in 1 2; do
    ffmpeg -v error -y -f lavfi -i "sine=$((i * 300)):duration=20" -ac 2 -af volume=0.1 -metadata title="private-l2-$i" "$T/l2/private-$i.flac"
done

cat > "$T/mpd.conf" <<X
zeroconf_enabled "no"
music_directory "$T/music"
playlist_directory "$T/lists"
db_file "$T/db"
state_file "$T/state"
bind_to_address "127.0.0.1"
port "$BASE"
audio_output {
    type "null"
    name "null"
    mixer_type "software"
}
X
cat > "$T/up.conf" <<X
friendlyname = 客廳-$$
mpdhost = 127.0.0.1
mpdport = $BASE
cachedir = $T/cache
pidfile = $T/cache/pid
logfilename = $T/cache/log
loglevel = 2
checkcontentformat = 1
upnpip = $IP
X
mpd --no-daemon --stderr "$T/mpd.conf" 2> "$T/mpd.log" &
ALL="$!"
for _ in $(seq 50); do (: < /dev/tcp/127.0.0.1/$BASE) 2>/dev/null && break; sleep 0.1; done
upmpdcli -c "$T/up.conf" > "$T/up.log" 2>&1 &
ALL="$! $ALL"
if command -v minidlnad >/dev/null; then
    printf 'port=%s\nmedia_dir=A,%s\nfriendly_name=RondoL2\ndb_dir=%s\nlog_dir=%s\nnotify_interval=60\ninotify=no\n' \
        $((BASE + 1)) "$T/l2" "$T/l2db" "$T/l2db" > "$T/dlna.conf"
    minidlnad -f "$T/dlna.conf" -P "$T/l2db/pid" -S > "$T/dlna.log" 2>&1 &
    ALL="$ALL $!"
fi
if command -v smbd >/dev/null; then
    export CHECK_SMB=$((BASE + 2))
    printf '[global]\nsmb ports=%s\nstate directory=%s\nlock directory=%s\nprivate dir=%s\npid directory=%s\ncache directory=%s\nlog file=%s/log\n' \
        "$CHECK_SMB" "$T/smb" "$T/smb" "$T/smb" "$T/smb" "$T/smb" "$T/smb" > "$T/smb.conf"
    # 它停的時候會叫整組程序一起停，所以自己一組，不然這個腳本也被停掉
    setsid smbd -F -s "$T/smb.conf" > "$T/smb.log" 2>&1 &
    ALL="$ALL $!"
fi
sleep 4

export CHECK_REAL=$IP CHECK_NAME=客廳-$$
cargo test -j2 -p rondo-check --test whole -- --exact real --nocapture || { tail -20 "$T/cache/log" "$T/dlna.log" "$T/smb.log" 2>/dev/null; exit 1; }
