//! 電台不播的歌、專輯與人物：只管 Rondo 自己挑的歌；記錄跟著檔案、專輯與人物走，隨時找得回來。
mod common;
#[path = "common/server.rs"]
mod server;
use common::{at, wav};
use rondo_core::radio::{self, Index, Profile, Seed, Taste};
use rondo_core::sync::{self, Options};
use rondo_core::{browse, daily, discs, edit, editions, export, library as lib, mute, playlist as pl, tidy, undo};
use rusqlite::Connection;
use serde_json::{json, Value};
use server::{until, Rig};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;

const EVER: f64 = f64::MAX;

struct Home { _tmp: tempfile::TempDir, data: PathBuf, root: PathBuf }

impl Home {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let (data, root) = (tmp.path().join("資料"), tmp.path().join("音樂"));
        fs::create_dir_all(data.join("covers")).unwrap();
        Self { _tmp: tmp, data, root }
    }
    fn song(&self, path: &str, title: &str, artist: &str, album: &str, sec: f64) {
        wav(&self.root.join(path), sec, (sec * 10.0) as u8, &[("title", title), ("artist", artist), ("album", album)]);
    }
    /// 一張一般的專輯與一張廣播劇，演出者不同。
    fn two() -> Self {
        let h = Self::new();
        for i in 1..=3 {
            h.song(&format!("歌/{i}.wav"), &format!("歌{i}"), "田中理惠", "專輯", 1.0 + f64::from(i) * 0.1);
            h.song(&format!("劇/{i}.wav"), &format!("劇{i}"), "水樹奈々", "ドラマ", 2.0 + f64::from(i) * 0.1);
        }
        h.scan();
        h
    }
    fn db(&self) -> Connection { lib::connect(&self.data.join("library.db")).unwrap() }
    fn roots(&self) -> [String; 1] { [self.root.to_str().unwrap().into()] }
    fn scan(&self) { sync::scan(&self.data.join("library.db"), &self.data.join("covers"), &self.roots(), &Options::default()).unwrap(); pl::relink(&self.db()).unwrap(); }
    fn redo(&self, hit: &HashSet<i64>) { sync::redo(&self.data.join("library.db"), &self.data.join("covers"), &self.roots(), hit, &Options::default()).unwrap(); }
    fn one(&self, sql: &str) -> i64 { self.db().query_row(sql, [], |r| r.get(0)).unwrap_or_else(|e| panic!("{sql}：{e}")) }
    fn id(&self, path: &str) -> i64 { self.db().query_row("SELECT id FROM files WHERE path=?", [at(&self.root, path).to_str().unwrap()], |r| r.get(0)).unwrap() }
    fn album(&self, path: &str) -> i64 { self.one(&format!("SELECT album_id FROM tracks WHERE id={}", self.id(path))) }
    /// 電台不選的歌名。
    fn off(&self) -> Vec<String> {
        let (db, mut v) = (self.db(), Vec::new());
        for id in mute::tracks(&db, EVER).unwrap() {
            v.push(db.query_row("SELECT title FROM tracks WHERE id=?", [id], |r| r.get::<_, String>(0)).unwrap());
        }
        v.sort();
        v
    }
    /// 清單上的名稱：歌、專輯、人物。
    fn list(&self) -> [Vec<String>; 3] {
        let v = mute::view(&self.db()).unwrap();
        ["songs", "albums", "people"].map(|k| v[k].as_array().unwrap().iter().map(|x| x["name"].as_str().unwrap().to_string()).collect())
    }
}

fn s(l: &[&str]) -> Vec<String> { l.iter().map(|x| x.to_string()).collect() }

/// 歌、專輯與人物各設一個，檔案改名、搬資料夾、專輯改名、整個重建之後都還在；取消就什麼都不留。
#[test]
fn marks_follow_files_albums_and_people() {
    let h = Home::two();
    h.song("別/1.wav", "別的", "別人", "別張", 3.0);
    h.scan();
    let db = h.db();
    assert!(!mute::set(&db, "album", 9999, true).unwrap() && !mute::set(&db, "person", 9999, true).unwrap() && !mute::set(&db, "track", 9999, true).unwrap());
    assert!(mute::set(&db, "track", h.id("歌/1.wav"), true).unwrap());
    assert!(mute::set(&db, "album", h.album("劇/1.wav"), true).unwrap());
    assert!(mute::set(&db, "person", h.one("SELECT id FROM people WHERE name='別人'"), true).unwrap());
    let want = || {
        assert_eq!(h.off(), s(&["別的", "劇1", "劇2", "劇3", "歌1"]));
        assert_eq!(h.list(), [s(&["歌1"]), s(&["ドラマ"]), s(&["別人"])]);
    };
    want();
    fs::rename(h.root.join("歌/1.wav"), h.root.join("歌/改名.wav")).unwrap();
    fs::rename(h.root.join("劇"), h.root.join("搬走的")).unwrap();
    h.scan();
    want();
    // 整張改名：專輯的鍵換了；復原也一樣
    let ids: Vec<i64> = (1..=3).map(|i| h.id(&format!("搬走的/{i}.wav"))).collect();
    let (hit, batch) = edit::change(&mut h.db(), "track", &ids, json!({"album": "新的名稱"}).as_object().unwrap()).unwrap();
    h.redo(&hit);
    assert_eq!(h.list()[1], s(&["新的名稱"]));
    assert_eq!(h.off(), s(&["別的", "劇1", "劇2", "劇3", "歌1"]));
    h.redo(&undo::run(&mut h.db(), batch.unwrap(), &h.roots()).unwrap().hit);
    want();
    lib::rebuild(&mut h.db(), &h.roots()).unwrap();
    want();
    // 先複製、後刪除：接到剩下的那份
    fs::create_dir(h.root.join("副本")).unwrap();
    for i in 1..=3 { fs::copy(h.root.join(format!("搬走的/{i}.wav")), h.root.join(format!("副本/{i}.wav"))).unwrap(); }
    h.scan();
    fs::remove_dir_all(h.root.join("搬走的")).unwrap();
    h.scan();
    want();
    // 檔案不見時不列，回來還在
    fs::rename(h.root.join("副本"), h._tmp.path().join("拿走")).unwrap();
    h.scan();
    assert_eq!(h.list()[1], s(&[]));
    fs::rename(h._tmp.path().join("拿走"), h.root.join("回來")).unwrap();
    h.scan();
    want();
    for (kind, id) in [("track", h.id("歌/改名.wav")), ("album", h.album("回來/1.wav")), ("person", h.one("SELECT id FROM people WHERE name='別人'"))] {
        assert!(mute::set(&db, kind, id, false).unwrap());
    }
    assert!(h.off().is_empty() && h.list().concat().is_empty());
    assert_eq!(h.one("SELECT (SELECT COUNT(*) FROM taste)+(SELECT COUNT(*) FROM lb_mute)+(SELECT COUNT(*) FROM lb_mute_who)"), 0);
}

/// 從不播的專輯搬一首出去：另一張不會整張不播，那一首單獨列出來，取消得掉。後來多一首的，照樣整張不播。
#[test]
fn one_song_moved_out_does_not_mute_the_other_album() {
    let h = Home::two();
    let db = h.db();
    mute::set(&db, "album", h.album("劇/1.wav"), true).unwrap();
    let (hit, _) = edit::change(&mut h.db(), "track", &[h.id("劇/1.wav")], json!({"album": "專輯"}).as_object().unwrap()).unwrap();
    h.redo(&hit);
    fs::rename(h.root.join("劇/1.wav"), h.root.join("歌/9.wav")).unwrap();
    h.scan();
    assert_eq!(h.album("歌/9.wav"), h.album("歌/1.wav"));
    assert_eq!((h.off(), h.list()), (s(&["劇1", "劇2", "劇3"]), [s(&["劇1"]), s(&["ドラマ"]), s(&[])]));
    assert!(mute::set(&db, "track", h.id("歌/9.wav"), false).unwrap());
    assert_eq!((h.off(), h.list()), (s(&["劇2", "劇3"]), [s(&[]), s(&["ドラマ"]), s(&[])]));
    h.song("劇/4.wav", "劇4", "水樹奈々", "ドラマ", 4.0);
    h.scan();
    assert_eq!(h.off(), s(&["劇2", "劇3", "劇4"]));
    // 單獨一首的取消，不會把整張也取消
    let one = h.id("劇/2.wav");
    mute::set(&db, "track", one, true).unwrap();
    mute::set(&db, "track", one, false).unwrap();
    assert_eq!((h.off(), h.list()), (s(&["劇2", "劇3", "劇4"]), [s(&[]), s(&["ドラマ"]), s(&[])]));
}

/// 多片套裝算整套、各版本算同一張：從哪一張設、從哪一張取消都一樣；拆開之後每一片都還在。
#[test]
fn box_sets_and_editions_count_as_one() {
    let h = Home::new();
    for (n, (dir, album)) in [("一", "套裝 Disc 1"), ("二", "套裝 Disc 2"), ("三", "套裝 Disc 3"), ("單", "別張")].into_iter().enumerate() {
        for i in 1..=2 { h.song(&format!("{dir}/{i}.wav"), &format!("{dir}{i}"), "甲", album, 1.0 + n as f64 + f64::from(i) * 0.3); }
    }
    h.scan();
    let all = ["一", "二", "三"].map(|d| h.album(&format!("{d}/1.wav")));
    let mut db = h.db();
    let songs = s(&["一1", "一2", "三1", "三2", "二1", "二2"]);
    for how in ["box", "tabs"] {
        editions::change(&mut db, "auto", &all).unwrap();
        if how == "tabs" { editions::change(&mut db, "tabs", &all).unwrap(); }
        for from in all {
            mute::set(&db, "album", from, true).unwrap();
            assert_eq!((h.off(), h.list()[1].len()), (songs.clone(), 1), "{how}");
            let v = mute::view(&db).unwrap();
            let mut ids: Vec<i64> = v["albums"][0]["ids"].as_array().unwrap().iter().map(|i| i.as_i64().unwrap()).collect();
            ids.sort_unstable();
            assert_eq!(ids, { let mut a = all; a.sort_unstable(); a }, "{how}：選單在每一張上都要顯示取消");
            mute::set(&db, "album", all[1], false).unwrap();
            assert!(h.off().is_empty(), "{how}");
        }
        mute::set(&db, "album", all[2], true).unwrap();
        editions::change(&mut db, if how == "box" { "apart" } else { "split" }, &all).unwrap();
        assert_eq!((h.off(), h.list()[1].len()), (songs.clone(), 3), "{how}");
        for a in all { mute::set(&db, "album", a, false).unwrap(); }
        assert!(h.off().is_empty());
    }
    // 設好之後才多出來、當上主要版本的那一張也不播，在它上面看得到、取消得掉
    let main = h.album("單/1.wav");
    mute::set(&db, "album", all[0], true).unwrap();
    editions::change(&mut db, "merge", &[main, all[0]]).unwrap();
    editions::change(&mut db, "main", &[main]).unwrap();
    assert!(editions::hidden(&db).unwrap().get(&all[0]) == Some(&main) && h.off() == s(&["一1", "一2", "單1", "單2"]) && h.list()[1] == s(&["別張"]), "{:?} {:?}", h.off(), h.list());
    mute::set(&db, "album", main, false).unwrap();
    assert!(h.off().is_empty() && h.list()[1].is_empty());
    editions::change(&mut db, "split", &[main, all[0]]).unwrap();
    // 合成一張之後再加進來的那一片也算
    mute::set(&db, "album", all[0], true).unwrap();
    let hit = tidy::join(&mut db, &all[..2]).unwrap();
    h.redo(&hit);
    assert!(h.off().len() >= 2);
}

/// 合併到別人時跟著合併，分開後各自照舊；拆成好幾位時每一位都算，取消其中一位不影響其他的。
#[test]
fn people_follow_merges_and_splits() {
    // 角色也是人物：掛著這個角色的歌都算
    let c = Home::new();
    c.song("甲.wav", "角色歌", "真紅(CV:沢城みゆき)", "一", 1.3);
    c.song("乙.wav", "本人的歌", "沢城みゆき", "二", 1.7);
    c.scan();
    mute::set(&c.db(), "person", c.one("SELECT id FROM people WHERE name='真紅'"), true).unwrap();
    assert_eq!((c.off(), c.list()[2].clone()), (s(&["角色歌"]), s(&["真紅"])));
    let h = Home::two();
    let who = |n: &str| h.one(&format!("SELECT id FROM people WHERE name='{n}'"));
    let change = |id: i64, set: Value| { let hit = edit::set(&mut h.db(), "person", &[id], set.as_object().unwrap()).unwrap(); h.redo(&hit); };
    let db = h.db();
    let (a, b) = (who("水樹奈々"), who("田中理惠"));
    mute::set(&db, "person", a, true).unwrap();
    change(a, json!({"merge": b}));
    assert_eq!((h.off().len(), h.list()[2].clone()), (6, s(&["田中理惠"])));
    change(a, json!({"merge": null}));
    assert_eq!((h.off(), h.list()[2].clone()), (s(&["劇1", "劇2", "劇3"]), s(&["水樹奈々"])));
    // 合併時取消，就是真的取消
    change(a, json!({"merge": b}));
    mute::set(&db, "person", b, false).unwrap();
    assert!(h.off().is_empty());
    change(a, json!({"merge": null}));
    assert!(h.off().is_empty());
    mute::set(&db, "person", a, true).unwrap();
    change(a, json!({"split": ["子", "丑"]}));
    let mut l = h.list()[2].clone();
    l.sort();
    assert_eq!(l, s(&["丑", "子"]));
    mute::set(&db, "person", who("子"), false).unwrap();
    assert_eq!((h.off().len(), h.list()[2].clone()), (3, s(&["丑"])));
}

/// 每張三首、共用演出者與作品的音樂庫，沒有真的檔案。
fn library(albums: i64) -> (tempfile::TempDir, Connection) {
    let tmp = tempfile::tempdir().unwrap();
    let mut db = lib::connect(&tmp.path().join("library.db")).unwrap();
    for a in 0..albums {
        for n in 1..=3 {
            let t = json!({"ok": true, "title": format!("曲{a}-{n}"), "album": format!("專輯{a}"), "artist": [format!("演者{}", a % 20)], "composer": [format!("作曲{}", a % 12)], "year": 2000, "track": n, "dur": 240});
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/無/{a:03}/{n}.flac"), t.to_string())).unwrap();
        }
    }
    lib::rebuild(&mut db, &[]).unwrap();
    (tmp, db)
}

/// 電台、每日推薦與很久沒聽都不選；同一天不重算。全部都不播時就停，不會勉強放一首。
#[test]
fn radio_and_daily_never_pick_them() {
    let (_tmp, db) = library(200);
    let one = |sql: &str| db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    let x = Index::build(&db, &HashMap::new()).unwrap();
    let day = daily::midnight(&db).unwrap();
    // 演者7 聽得最多，而且很久沒聽；設定是昨天以前按的
    for _ in 0..5 { db.execute("INSERT INTO plays SELECT path,? FROM tracks WHERE artist='演者7'", [day - 300.0 * 86400.0]).unwrap(); }
    for i in 0..60 { db.execute("INSERT INTO plays SELECT path,? FROM tracks WHERE title=?", rusqlite::params![day - 250.0 * 86400.0 - f64::from(i % 4), format!("曲{}-1", i % 15)]).unwrap(); }
    let of = |sql: &str| lib::ids(&db, sql, vec![]).unwrap().into_iter().collect::<HashSet<i64>>();
    let (person, album, song) = (of("SELECT id FROM tracks WHERE artist='演者7'"), of("SELECT id FROM tracks WHERE album_id=(SELECT album_id FROM tracks WHERE title='曲5-1')"), of("SELECT id FROM tracks WHERE title='曲6-1'"));
    let run = || {
        let mut hit = [0; 3];
        for seed in [Seed::Person(one("SELECT id FROM people WHERE name='演者7'")), Seed::Album(one("SELECT album_id FROM tracks WHERE title='曲5-1'")), Seed::Track(one("SELECT id FROM tracks WHERE title='曲6-1'"))] {
            for luck in 0..8 {
                let (p, mut queue, mut rng) = (Profile::new(&db, &x, seed).unwrap(), Vec::new(), fastrand::Rng::with_seed(luck));
                while queue.len() < 40 {
                    let got = radio::pick(&x, &p, &Taste::load(&db).unwrap(), &queue, &[], 10, &mut rng);
                    assert!(!got.is_empty());
                    queue.extend(got.iter().map(|g| g.0));
                }
                for (n, set) in [&person, &album, &song].iter().enumerate() { hit[n] += queue.iter().filter(|i| set.contains(i)).count(); }
            }
        }
        let (new, old) = daily::today(&db, &x, day).unwrap();
        (hit, [new, old].map(|l| l.iter().filter(|t| person.contains(&t.0) || album.contains(&t.0) || song.contains(&t.0)).count()))
    };
    let before = run();
    assert!(before.0[0] > 0 && before.0[1] > 0 && before.1[1] > 0, "{before:?}");
    mute::set(&db, "person", one("SELECT id FROM people WHERE name='演者7'"), true).unwrap();
    mute::set(&db, "album", one("SELECT album_id FROM tracks WHERE title='曲5-1'"), true).unwrap();
    mute::set(&db, "track", one("SELECT id FROM tracks WHERE title='曲6-1'"), true).unwrap();
    // 今天才按的不重算今天那一批（顯示時才拿掉）；昨天以前按的一開始就不選
    assert_eq!(run().1, before.1);
    db.execute_batch(&format!("UPDATE lb_mute SET at={0}; UPDATE lb_mute_who SET at={0}; UPDATE taste SET at={0}", day - 1.0)).unwrap();
    assert_eq!(run(), ([0; 3], [0; 2]));
    // 出發點是不播的人，取消後又選得到
    mute::set(&db, "person", one("SELECT id FROM people WHERE name='演者7'"), false).unwrap();
    assert!(run().0[0] > 0);

    let (_tmp, db) = library(4);
    let x = Index::build(&db, &HashMap::new()).unwrap();
    let ids = lib::ids(&db, "SELECT id FROM tracks ORDER BY id", vec![]).unwrap();
    let play = |queue: &[i64]| radio::pick(&x, &Profile::new(&db, &x, Seed::Track(ids[0])).unwrap(), &Taste::load(&db).unwrap(), queue, &[], 5, &mut fastrand::Rng::with_seed(1)).iter().map(|g| g.0).collect::<Vec<_>>();
    // 只剩一張可以播：放過了還是接得下去，但不會選到別的
    for i in &ids[3..] { mute::set(&db, "track", *i, true).unwrap(); }
    let mut queue = vec![ids[0]];
    for _ in 0..8 {
        let got = play(&queue);
        assert!(!got.is_empty() && got.iter().all(|i| ids[..3].contains(i)), "{queue:?} {got:?}");
        queue.extend(got);
    }
    for i in &ids[..3] { mute::set(&db, "track", *i, true).unwrap(); }
    assert!(play(&[]).is_empty());
}

/// 正在播的電台：後面由電台選的馬上拿掉，正在播的與自己加的不動；自己點來播、整張播、隨機播放都不受影響。
#[tokio::test]
async fn the_queue_drops_what_the_radio_picked() {
    // 要有真的檔案：讀不到的會一直往後跳。第一首夠長，測完之前不會換歌
    let h = Home::new();
    for (a, n) in (0..60).flat_map(|a| (1..=3).map(move |n| (a, n))) {
        wav(&h.root.join(format!("{a}/{n}.wav")), if (a, n) == (0, 1) { 300.0 } else { 1.0 }, (a * 3 + n) as u8, &[("title", &format!("曲{a}-{n}")), ("album", &format!("專輯{a}")), ("artist", &format!("演者{}", a % 20)), ("composer", &format!("作曲{}", a % 12))]);
    }
    h.scan();
    let Some(r) = Rig::new(&h.data, None).await else { return };
    let post = async |a: &str, b: Value| { let (code, v) = r.post(&format!("/api/do/{a}"), &b.to_string()).await; assert_eq!(code, 200, "{a} {b} {v}"); v };
    for (b, code) in [(json!({"kind": "album", "id": 9999, "on": true}), 404), (json!({"kind": "list", "id": 1, "on": true}), 400), (json!({"kind": "album", "on": true}), 400), (json!({"kind": "album", "id": 1}), 400)] {
        assert_eq!(r.post("/api/do/mute", &b.to_string()).await.0, code, "{b}");
    }
    let ids = r.json("/api/ids?kind=all").await;
    let first = h.id("0/1.wav");
    post("radio", json!({"track": first})).await;
    until("電台補歌", async || r.app.player.queue().0.len() >= 12).await;
    let q = r.json("/api/queue").await;
    let rows = q["tracks"].as_array().unwrap();
    // 同一張的另一首是自己加的
    let (mut album, mut song, mut mine) = (Value::Null, 0, 0);
    for t in rows[1..].iter().rev() {
        let all = r.json(&format!("/api/albums/{}", t["album_id"])).await;
        if let Some(x) = all["tracks"].as_array().unwrap().iter().find(|x| rows.iter().all(|t| t["id"] != x["id"])) {
            (album, song, mine) = (t["album_id"].clone(), t["id"].as_i64().unwrap(), x["id"].as_i64().unwrap());
            break;
        }
    }
    post("add", json!({"ids": [mine]})).await;
    let was = r.app.player.queue().0;
    post("mute", json!({"kind": "album", "id": album, "on": true})).await;
    let now = r.app.player.queue().0;
    assert!(!now.contains(&song) && now.contains(&mine) && now[0] == first, "{was:?} → {now:?}");
    let v = r.json("/api/mute").await;
    assert_eq!((v["albums"].as_array().unwrap().len(), &v["albums"][0]["id"], v["songs"].as_array().unwrap().len()), (1, &album, 0));
    // 取消只改設定；拿掉的可以用佇列的復原拿回來
    post("mute", json!({"kind": "album", "id": album, "on": false})).await;
    post("undo", json!({})).await;
    assert_eq!(r.app.player.queue().0[..was.len()], was[..]);
    assert!(r.json("/api/mute").await["albums"].as_array().unwrap().is_empty());
    // 正在播的那首的演出者：電台接著播，但後面不再有他
    let who = rows[0]["credits"][0]["id"].clone();
    post("mute", json!({"kind": "person", "id": who, "on": true})).await;
    let his: HashSet<i64> = r.json(&format!("/api/ids?person={who}")).await.as_array().unwrap().iter().map(|i| i.as_i64().unwrap()).collect();
    until("補滿", async || r.app.player.queue().0.len() >= 9).await;
    let now = r.app.player.queue().0;
    assert!(now[0] == first && now[1..].iter().all(|i| !his.contains(i) || *i == mine), "{now:?}");
    post("mute", json!({"kind": "track", "id": first, "on": true})).await;
    assert_eq!(r.app.player.queue().0[0], first, "正在播的不動");
    // 自己點的照播
    let a = rows[0]["album_id"].clone();
    post("mute", json!({"kind": "album", "id": a, "on": true})).await;
    for b in [json!({"album": a}), json!({"album": a, "shuffle": true}), json!({"person": who}), json!({"ids": [first]}), json!({"kind": "all", "shuffle": true})] {
        let want = if b["ids"].is_array() { 1 } else if b["kind"] == "all" { 180 } else if b["person"].is_null() { 3 } else { his.len() };
        post("play", b.clone()).await;
        assert_eq!(r.app.player.queue().0.len(), want, "{b}");
    }
    // 從一份清單開電台：第一首也不選不播的
    let other = ids.as_array().unwrap().iter().map(|i| i.as_i64().unwrap()).find(|i| !his.contains(i)).unwrap();
    let list = r.post("/api/pl", &json!({"name": "清單", "add": {"ids": [first, other]}}).to_string()).await.1["id"].clone();
    for _ in 0..12 {
        post("radio", json!({"list": list})).await;
        assert_eq!(r.app.player.queue().0[0], other);
    }
    // 自己從不播的人開電台：第一首是他的，之後是別人的
    post("clear", json!({})).await;
    post("radio", json!({"person": who})).await;
    until("補歌", async || r.app.player.queue().0.len() >= 9).await;
    let now = r.app.player.queue().0;
    assert!(his.contains(&now[0]) && now[1..].iter().all(|i| !his.contains(i)), "{now:?}");
    r.stop().await;
}

/// 每日推薦按了馬上不見。
#[tokio::test]
async fn daily_hides_them_at_once() {
    let tmp = tempfile::tempdir().unwrap();
    let (kept, db) = library(60);
    db.execute("INSERT INTO plays SELECT path,5 FROM tracks WHERE title LIKE '曲1-%'", []).unwrap();
    db.execute_batch(&format!("VACUUM INTO '{}'", tmp.path().join("library.db").display())).unwrap();
    drop((db, kept));
    let Some(r) = Rig::new(tmp.path(), None).await else { return };
    let new = r.json("/api/daily").await["new"].as_array().unwrap().clone();
    let album = new[0]["album_id"].clone();
    assert_eq!(r.post("/api/do/mute", &json!({"kind": "album", "id": album, "on": true}).to_string()).await.0, 200);
    let left: Vec<Value> = new.iter().filter(|t| t["album_id"] != album).cloned().collect();
    assert_eq!(r.json("/api/daily").await["new"], json!(left));
    assert_eq!(r.post("/api/do/mute", &json!({"kind": "album", "id": album, "on": false}).to_string()).await.0, 200);
    assert_eq!(r.json("/api/daily").await["new"], json!(new));
    r.stop().await;
}

/// 專輯頁的「沒聽過」看 `plays` 是不是零：多片看整套、版本看全部，從別處匯入的次數也算；復原匯入就又是沒聽過。
#[test]
fn unheard_looks_at_the_whole_album() {
    let h = Home::new();
    for (n, (dir, album)) in [("一", "套裝 Disc 1"), ("二", "套裝 Disc 2"), ("甲", "版本甲"), ("乙", "版本乙"), ("單", "別張")].into_iter().enumerate() {
        for i in 1..=2 { h.song(&format!("{dir}/{i}.wav"), &format!("{dir}{i}"), "甲", album, 1.0 + n as f64 + f64::from(i) * 0.3); }
    }
    h.scan();
    let mut db = h.db();
    let set = ["一", "二"].map(|d| h.album(&format!("{d}/1.wav")));
    let eds = ["甲", "乙"].map(|d| h.album(&format!("{d}/1.wav")));
    assert_eq!(discs::whole(&db, set[0]).unwrap(), set);
    editions::change(&mut db, "merge", &eds).unwrap();
    let unheard = || browse::albums(&h.db(), &HashMap::new()).unwrap().iter().filter(|a| a["plays"] == 0).count();
    assert_eq!(unheard(), 3);
    lib::played(&db, h.id("二/2.wav"), 5.0).unwrap();
    assert_eq!(unheard(), 2, "第二片聽過一首");
    let hidden = eds.into_iter().find(|i| editions::hidden(&db).unwrap().contains_key(i)).unwrap();
    db.execute("INSERT INTO pl_batch(id,name,at) VALUES(1,'Roon',5)", []).unwrap();
    db.execute("INSERT INTO pl_heard(batch,path,n) SELECT 1,path,3 FROM tracks WHERE album_id=? LIMIT 1", [hidden]).unwrap();
    assert_eq!(unheard(), 1, "另一個版本在 Roon 聽過");
    db.execute("UPDATE pl_heard SET gone=9", []).unwrap();
    assert_eq!(unheard(), 2);
}

/// 播完記好一次之後，要告訴網頁：它記著的專輯清單還說沒聽過。
#[tokio::test]
async fn a_play_is_told_to_the_page() {
    use tokio::io::AsyncReadExt;
    let h = Home::new();
    h.song("1.wav", "一", "甲", "專輯", 1.0);
    h.scan();
    let Some(r) = Rig::new(&h.data, None).await else { return };
    assert_eq!(r.json("/api/browse/albums").await[0]["plays"], 0);
    let mut s = r.ws().await;
    assert_eq!(r.post("/api/do/play", &json!({"ids": [h.id("1.wav")]}).to_string()).await.0, 200);
    let (mut got, mut buf, end) = (Vec::new(), [0; 4096], std::time::Instant::now() + std::time::Duration::from_secs(20));
    while !String::from_utf8_lossy(&got).contains(r#""type":"played""#) {
        assert!(std::time::Instant::now() < end, "等不到：記了一次");
        if let Ok(Ok(n)) = tokio::time::timeout(std::time::Duration::from_millis(100), s.read(&mut buf)).await {
            got.extend_from_slice(&buf[..n]);
        }
    }
    assert_eq!(r.json("/api/browse/albums").await[0]["plays"], 1);
    r.stop().await;
}

/// 匯出也有；用 0.8.0 的資料庫（沒有這兩張表）時是空的。
#[test]
fn exported_too() {
    let h = Home::two();
    let db = h.db();
    let read = || { let to = export::export(&h.data, h._tmp.path()).unwrap(); let v: Value = serde_json::from_slice(&fs::read(to.join("rondo.json")).unwrap()).unwrap(); fs::remove_dir_all(to).unwrap(); v["radio_mutes"].clone() };
    mute::set(&db, "album", h.album("劇/1.wav"), true).unwrap();
    mute::set(&db, "person", h.one("SELECT id FROM people WHERE name='田中理惠'"), true).unwrap();
    let v = read();
    assert_eq!((v["tracks"].as_array().unwrap().iter().map(|t| t["title"].as_str().unwrap()).collect::<Vec<_>>(), &v["people"][0]["name"]), (vec!["劇1", "劇2", "劇3"], &json!("田中理惠")));
    assert!(v["people"][0]["at"].is_string() && v["tracks"][0]["at"].is_string());
    db.execute_batch("DROP TABLE lb_mute; DROP TABLE lb_mute_who").unwrap();
    assert_eq!(read(), json!({"tracks": [], "people": []}));
}
