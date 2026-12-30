//! 同一份檢查對模擬的播放機跑，也對真的跑，確定模擬的和真的一樣。
//!
//! 真的那一台由 `tests/lumin-real.sh` 開（upmpdcli + mpd），用環境變數告訴這裡：
//! `LUMIN_REAL` 是 IP、`LUMIN_NAME` 是它的名字、`LUMIN_FILES` 是放 a.flac、b.wav、c.mp3 的資料夾。
//! 沒有設就只跑模擬的。**不要拿別人正在用的播放機跑**：會清掉清單、調音量。

use lumin::fake::{wav, Config, Fake, Files, Like};
use lumin::{ssdp, Error, Player, Status, Track, Transport};
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

struct Song {
    url: String,
    didl: String,
    /// 位元數、取樣率
    want: (u32, u32),
}

fn song(files: &Files, name: &str, mime: &str, bytes: Vec<u8>, want: (u32, u32)) -> Song {
    let size = Some(bytes.len() as u64);
    let url = files.put(name, mime, bytes);
    let t = Track {
        url: url.clone(),
        mime: mime.into(),
        title: format!("曲 & <{name}>"),
        artists: vec!["甲".into(), "乙".into()],
        album: "碟「一」".into(),
        composers: vec!["作曲".into()],
        seconds: Some(6.0),
        size,
        rate: Some(want.1),
        bits: Some(want.0),
        channels: Some(2),
        ..Track::default()
    };
    Song { didl: t.didl(), url, want }
}

/// 等到狀態是這樣。真的那台慢一秒左右，所以不能只問一次
async fn until(p: &Player, what: &str, f: impl Fn(&Status) -> bool) -> Status {
    let end = Instant::now() + Duration::from_secs(12);
    loop {
        let s = p.status().await.unwrap_or_else(|e| panic!("{what}：{e}"));
        if f(&s) {
            return s;
        }
        assert!(Instant::now() < end, "{what}：一直是 {s:?}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

async fn list(p: &Player, want: &[u32]) {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let (_, ids) = p.ids().await.unwrap();
        if ids == want {
            return;
        }
        assert!(Instant::now() < end, "清單是 {ids:?}，應該是 {want:?}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

async fn loud(p: &Player, mute: bool, volume: Option<u32>) {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let (m, v) = (p.mute().await.unwrap(), p.volume().await.unwrap());
        if m == mute && volume.is_none_or(|x| x == v) {
            return;
        }
        assert!(Instant::now() < end, "靜音 {m}、音量 {v}，應該是 {mute}、{volume:?}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

/// 重複與隨機一起開關
async fn modes(p: &Player, on: bool) {
    p.set_repeat(on).await.unwrap();
    p.set_shuffle(on).await.unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while (p.repeat().await.unwrap(), p.shuffle().await.unwrap()) != (on, on) {
        assert!(Instant::now() < end, "重複與隨機沒有變成 {on}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

/// 放一首拿不到的
async fn missing(p: &Player, files: &Files, after: u32) -> u32 {
    let s = song(files, "gone.wav", "audio/wav", Vec::new(), (16, 44100));
    files.remove("gone.wav");
    p.insert(after, &s.url, &s.didl).await.unwrap()
}

/// 兩種脾氣都該成立的
async fn walk(p: &Player, files: &Files, songs: &[Song]) {
    use Transport::*;
    let playing = |s: &Status, id: u32| s.transport == Playing && s.id == Some(id);

    // 上次沒跑完的話可能停在別的來源、開著隨機
    p.use_playlist().await.unwrap();
    modes(p, false).await;
    // Product
    assert!(!p.standby().await.unwrap());
    assert!(p.on_playlist().await.unwrap());
    assert!(!p.use_playlist().await.unwrap());
    let all = p.sources().await.unwrap();
    assert_eq!((all[0].name.as_str(), all[0].kind.as_str(), all[0].visible), ("Playlist", "Playlist", true));

    // 清單與格式
    assert!(p.tracks_max().await.unwrap() >= 100);
    let formats = p.formats().await.unwrap();
    for f in ["audio/flac", "audio/wav", "audio/mpeg"] {
        assert!(formats.iter().any(|x| x == f), "沒有 {f}：{formats:?}");
    }
    p.delete_all().await.unwrap();
    list(p, &[]).await;
    until(p, "清空", |s| s.transport == Stopped && s.id.is_none()).await;
    // 空的時候叫它播：說好，但還是停著
    p.play().await.unwrap();
    until(p, "空的", |s| s.transport == Stopped).await;
    assert!(matches!(p.seek(1).await, Err(Error::Upnp { .. })));
    for e in [p.seek_id(999_999).await, p.delete(999_999).await, p.read(999_999).await.map(drop)] {
        assert!(matches!(e, Err(Error::Upnp { .. })), "{e:?}");
    }
    assert_eq!(p.read_list(&[999_999]).await.unwrap(), []);

    // 插入：每一首的編號不同；從前面插的在最前面
    let mut ids = Vec::new();
    for s in &songs[1..] {
        ids.push(p.insert(ids.last().copied().unwrap_or(0), &s.url, &s.didl).await.unwrap());
    }
    ids.insert(0, p.insert(0, &songs[0].url, &songs[0].didl).await.unwrap());
    list(p, &ids).await;
    assert!(!ids.contains(&0));
    assert_eq!(p.status().await.unwrap().transport, Stopped, "放進去不會自己播");
    // 放進去的字原樣拿得回來
    let back = p.read_list(&ids).await.unwrap();
    assert_eq!(back.len(), ids.len());
    for ((b, s), id) in back.iter().zip(songs).zip(&ids) {
        assert_eq!((b.id, &b.uri), (*id, &s.url));
        // upmpdcli 偶爾弄丟我們給的 DIDL，自己用 mpd 知道的做一份，只剩這幾項
        let (got, gave) = (Track::read(&b.metadata).unwrap(), Track::read(&s.didl).unwrap());
        assert_eq!((got.url, got.title, got.album), (gave.url, gave.title, gave.album));
        assert_eq!(p.read(*id).await.unwrap().uri, b.uri);
    }

    // 播，每一首的格式都對
    p.seek_id(ids[0]).await.unwrap();
    for (s, id) in songs.iter().zip(&ids) {
        until(p, "播", |x| playing(x, *id) && x.duration >= 5).await;
        let end = Instant::now() + Duration::from_secs(3);
        loop {
            let d = p.details().await.unwrap();
            // 真的那台換歌後的第一秒還是 0；WAV 的位元率一直是 0
            if (d.bits, d.rate) == s.want && d.duration >= 5 {
                break;
            }
            assert!(Instant::now() < end, "{d:?}，應該是 {:?}", s.want);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if *id != ids[ids.len() - 1] {
            p.next().await.unwrap();
        }
    }

    // 跳、暫停、繼續
    let last = ids[ids.len() - 1];
    p.seek_id(ids[0]).await.unwrap();
    until(p, "第一首", |s| playing(s, ids[0]) && s.duration > 0).await;
    p.seek(3).await.unwrap();
    until(p, "跳到 3 秒", |s| playing(s, ids[0]) && (3..5).contains(&s.seconds)).await;
    p.pause().await.unwrap();
    let at = until(p, "暫停", |s| s.transport == Paused).await;
    assert_eq!(at.id, Some(ids[0]));
    let at = until(p, "暫停的秒數", |s| s.seconds >= 3).await.seconds;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let s = p.status().await.unwrap();
    assert!(s.transport == Paused && s.seconds.abs_diff(at) <= 1, "暫停了還在走：{at} → {s:?}");
    p.play().await.unwrap();
    until(p, "繼續", |s| playing(s, ids[0])).await;
    // 播到結尾自己接下一首，一直播到第二首走了一秒
    p.seek(5).await.unwrap();
    until(p, "接下一首", |s| playing(s, ids[1])).await;
    until(p, "第二首在走", |s| playing(s, ids[1]) && s.seconds >= 1).await;
    p.previous().await.unwrap();
    until(p, "上一首", |s| playing(s, ids[0])).await;
    // 第一首的上一首是它自己
    p.previous().await.unwrap();
    until(p, "再上一首", |s| playing(s, ids[0])).await;

    // 播著的時候改清單，正在播的不中斷
    let more = p.insert(ids[0], &songs[0].url, &songs[0].didl).await.unwrap();
    list(p, &[&[ids[0], more], &ids[1..]].concat()).await;
    p.delete(more).await.unwrap();
    list(p, &ids).await;
    assert_eq!(p.status().await.unwrap().id, Some(ids[0]));

    // 停下來，再播是同一首
    p.stop().await.unwrap();
    until(p, "停", |s| s.transport == Stopped && s.id == Some(ids[0])).await;
    p.play().await.unwrap();
    until(p, "再播", |s| playing(s, ids[0])).await;

    // 從拿不到的開始播，會跳過（upmpdcli 有時說播了、有時說錯誤）
    let gone = missing(p, files, ids[0]).await;
    let _ = p.seek_id(gone).await;
    until(p, "跳過拿不到的", |s| playing(s, ids[1])).await;
    p.delete(gone).await.unwrap();

    // 最後一首播完就停
    p.seek_id(last).await.unwrap();
    until(p, "最後一首", |s| playing(s, last) && s.duration > 0).await;
    p.seek(5).await.unwrap();
    until(p, "播完", |s| s.transport == Stopped && s.seconds == 0).await;
    assert!(matches!(p.seek(1).await, Err(Error::Upnp { .. })), "停著不能跳");
    list(p, &ids).await;
    p.play().await.unwrap();
    until(p, "從第一首再來", |s| playing(s, ids[0])).await;

    // 重複與隨機
    modes(p, true).await;
    modes(p, false).await;

    // 播著的時候清空
    p.delete_all().await.unwrap();
    until(p, "清空", |s| s.transport == Stopped && s.id.is_none()).await;
    list(p, &[]).await;

    // 音量
    let r = p.volume_range().await.unwrap();
    assert!(r.max > 0 && r.unity > 0 && r.steps > 0, "{r:?}");
    let was = p.volume().await.unwrap();
    // 先解除靜音再設，見 set_volume 的說明
    p.set_mute(false).await.unwrap();
    p.set_volume(20).await.unwrap();
    loud(p, false, Some(20)).await;
    p.set_mute(true).await.unwrap();
    loud(p, true, None).await;
    p.set_mute(false).await.unwrap();
    loud(p, false, Some(20)).await;
    p.set_volume(was).await.unwrap();

    // 待機
    p.power(false).await.unwrap();
    assert!(p.standby().await.unwrap());
    p.power(true).await.unwrap();
    assert!(!p.standby().await.unwrap());
}

/// 只有 upmpdcli 這樣的：模擬機的 `Like::Upmpdcli` 也要一樣
async fn quirks(p: &Player, files: &Files, songs: &[Song]) {
    use Transport::*;
    p.delete_all().await.unwrap();
    until(p, "清空", |s| s.transport == Stopped && s.id.is_none()).await;
    let one = async |after| p.insert(after, &songs[0].url, &songs[0].didl).await.unwrap();
    let a = one(0).await;
    let c = one(a).await;
    // 沒有的編號：放最後
    let d = one(999_999).await;
    list(p, &[a, c, d]).await;
    assert_eq!(p.status().await.unwrap().id, None);
    // DIDL 裡的網址要和 Uri 相同（upmpdcli 開 checkcontentformat 時）
    assert!(matches!(p.insert(0, "http://192.0.2.9/other", &songs[0].didl).await, Err(Error::Upnp { .. })));
    // 權杖反過來
    let (token, _) = p.ids().await.unwrap();
    assert!(p.changed(token).await.unwrap());
    // 刪掉正在播的就停，沒有現在這一首
    p.seek_id(c).await.unwrap();
    until(p, "播", |s| s.transport == Playing && s.id == Some(c)).await;
    p.delete(c).await.unwrap();
    until(p, "刪掉在播的", |s| s.transport == Stopped && s.id.is_none()).await;
    // 播著的時候下一首拿不到：這一首播完就停住，不會跳過
    let gone = missing(p, files, a).await;
    p.seek_id(a).await.unwrap();
    until(p, "播", |s| s.transport == Playing && s.id == Some(a) && s.duration > 0).await;
    p.seek(4).await.unwrap();
    // 編號多半是播完的那首，偶爾沒有
    until(p, "停住", |s| s.transport == Stopped && s.id.is_none_or(|id| id == a) && s.seconds == 0).await;
    p.delete(gone).await.unwrap();
    // 在播又叫它播，沒事
    p.seek_id(a).await.unwrap();
    until(p, "播", |s| s.transport == Playing && s.id == Some(a) && s.duration > 0).await;
    p.seek(2).await.unwrap();
    p.play().await.unwrap();
    until(p, "還在 2 秒", |s| s.seconds >= 2).await;
    // 暫停時跳，還是暫停
    p.pause().await.unwrap();
    until(p, "暫停", |s| s.transport == Paused).await;
    p.seek(4).await.unwrap();
    until(p, "暫停在 4 秒", |s| s.transport == Paused && s.seconds == 4).await;
    p.play().await.unwrap();
    until(p, "繼續", |s| s.transport == Playing).await;
    // 換到收音機再回來：編號全部重來，自己接著播
    p.set_source(1).await.unwrap();
    assert_eq!(p.id().await.unwrap_err().code(), Some(409));
    until(p, "換到收音機", |s| s.transport == Stopped && s.id.is_none()).await;
    assert!(p.use_playlist().await.unwrap());
    let end = Instant::now() + Duration::from_secs(5);
    let now = loop {
        let (_, now) = p.ids().await.unwrap();
        if now.len() == 2 && !now.contains(&a) && !now.contains(&d) {
            break now;
        }
        assert!(Instant::now() < end, "{now:?}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    };
    until(p, "回來接著播", |s| s.transport == Playing && s.id == Some(now[0])).await;
    // 靜音時音量是 0；超過上限算上限
    p.set_mute(true).await.unwrap();
    loud(p, true, Some(0)).await;
    p.set_mute(false).await.unwrap();
    p.set_volume(500).await.unwrap();
    loud(p, false, Some(p.volume_range().await.unwrap().max)).await;
    p.delete_all().await.unwrap();
}

fn waves(files: &Files) -> Vec<Song> {
    [("a.wav", 440.0, 44100), ("b.wav", 550.0, 48000), ("c.wav", 660.0, 8000)]
        .map(|(n, hz, rate)| song(files, n, "audio/wav", wav(6.0, rate, hz), (16, rate)))
        .into()
}

/// 三倍速；`lag` 是像真的那樣慢一點才看得到
async fn pretend(like: Like, lag: u64) {
    let fake = Fake::start(Config { like, speed: 3.0, lag: Duration::from_millis(lag), ..Config::default() }).unwrap();
    let files = Files::start(Ipv4Addr::LOCALHOST).unwrap();
    let songs = waves(&files);
    let p = fake.player().await.unwrap();
    walk(&p, &files, &songs).await;
    if like == Like::Upmpdcli {
        quirks(&p, &files, &songs).await;
    }
}

#[tokio::test]
async fn like_upmpdcli() {
    pretend(Like::Upmpdcli, 0).await;
}

#[tokio::test]
async fn like_upmpdcli_late() {
    pretend(Like::Upmpdcli, 300).await;
}

#[tokio::test]
async fn like_openhome() {
    pretend(Like::OpenHome, 0).await;
}

#[tokio::test]
async fn like_openhome_late() {
    pretend(Like::OpenHome, 300).await;
}

#[tokio::test]
async fn real() {
    let Ok(ip) = std::env::var("LUMIN_REAL") else {
        println!("沒有設 LUMIN_REAL，略過真的播放機（見 tests/lumin-real.sh）");
        return;
    };
    let name = std::env::var("LUMIN_NAME").unwrap();
    let dir = std::env::var("LUMIN_FILES").unwrap();
    // 三種找法都找得到同一台
    let found = ssdp::find(&ssdp::Search::default()).await;
    let one = found.iter().find(|d| d.name == name).unwrap_or_else(|| panic!("找不到：{found:?}"));
    println!("找到 {one:#?}");
    assert_eq!(found.iter().filter(|d| d.udn == one.udn).count(), 1);
    assert_eq!(&ssdp::at(&ip, &ssdp::Search::default()).await.unwrap(), one);
    assert_eq!(&ssdp::at(&one.location.to_string(), &ssdp::Search::default()).await.unwrap(), one);
    assert_eq!(ssdp::again(&one.udn, None, &ssdp::Search::default()).await.as_ref(), Some(one));

    let p = Player::new(one.clone());
    let files = Files::start(ip.parse().unwrap()).unwrap();
    let read = |n: &str| std::fs::read(format!("{dir}/{n}")).unwrap();
    // 位元數：upmpdcli 說的是 DIDL 寫的，取樣率是 mpd 解出來的
    let songs = [
        song(&files, "a.flac", "audio/flac", read("a.flac"), (24, 96000)),
        song(&files, "b.wav", "audio/wav", read("b.wav"), (16, 48000)),
        song(&files, "c.mp3", "audio/mpeg", read("c.mp3"), (16, 44100)),
    ];
    walk(&p, &files, &songs).await;
    quirks(&p, &files, &songs).await;
    let served = files.served();
    println!("拿檔 {} 次，用 Range 的 {:?}", served.len(), served.iter().filter_map(|s| s.range.as_deref()).collect::<Vec<_>>());
    for s in &songs {
        println!("{} 說 {:?}", s.url, s.want);
    }
}
