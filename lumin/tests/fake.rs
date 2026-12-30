//! 模擬機的毛病都真的會發生，而且協定層不會因此卡住或看錯。

use lumin::fake::{wav, Asleep, Config, Fake, Files, Halt, Like, Other};
use lumin::{ssdp, Error, Player, Track, Transport};
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

const LONG: Duration = Duration::from_secs(5);

struct Room {
    fake: Fake,
    p: Player,
    files: Files,
    songs: Vec<(String, Vec<u8>)>,
}

fn didl(url: &str, mime: &str, seconds: f64) -> String {
    Track { url: url.into(), mime: mime.into(), title: url.into(), seconds: Some(seconds), ..Track::default() }.didl()
}

/// 三首各十秒的，五十倍速：一首 0.2 秒
async fn room(cfg: Config) -> Room {
    open(Config { speed: 50.0, ..cfg }).await
}

/// 照 `cfg` 的倍率
async fn open(cfg: Config) -> Room {
    let fake = Fake::start(cfg).unwrap();
    let files = Files::start(Ipv4Addr::LOCALHOST).unwrap();
    let songs = (0..3).map(|i| {
        let b = wav(10.0, 8000, 300.0 + i as f64);
        (files.put(&format!("{i}.wav"), "audio/wav", b.clone()), b)
    });
    let songs = songs.collect();
    let p = fake.player().await.unwrap();
    Room { fake, p, files, songs }
}

impl Room {
    async fn fill(&self) -> Vec<u32> {
        let mut ids = vec![0];
        for (url, _) in &self.songs {
            ids.push(self.p.insert(ids[ids.len() - 1], url, &didl(url, "audio/wav", 10.0)).await.unwrap());
        }
        ids.split_off(1)
    }

    async fn stopped(&self) {
        assert!(self.fake.until(LONG, |n| n.transport == Transport::Stopped).await, "{:?}", self.fake.now());
    }
}

#[tokio::test]
async fn plays_through() {
    for like in Like::ALL {
        let r = room(Config { like, ..Config::default() }).await;
        let ids = r.fill().await;
        let t = Instant::now();
        r.p.play().await.unwrap();
        assert!(r.fake.until(LONG, |n| n.id == Some(ids[2])).await);
        r.stopped().await;
        // 五十倍速的 30 秒大約 0.6 秒
        assert!(t.elapsed() > Duration::from_millis(550) && t.elapsed() < Duration::from_secs(4), "{:?}", t.elapsed());
        let played = r.fake.played();
        assert_eq!(played.iter().map(|p| (p.id, p.ended, p.seconds.round())).collect::<Vec<_>>(), ids.iter().map(|i| (*i, true, 10.0)).collect::<Vec<_>>());
        // 檔案一個位元組都沒有少，而且每首只拿一次、帶 Range
        for (url, bytes) in &r.songs {
            assert_eq!(r.fake.body(url).as_ref(), Some(bytes));
        }
        let got = r.fake.fetches();
        assert_eq!(got.len(), 3);
        assert!(got.iter().all(|f| f.range == "bytes=0-" && f.status == 206 && f.content_type == "audio/wav"));
        // 預抓：第二首是在第一首播完之前拿的
        assert_eq!(r.files.served().len(), 3);
        assert_eq!(r.fake.now().id, if like == Like::OpenHome { Some(ids[0]) } else { None });
        assert_eq!((r.fake.count("SetVolume"), r.fake.count("SetMute"), r.fake.count("Insert")), (0, 0, 3));
        assert_eq!(r.fake.calls().last().unwrap().action, "Play");
    }
}



#[tokio::test]
async fn stops_after_each() {
    let r = room(Config::default()).await;
    let ids = r.fill().await;
    for (how, id, second) in [(Halt::End, Some(0), 10), (Halt::Start, Some(0), 0), (Halt::Next, Some(1), 0), (Halt::First, Some(0), 0), (Halt::Blank, None, 0)] {
        r.fake.faults(|f| f.halt = Some(how));
        r.p.seek_id(ids[0]).await.unwrap();
        r.stopped().await;
        let s = r.p.status().await.unwrap();
        assert_eq!((s.transport, s.id, s.seconds), (Transport::Stopped, id.map(|i: usize| ids[i]), second), "{how:?}");
        assert_eq!(r.p.ids().await.unwrap().1, ids);
    }
    // 好了就接著播
    r.fake.faults(|f| f.halt = None);
    r.p.seek_id(ids[0]).await.unwrap();
    assert!(r.fake.until(LONG, |n| n.id == Some(ids[1])).await);
}

#[tokio::test]
async fn refuses_then_returns() {
    let r = open(Config { ..Config::default() }).await;
    let ids = r.fill().await;
    r.p.play().await.unwrap();
    assert!(r.fake.until(LONG, |n| n.transport == Transport::Playing).await);
    r.fake.refuse(Duration::from_millis(150));
    let e = r.p.status().await.unwrap_err();
    assert!(e.lost(), "{e}");
    assert_eq!(ssdp::find(&r.fake.search()).await.len(), 1, "回來之後找得到");
    // 音樂沒有停，清單也在
    let s = r.p.status().await.unwrap();
    assert_eq!((s.transport, s.id), (Transport::Playing, Some(ids[0])));
}

#[tokio::test]
async fn reboots() {
    let r = room(Config::default()).await;
    r.fill().await;
    r.p.play().await.unwrap();
    r.p.set_volume(33).await.unwrap();
    let before = r.p.device.clone();
    r.fake.reboot(Duration::from_millis(100), true);
    assert!(r.p.status().await.unwrap_err().lost());
    // 換了埠，用 udn 找得回來
    let d = ssdp::again(&before.udn, Some(&before.location), &r.fake.search()).await.unwrap();
    assert!(d.udn == before.udn && d.location != before.location);
    let p = Player::new(d);
    assert_eq!(p.ids().await.unwrap(), (0, vec![]));
    assert_eq!((p.status().await.unwrap().transport, p.volume().await.unwrap()), (Transport::Stopped, 33));
    let (url, _) = &r.songs[0];
    assert_eq!(p.insert(0, url, &didl(url, "audio/wav", 10.0)).await.unwrap(), 1, "編號從頭來");
    // 沒換埠的話，上次的網址直接就好
    r.fake.reboot(Duration::ZERO, false);
    let last = p.device.location.clone();
    let mut found = None;
    for _ in 0..20 {
        found = ssdp::again(&before.udn, Some(&last), &r.fake.search()).await;
        if found.is_some() {
            break;
        }
    }
    assert_eq!(found.unwrap().location, last);
}

#[tokio::test]
async fn slow_and_lost() {
    let r = room(Config::default()).await;
    r.fake.faults(|f| f.slow = Duration::from_millis(500));
    let quick = r.p.clone().wait(Duration::from_millis(150));
    assert_eq!(quick.play().await, Err(Error::Timeout));
    assert!(r.p.volume().await.is_ok());
    // 做了但沒回答：插入兩次就會變兩首，所以要先看清單
    r.fake.faults(|f| (f.slow, f.lost) = (Duration::ZERO, 1));
    let (url, _) = &r.songs[0];
    let e = r.p.insert(0, url, &didl(url, "audio/wav", 10.0)).await.unwrap_err();
    assert!(e.lost(), "{e}");
    assert_eq!(r.p.ids().await.unwrap().1.len(), 1);
}

#[tokio::test]
async fn small_list_and_formats() {
    for (like, full, none) in [(Like::Upmpdcli, 501, 501), (Like::OpenHome, 801, 800)] {
        let r = room(Config { like, ..Config::default() }).await;
        r.fake.faults(|f| {
            f.tracks_max = Some(2);
            f.reject = vec!["audio/flac".into()];
        });
        assert_eq!(r.p.tracks_max().await.unwrap(), 2);
        assert!(!r.p.formats().await.unwrap().contains(&"audio/flac".to_owned()));
        let (url, _) = &r.songs[0];
        assert_eq!(r.p.insert(0, url, &didl(url, "audio/flac", 1.0)).await.unwrap_err().code(), Some(501));
        for _ in 0..2 {
            r.p.insert(0, url, &didl(url, "audio/wav", 1.0)).await.unwrap();
        }
        assert_eq!(r.p.insert(0, url, &didl(url, "audio/wav", 1.0)).await.unwrap_err().code(), Some(full));
        assert_eq!(r.p.delete(99).await.unwrap_err().code(), Some(none));
    }
}

#[tokio::test]
async fn others_step_in() {
    let r = open(Config { ..Config::default() }).await;
    let ids = r.fill().await;
    r.p.play().await.unwrap();
    r.fake.forget();
    let (url, _) = &r.songs[2];
    r.fake.others(Other::Play(ids[1]));
    assert_eq!(r.p.id().await.unwrap(), Some(ids[1]));
    r.fake.others(Other::Pause);
    assert_eq!(r.p.transport().await.unwrap(), Transport::Paused);
    r.fake.others(Other::Seek(7));
    assert_eq!(r.p.time().await.unwrap().seconds, 7);
    r.fake.others(Other::Volume(5));
    assert_eq!(r.p.volume().await.unwrap(), 5);
    r.fake.others(Other::Clear);
    r.fake.others(Other::Add { uri: url.clone(), didl: didl(url, "audio/wav", 10.0) });
    let (_, now) = r.p.ids().await.unwrap();
    assert!(now.len() == 1 && !ids.contains(&now[0]));
    r.fake.others(Other::Source(1));
    assert!(!r.p.on_playlist().await.unwrap());
    assert!(r.p.use_playlist().await.unwrap());
    // 別人做的不算在收到的動作裡
    assert_eq!(r.fake.count("SetSourceIndex"), 1);
    assert_eq!(r.fake.count("DeleteAll") + r.fake.count("Pause") + r.fake.count("SetVolume"), 0);
}

#[tokio::test]
async fn no_volume() {
    let r = room(Config { volume: false, ..Config::default() }).await;
    assert!(!r.p.has("Volume") && r.p.has("Playlist"));
    assert_eq!(r.p.volume().await.unwrap_err(), Error::Missing("Volume"));
    assert_eq!(r.p.set_volume(1).await.unwrap_err(), Error::Missing("Volume"));
    assert_eq!(r.p.mute().await.unwrap_err(), Error::Missing("Volume"));
    r.fill().await;
    r.p.play().await.unwrap();
    r.stopped().await;
}

#[tokio::test]
async fn standby() {
    let r = room(Config { standby: true, ..Config::default() }).await;
    let ids = r.fill().await;
    r.fake.faults(|f| f.asleep = Asleep::Fails);
    assert_eq!(r.p.seek_id(ids[0]).await.unwrap_err().code(), Some(501));
    r.fake.faults(|f| f.asleep = Asleep::Silent);
    r.p.play().await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(r.p.transport().await.unwrap(), Transport::Stopped);
    // OpenHome 的不理，就改用 UDP 指令
    r.fake.faults(|f| f.deaf = true);
    r.p.power(true).await.unwrap();
    assert!(!r.fake.now().standby && r.fake.count("Wake") >= 1 && r.fake.count("SetStandby") == 1);
    // 已經醒著就什麼都不送
    r.fake.forget();
    r.p.power(true).await.unwrap();
    assert_eq!((r.fake.count("Wake"), r.fake.count("SetStandby")), (0, 0));
    // 正常的不用 UDP
    r.fake.faults(|f| f.deaf = false);
    r.p.power(false).await.unwrap();
    assert!(r.fake.now().standby && r.fake.count("Standby") >= 1);
    assert!(r.fake.calls().iter().all(|c| c.service != "remote"));
    r.p.power(true).await.unwrap();
    r.p.play().await.unwrap();
    assert!(r.fake.until(LONG, |n| n.transport == Transport::Playing).await);
}

#[tokio::test]
async fn seeks_and_starves() {
    // 一首 100 秒、1.6 MB，伺服器每秒只給 800 KB；播放機只多拿 64 KB
    let r = open(Config { buffer: Some(64 * 1024), ..Config::default() }).await;
    let bytes = wav(100.0, 8000, 440.0);
    let url = r.files.put("long.wav", "audio/wav", bytes.clone());
    let id = r.p.insert(0, &url, &didl(&url, "audio/wav", 100.0)).await.unwrap();
    r.p.seek_id(id).await.unwrap();
    assert!(r.fake.until(LONG, |n| n.transport == Transport::Playing && n.seconds > 0.2).await);
    assert!(r.fake.fetches()[0].body.len() < 300_000, "沒有整首先拿完");
    // 跳到還沒拿的地方：從那裡用 Range 接著拿，內容對得上
    r.p.seek(60).await.unwrap();
    assert!(r.fake.until(LONG, |n| n.transport == Transport::Playing && n.seconds > 60.1).await, "{:?}", r.fake.now());
    let f = r.fake.fetches().pop().unwrap();
    assert!(f.from > bytes.len() as u64 / 2 && f.range == format!("bytes={}-", f.from) && f.status == 206);
    assert_eq!(f.body, bytes[f.from as usize..][..f.body.len()]);
    assert_eq!(r.p.details().await.unwrap().rate, 8000);
    // 跟不上就是等資料，不是停了
    r.files.limit(Some(100_000));
    r.fake.config(|c| c.speed = 100.0);
    r.p.seek(0).await.unwrap();
    assert!(r.fake.until(LONG, |n| n.transport == Transport::Buffering && n.seconds > 1.0).await, "{:?}", r.fake.now());
    assert_eq!(r.p.transport().await.unwrap(), Transport::Buffering);
}

#[tokio::test]
async fn lags_like_the_real_one() {
    let r = open(Config { lag: Duration::from_millis(400), ..Config::default() }).await;
    let ids = r.fill().await;
    r.p.play().await.unwrap();
    assert!(r.fake.until(LONG, |n| n.transport == Transport::Playing).await);
    assert_eq!(r.p.transport().await.unwrap(), Transport::Stopped);
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(r.p.status().await.unwrap().transport, Transport::Playing);
    r.p.pause().await.unwrap();
    r.p.delete(ids[2]).await.unwrap();
    assert_eq!((r.p.transport().await.unwrap(), r.p.ids().await.unwrap().1), (Transport::Playing, ids.clone()));
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!((r.p.transport().await.unwrap(), r.p.ids().await.unwrap().1), (Transport::Paused, ids[..2].to_vec()));
}

#[tokio::test]
async fn many_at_once() {
    let rooms = [room(Config { name: "一".into(), ..Config::default() }).await, room(Config { name: "二 <&>".into(), chunked: false, ..Config::default() }).await];
    assert_ne!(rooms[0].fake.url(), rooms[1].fake.url());
    assert_ne!(rooms[0].fake.udn(), rooms[1].fake.udn());
    let found = ssdp::find(&rooms[1].fake.search()).await;
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].name.as_str(), found[0].udn.as_str()), ("二 <&>", rooms[1].fake.udn()));
    rooms[0].fill().await;
    assert_eq!(rooms[1].p.ids().await.unwrap().1, []);
    // 關掉就真的關了
    let [a, b] = rooms;
    drop(a.fake);
    assert!(a.p.status().await.unwrap_err().lost());
    assert!(b.p.status().await.is_ok());
}

#[tokio::test]
async fn strict_about_arguments() {
    let r = room(Config::default()).await;
    let bad = r.p.call("Playlist", "Insert", &[("Uri", "x"), ("AfterId", "0"), ("Metadata", "")]).await;
    assert_eq!(bad.unwrap_err().code(), Some(402));
    assert_eq!(r.p.call("Playlist", "SeekId", &[("Value", "-3")]).await.unwrap_err().code(), Some(402));
    assert_eq!(r.p.call("Playlist", "Explode", &[]).await.unwrap_err().code(), Some(401));
}

#[tokio::test]
async fn repeat_and_shuffle() {
    let r = room(Config::default()).await;
    let ids = r.fill().await;
    r.p.set_repeat(true).await.unwrap();
    r.p.seek_id(ids[2]).await.unwrap();
    assert!(r.fake.until(LONG, |n| n.id == Some(ids[0])).await, "重複會回到第一首");
    r.p.set_shuffle(true).await.unwrap();
    assert!(r.p.repeat().await.unwrap() && r.p.shuffle().await.unwrap());
    let n = r.fake.played().len();
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(r.fake.played().len() > n + 1, "隨機也一直播");
}
