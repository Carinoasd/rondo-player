//! 每首歌的作詞、作曲、編曲從專輯對到的發行補上。不連網：發行都是這裡編的。
use rondo_core::db::Db;
use rondo_core::ext::net::{Reply, Request, Web};
use rondo_core::ext::Ext;
use rondo_core::{backup, edit, library as lib, undo};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn mbid(n: usize) -> String {
    format!("00000000-0000-4000-8000-{n:012}")
}

const JUN: usize = 1;
const ORITO: usize = 2;
const SINGER: usize = 3;
const NAMESAKE: usize = 4;

fn person(kind: &str, n: usize) -> Value {
    let (name, sort) = match n { JUN => ("麻枝准", "Maeda, Jun"), ORITO => ("折戸伸治", "Orito, Shinji"), SINGER => ("歌手", "Kashu"), NAMESAKE => ("麻枝准", "Maeda, Jun (2)"), _ => ("別人", "Betsujin") };
    json!({"type": kind, "target-type": "artist", "attributes": [], "target-credit": if n == JUN { "だーまえ" } else { "" }, "artist": {"id": mbid(n), "name": name, "sort-name": sort, "type": "Person"}})
}

/// 一首歌：歌名、秒數、作品上的人、錄音上的人、演出的種類。
fn song(title: &str, dur: f64, work: &[(&str, usize)], rec: &[(&str, usize)], how: &[&str]) -> Value {
    let mut rels: Vec<Value> = rec.iter().map(|x| person(x.0, x.1)).collect();
    if !work.is_empty() {
        rels.push(json!({"type": "performance", "target-type": "work", "attributes": how, "work": {"title": title, "relations": work.iter().map(|x| person(x.0, x.1)).collect::<Vec<_>>()}}));
    }
    json!({"title": title, "length": dur * 1000.0, "recording": {"title": title, "length": dur * 1000.0, "relations": rels}})
}

fn release(n: usize, title: &str, discs: &[Vec<Value>]) -> Value {
    let media: Vec<Value> = discs.iter().enumerate().map(|(i, l)| {
        let tracks: Vec<Value> = l.iter().enumerate().map(|(k, t)| { let mut t = t.clone(); t["position"] = json!(k + 1); t }).collect();
        json!({"position": i + 1, "format": "CD", "track-count": l.len(), "tracks": tracks})
    }).collect();
    let who = person("", SINGER);
    json!({"id": mbid(n), "title": title, "date": "2004-01-01", "country": "JP", "track-count": discs.iter().map(Vec::len).sum::<usize>(), "artist-credit": [{"name": "歌手", "artist": who["artist"]}],
        "release-group": {"id": mbid(n + 500), "title": title}, "media": media, "relations": []})
}

/// 有作詞作曲（`JUN`）與編曲（`ORITO`）的一張。
fn air() -> Value {
    let jun: &[(&str, usize)] = &[("composer", JUN), ("lyricist", JUN)];
    let orito: &[(&str, usize)] = &[("arranger", ORITO)];
    release(900, "空の境界線", &[vec![song("青空", 300.0, jun, orito, &[]), song("鳥の詩", 360.0, jun, orito, &[]), song("夏影", 240.0, jun, orito, &[]), song("青空 (off vocal)", 300.0, jun, orito, &["instrumental"]), song("月童", 200.0, &[], &[], &[]), song("羽根", 210.0, &[], &[], &[]), song("銀色", 220.0, &[], &[], &[])]])
}

#[derive(Default)]
struct Shop {
    all: Mutex<HashMap<String, Value>>,
    seen: Mutex<Vec<String>>,
    busy: Mutex<bool>,
}

impl Web for Shop {
    fn send(&self, r: &Request) -> Result<Reply, String> {
        self.seen.lock().unwrap().push(r.url.to_string());
        let reply = |status, v: Value| Ok(Reply { status, location: None, retry_after: None, crowded: false, body: v.to_string().into_bytes() });
        if *self.busy.lock().unwrap() {
            return reply(503, Value::Null);
        }
        let all = self.all.lock().unwrap();
        if r.url.contains("/ws/2/release/?") {
            let brief: Vec<Value> = all.values().cloned().map(|mut r| { r["media"].as_array_mut().unwrap().iter_mut().for_each(|m| { m.as_object_mut().unwrap().remove("tracks"); }); r }).collect();
            return reply(200, json!({"count": brief.len(), "releases": brief}));
        }
        if r.url.contains("/ws/2/artist") {
            let who = (1..9).map(|n| person("", n)["artist"].clone()).find(|a| r.url.contains(a["id"].as_str().unwrap()));
            return reply(200, who.unwrap_or(json!({"artists": [], "count": 0})));
        }
        match all.iter().find(|x| r.url.contains(&format!("/ws/2/release/{}", x.0))) {
            Some(x) => reply(200, x.1.clone()),
            None => reply(404, Value::Null),
        }
    }
}

struct Rig {
    dir: tempfile::TempDir,
    web: Arc<Shop>,
    ext: Arc<Ext>,
    db: Arc<Db>,
}

type Song<'a> = (&'a str, f64, Value);

/// 一張專輯：名稱、每一首的歌名、秒數與標籤多寫的欄位。
fn library(albums: &[(&str, Vec<Song>)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("covers")).unwrap();
    let mut db = lib::connect(&dir.path().join("library.db")).unwrap();
    for (a, songs) in albums {
        for (i, (t, dur, more)) in songs.iter().enumerate() {
            let mut tags = json!({"ok": true, "title": t, "album": a, "albumartist": ["歌手"], "artist": ["歌手"], "track": i + 1, "dur": dur, "year": 2004});
            tags.as_object_mut().unwrap().extend(more.as_object().cloned().unwrap_or_default());
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (lib::normpath(&format!("/m/{a}/{i}.flac")), tags.to_string())).unwrap();
        }
    }
    lib::rebuild(&mut db, &[]).unwrap();
    dir
}

impl Rig {
    fn new(albums: &[(&str, Vec<Song>)], shop: &[Value], background: bool) -> Self {
        Self::open(library(albums), shop, background)
    }

    fn open(dir: tempfile::TempDir, shop: &[Value], background: bool) -> Self {
        let web = Arc::new(Shop::default());
        *web.all.lock().unwrap() = shop.iter().map(|r| (r["id"].as_str().unwrap().to_string(), r.clone())).collect();
        let path = dir.path().join("library.db");
        let db = Arc::new(Db::open(path.clone()).unwrap());
        let ext = Ext::open(&path, &dir.path().join("covers"), db.clone(), web.clone(), 0.0, background).unwrap();
        ext.start(Box::new(|_| ()));
        Self { dir, web, ext, db }
    }

    fn one(&self, sql: &str) -> i64 {
        self.db.read(|db| Ok(lib::ids(db, sql, vec![])?[0])).unwrap()
    }

    fn track(&self, title: &str) -> i64 {
        self.one(&format!("SELECT id FROM tracks WHERE title='{title}'"))
    }

    fn settle(&self, f: impl Fn() -> Option<Value>) -> Value {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let v = f().unwrap();
            if v["busy"] == false {
                return v;
            }
            assert!(Instant::now() < end, "一直沒有結果：{v}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn album(&self, like: &str) -> Value {
        let id = self.one(&format!("SELECT id FROM albums WHERE title LIKE '%{like}%'"));
        self.settle(|| self.ext.album_view(id).unwrap())
    }

    fn song(&self, title: &str) -> Value {
        let id = self.track(title);
        self.settle(|| self.ext.song_view(id).unwrap())
    }

    /// 補上的人：「職務 名字」。
    fn fill(&self, title: &str) -> Vec<String> {
        self.song(title)["fill"].as_array().unwrap().iter().flat_map(|f| f["people"].as_array().unwrap().iter().map(|p| format!("{} {}", f["role"].as_str().unwrap(), p["name"].as_str().unwrap()))).collect()
    }

    fn releases(&self) -> usize {
        self.web.seen.lock().unwrap().iter().filter(|u| u.contains("/ws/2/release/0")).count()
    }

    fn edit(&self, title: &str, set: Value) -> Option<i64> {
        let mut db = lib::connect(&self.dir.path().join("library.db")).unwrap();
        let (hit, batch) = edit::change(&mut db, "track", &[self.track(title)], set.as_object().unwrap()).unwrap();
        assert!(!hit.is_empty());
        lib::rebuild(&mut db, &[]).unwrap();
        batch
    }

    fn find(&self, q: &str) -> Vec<(String, String, i64)> {
        self.db.read(|db| rondo_core::ext::credit::find(db, q)).unwrap().iter().map(|p| (p["ref"].as_str().unwrap().into(), p["name"].as_str().unwrap().into(), p["n"].as_i64().unwrap())).collect()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.ext.stop();
    }
}

fn plain() -> Vec<(&'static str, Vec<Song<'static>>)> {
    vec![("空の境界線", vec![("青空", 300.4, json!({"composer": ["折戸伸治"]})), ("鳥の詩", 360.0, json!({})), ("夏影", 247.0, json!({})), ("青空 (off vocal)", 300.0, json!({})), ("月童", 200.0, json!({})), ("羽根", 210.0, json!({})), ("銀色", 220.0, json!({}))])]
}

#[test]
fn blanks_are_filled_and_tags_stay() {
    let r = Rig::new(&plain(), &[air()], false);
    let v = r.album("空の境界線");
    assert_eq!(v["state"], "ok", "{v}");
    assert_eq!(r.releases(), 1, "作者就在同一個回應裡，不必再問");
    assert_eq!(r.fill("鳥の詩"), ["composer 麻枝准", "lyricist 麻枝准", "arranger 折戸伸治"]);
    // 標籤寫了作曲的照舊，兩邊不同的列出來
    assert_eq!(r.fill("青空"), ["lyricist 麻枝准", "arranger 折戸伸治"]);
    let d = &r.song("青空")["differ"];
    assert_eq!((&d[0]["role"], &d[0]["mine"][0]["name"], &d[0]["theirs"][0]["name"], d.as_array().unwrap().len()), (&json!("composer"), &json!("折戸伸治"), &json!("麻枝准"), 1));
    assert_eq!(v["differ"], *d);
    assert_eq!(r.fill("青空 (off vocal)"), ["composer 麻枝准", "arranger 折戸伸治"], "伴奏沒有人唱");
    assert_eq!(r.fill("夏影"), Vec::<String>::new(), "長度差七秒，可能是別的版本");
    assert_eq!(r.fill("月童"), Vec::<String>::new(), "網路上也沒有寫");
    // 標籤與索引都沒有動
    r.db.read(|db| {
        assert_eq!(lib::ids(db, "SELECT COUNT(*) FROM credits WHERE role<>'artist'", vec![])?, [1]);
        assert_eq!(lib::ids(db, "SELECT COUNT(*) FROM people WHERE name='麻枝准'", vec![])?, [0]);
        Ok(())
    }).unwrap();
    // 專輯頁的製作人員：只有一首寫了作曲，補上的也列
    let role = |n: &str| v["staff"].as_array().unwrap().iter().find(|g| g["role"] == n).map(|g| g["people"].clone()).unwrap_or_default();
    assert_eq!((&role("composer")[0]["name"], &role("composer")[0]["ref"]), (&json!("だーまえ"), &json!(mbid(JUN))), "這裡照專輯上印的");
}

#[test]
fn another_version_of_the_song_stays_blank() {
    let by: &[(&str, usize)] = &[("composer", JUN)];
    let theirs = release(900, "版本集", &[vec![song("星 (TV size)", 90.0, by, &[], &[]), song("海", 200.0, by, &[], &[]), song("山 (Remix)", 200.0, by, &[], &[]), song("川2", 200.0, by, &[], &[]), song("森 -instrumental-", 200.0, by, &[], &[]), song("空 (青)", 200.0, by, &[], &[]), song("風", 200.0, by, &[], &[]), song("雪", 200.0, by, &[], &[]), song("Track", 180.0, by, &[], &[])]]);
    let mine = vec![("版本集", vec![("星", 92.0, json!({})), ("海 (Live Version)", 201.0, json!({})), ("山", 200.0, json!({})), ("川3", 200.0, json!({})), ("森", 200.0, json!({})), ("空 (赤)", 200.0, json!({})), ("風 (feat. 某人)", 200.0, json!({})), ("雪 [Live]", 202.0, json!({})), ("Ｔｒａｃｋ", 181.0, json!({}))])];
    let r = Rig::new(&mine, &[theirs], false);
    assert_eq!(r.album("版本集")["state"], "ok");
    for t in ["星", "山", "川3", "森", "空 (赤)", "雪 [Live]"] {
        assert_eq!(r.fill(t), Vec::<String>::new(), "{t}");
    }
    for t in ["Ｔｒａｃｋ", "海 (Live Version)", "風 (feat. 某人)"] {
        assert_eq!(r.fill(t), ["composer 麻枝准"], "只是寫法不同：{t}");
    }
}

#[test]
fn a_cover_does_not_take_the_first_arranger() {
    let work: &[(&str, usize)] = &[("composer", JUN), ("arranger", ORITO)];
    let theirs = release(900, "翻唱集", &[vec![song("一", 100.0, work, &[], &["cover"]), song("二", 150.0, work, &[("arranger", SINGER)], &[]), song("三", 200.0, work, &[], &[]), song("四", 250.0, work, &[("instrument arranger", SINGER)], &["cover"])]]);
    let r = Rig::new(&[("翻唱集", vec![("一", 100.0, json!({})), ("二", 150.0, json!({})), ("三", 200.0, json!({})), ("四", 250.0, json!({}))])], &[theirs], false);
    r.album("翻唱集");
    assert_eq!(r.fill("一"), ["composer 麻枝准"]);
    assert_eq!(r.fill("二"), ["composer 麻枝准", "arranger 歌手"], "這一次錄音自己有寫");
    assert_eq!(r.fill("三"), ["composer 麻枝准", "arranger 折戸伸治"]);
    assert_eq!(r.fill("四"), ["composer 麻枝准"], "只編了一種樂器的不算");
}

#[test]
fn a_few_songs_of_a_set_follow_their_numbers() {
    let by = |n| -> Vec<(&str, usize)> { vec![("composer", n)] };
    let theirs = release(900, "兩片裝", &[vec![song("前奏", 100.0, &by(JUN), &[], &[]), song("本編", 200.0, &by(JUN), &[], &[])], vec![song("前奏", 100.0, &by(ORITO), &[], &[]), song("本編", 200.0, &by(ORITO), &[], &[]), song("終章", 0.0, &by(ORITO), &[], &[])]]);
    // 只有第二片的幾首；標籤寫了發行的編號
    let tag = |no: i64| json!({"mb_album": mbid(900), "disc": 2, "track": no});
    let r = Rig::new(&[("兩片裝", vec![("前奏", 100.0, tag(1)), ("本編", 200.0, tag(2)), ("終章", 90.0, tag(3))])], &[theirs], false);
    assert_eq!(r.album("兩片裝")["by"], "tag");
    assert_eq!(r.fill("前奏"), ["composer 折戸伸治"], "是第二片的那一首");
    assert_eq!(r.fill("終章"), Vec::<String>::new(), "首數不同，長度又不知道");
}

#[test]
fn the_users_word_comes_first_and_adopting_can_be_undone() {
    let r = Rig::new(&plain(), &[air()], false);
    r.album("空の境界線");
    // 改成空白也是使用者說的
    r.edit("鳥の詩", json!({"lyricist": []}));
    assert_eq!(r.fill("鳥の詩"), ["composer 麻枝准", "arranger 折戸伸治"]);
    // 採用網路寫的：走一般的更正，復原就回來
    let batch = r.edit("青空", json!({"composer": [{"name": "麻枝准"}]})).unwrap();
    assert_eq!(r.song("青空")["differ"], json!([]));
    let mut db = lib::connect(&r.dir.path().join("library.db")).unwrap();
    undo::run(&mut db, batch, &[]).unwrap();
    lib::rebuild(&mut db, &[]).unwrap();
    assert_eq!(r.song("青空")["differ"][0]["mine"][0]["name"], "折戸伸治");
}

/// 音樂庫與外部資料的全部內容，次序固定。
fn dump(r: &Rig) -> Vec<String> {
    let db = lib::connect(&r.dir.path().join("library.db")).unwrap();
    let mut out = Vec::new();
    for (d, own) in [("main", "1"), ("ext", "1")] {
        for t in lib::rows(&db, &format!("SELECT name FROM {d}.sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' AND {own}"), vec![]).unwrap() {
            let n = t["name"].as_str().unwrap();
            if n == "x_meta" {
                continue;
            }
            let mut l: Vec<String> = lib::rows(&db, &format!("SELECT * FROM {d}.{n}"), vec![]).unwrap().iter().map(|x| format!("{n} {x}")).collect();
            l.sort();
            out.extend(l);
        }
    }
    out
}

#[test]
fn turning_it_off_leaves_nothing_and_on_brings_it_back() {
    let r = Rig::new(&plain(), &[air()], false);
    r.ext.set_credits(false).unwrap();
    let was = r.album("空の境界線");
    assert_eq!((&was["made"], &was["differ"]), (&json!({}), &json!([])));
    let before = dump(&r);
    r.ext.set_credits(true).unwrap();
    assert_eq!(r.fill("鳥の詩").len(), 3, "已經配好的專輯也會補問");
    assert_eq!(r.find("麻枝"), [(mbid(JUN), "麻枝准".to_string(), 3)]);
    let on = dump(&r);
    assert_eq!(on.iter().filter(|x| !before.contains(x)).count(), 1, "只多一筆");
    r.ext.set_credits(false).unwrap();
    assert_eq!(dump(&r), before);
    assert_eq!(r.album("空の境界線"), was);
    assert_eq!((r.fill("鳥の詩"), r.find("麻枝")), (vec![], vec![]));
    let n = r.releases();
    r.album("空の境界線");
    assert_eq!(r.releases(), n, "關著的時候不問");
}

#[test]
fn people_are_told_apart_by_id() {
    let two = release(901, "別的專輯", &[vec![song("夜", 100.0, &[("lyricist", NAMESAKE)], &[], &[]), song("昼", 150.0, &[("lyricist", NAMESAKE)], &[], &[]), song("朝", 200.0, &[("lyricist", ORITO)], &[], &[]), song("夕", 250.0, &[], &[], &[])]]);
    let mut all = plain();
    all.push(("別的專輯", vec![("夜", 100.0, json!({})), ("昼", 150.0, json!({})), ("朝", 200.0, json!({})), ("夕", 250.0, json!({}))]));
    let r = Rig::new(&all, &[air(), two], false);
    r.album("空の境界線");
    r.album("別的專輯");
    let songs = |n: usize| { let v = r.ext.crew_view(&mbid(n)).unwrap().unwrap(); (v["person"].is_null(), v["songs"].as_array().unwrap().iter().map(|x| x.as_i64().unwrap()).collect::<Vec<_>>()) };
    assert_eq!(songs(JUN), (true, vec![r.track("青空"), r.track("鳥の詩"), r.track("青空 (off vocal)")]));
    assert_eq!(songs(NAMESAKE), (true, vec![r.track("夜"), r.track("昼")]));
    // 同名的兩位都找得到，各是各的；羅馬字也可以
    assert_eq!(r.find("麻枝准"), [(mbid(JUN), "麻枝准".into(), 3), (mbid(NAMESAKE), "麻枝准".into(), 2)]);
    assert_eq!(r.find("jun maeda").len(), 2);
    assert_eq!(r.find("j"), []);
    // 音樂庫裡有、編號確定的人：在他自己的人物頁，不另外列
    let id = r.one("SELECT id FROM people WHERE name='折戸伸治'");
    let v = r.ext.person_view(id).unwrap().unwrap();
    assert_eq!(v["songs"], json!([r.track("朝"), r.track("青空"), r.track("鳥の詩"), r.track("青空 (off vocal)")]));
    assert_eq!(r.find("折戸"), []);
    let v = r.album("別的專輯");
    assert_eq!(v["made"][r.track("朝").to_string()]["lyricist"], json!([{"id": id, "name": "折戸伸治"}]));
    // 不要配對：馬上不見
    r.ext.pick("album", &r.one("SELECT id FROM albums WHERE title='別的專輯'").to_string(), "none").unwrap();
    assert_eq!(songs(NAMESAKE).1, Vec::<i64>::new());
}

#[test]
fn the_same_people_spelt_otherwise_do_not_differ() {
    let mine = vec![("空の境界線", vec![("青空", 300.0, json!({"composer": ["Jun Maeda"]})), ("鳥の詩", 360.0, json!({"composer": ["麻枝 准"], "arranger": ["折戸伸治", "別人"]})), ("夏影", 240.0, json!({"composer": ["Maeda Jun"], "lyricist": ["だーまえ"]})), ("青空 (off vocal)", 300.0, json!({})), ("月童", 200.0, json!({})), ("羽根", 210.0, json!({})), ("銀色", 220.0, json!({}))])];
    let r = Rig::new(&mine, &[air()], false);
    let v = r.album("空の境界線");
    let d: Vec<(i64, &str)> = v["differ"].as_array().unwrap().iter().map(|x| (x["id"].as_i64().unwrap(), x["role"].as_str().unwrap())).collect();
    assert_eq!(d, [(r.track("鳥の詩"), "arranger")], "羅馬字的先後、空格不同都是同一個人；多寫一個人才算不同");
}

#[test]
fn matched_albums_are_asked_later_one_by_one() {
    let mut r = Rig::new(&plain(), &[air()], false);
    r.album("空の境界線");
    let dir = std::mem::replace(&mut r.dir, tempfile::tempdir().unwrap());
    drop(r);
    // 像從 0.9 升級上來：專輯配好了，沒有每一首的作者
    let raw = rusqlite::Connection::open(dir.path().join("external.db")).unwrap();
    raw.execute_batch("DELETE FROM x_item WHERE kind='credit'; UPDATE x_item SET due=9e18 WHERE kind<>'person'; INSERT OR REPLACE INTO x_item(kind,key,state,by,due) SELECT 'person','歌手','none','auto',9e18;
        INSERT OR REPLACE INTO x_item(kind,key,state,by,due) SELECT 'person','折戸伸治','none','auto',9e18;").unwrap();
    let kept = |c: &rusqlite::Connection| -> String { c.query_row("SELECT group_concat(kind||key||state||ref||by||data||at||due) FROM x_item WHERE kind='album'", [], |r| r.get(0)).unwrap() };
    let was = kept(&raw);
    let r = Rig::open(dir, &[air()], true);
    let done = |n: i64| {
        let end = Instant::now() + Duration::from_secs(20);
        while raw.query_row("SELECT COUNT(*) FROM x_item WHERE kind='credit' AND state='ok' AND ref=(SELECT ref FROM x_item WHERE kind='album')", [], |r| r.get::<_, i64>(0)).unwrap() != n {
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    done(1);
    assert_eq!((r.releases(), kept(&raw)), (1, was), "只多問一次，專輯的資料沒有動");
    // 中間用過舊版，專輯換了配對，這一份沒有跟著換：不能拿來用，會重問
    raw.execute("UPDATE x_item SET ref=? WHERE kind='credit'", [mbid(555)]).unwrap();
    let album = r.one("SELECT id FROM albums");
    assert!(r.db.read(|db| rondo_core::ext::credit::lines(db, album)).unwrap().is_empty());
    r.ext.nudge();
    done(1);
    assert_eq!(r.releases(), 2);
}

#[test]
fn a_busy_site_is_tried_again_without_a_storm() {
    let r = Rig::new(&plain(), &[air()], true);
    r.album("空の境界線");
    r.ext.set_credits(false).unwrap();
    *r.web.busy.lock().unwrap() = true;
    let n = r.web.seen.lock().unwrap().len();
    r.ext.set_credits(true).unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    assert!(r.web.seen.lock().unwrap().len() - n < 20, "{}", r.web.seen.lock().unwrap().len() - n);
}

/// 音樂庫的標籤寫的是 MusicBrainz 登記的別名，或撇號、新舊字不同：同一個人。
#[test]
fn aliases_and_marks_do_not_differ() {
    let mut theirs = air();
    let who = |n: usize, name: &str, also: &[&str]| json!({"id": mbid(n), "name": name, "sort-name": name, "type": "Person", "aliases": also.iter().map(|a| json!({"name": a, "type": null})).collect::<Vec<_>>()});
    let by = [who(11, "May’n", &[]), who(12, "楢﨑誠", &[]), who(13, "ＲＹＵ‐METAL", &[]), who(14, "太田順也", &["ZUN"])];
    for (i, a) in by.iter().enumerate() {
        theirs["media"][0]["tracks"][i]["recording"]["relations"] = json!([{"type": "performance", "target-type": "work", "attributes": [], "work": {"relations": [{"type": "composer", "target-type": "artist", "attributes": [], "artist": a}]}}]);
    }
    let mut mine = plain();
    for (t, n) in mine[0].1.iter_mut().zip(["May'n", "楢崎誠", "RYU-METAL", "ZUN"]) {
        t.2 = json!({"composer": [n]});
    }
    mine[0].1[2].1 = 240.0;
    let r = Rig::new(&mine, &[theirs], false);
    assert_eq!(r.album("空の境界線")["differ"], json!([]));
}

/// 作品上的編曲是原曲的；混音、另外編過的版本，錄音自己沒有寫就留白。「不明」不是一個人。
#[test]
fn a_rearranged_version_needs_its_own_arranger() {
    let work: &[(&str, usize)] = &[("composer", JUN), ("arranger", ORITO)];
    let mut theirs = release(900, "版本集", &[vec![song("星 (Remix)", 100.0, work, &[], &[]), song("海 -Piano Ver.-", 150.0, work, &[], &[]), song("山 (Remix)", 200.0, work, &[("arranger", SINGER)], &[]), song("川", 250.0, work, &[], &[]), song("森", 270.0, work, &[], &[])]]);
    theirs["media"][0]["tracks"][4]["recording"]["relations"][0]["work"]["relations"][0]["artist"] = json!({"id": "125ec42a-7229-4250-afc5-e057484327fe", "name": "[unknown]", "sort-name": "[unknown]", "type": "Other"});
    let r = Rig::new(&[("版本集", vec![("星 (Remix)", 100.0, json!({})), ("海 -Piano Ver.-", 150.0, json!({})), ("山 (Remix)", 200.0, json!({})), ("川", 250.0, json!({})), ("森", 270.0, json!({}))])], &[theirs], false);
    r.album("版本集");
    assert_eq!(r.fill("星 (Remix)"), ["composer 麻枝准"]);
    assert_eq!(r.fill("海 -Piano Ver.-"), ["composer 麻枝准"]);
    assert_eq!(r.fill("山 (Remix)"), ["composer 麻枝准", "arranger 歌手"]);
    assert_eq!(r.fill("川"), ["composer 麻枝准", "arranger 折戸伸治"]);
    assert_eq!(r.fill("森"), ["arranger 折戸伸治"]);
}

/// 還原備份：關著時的備份換上來，補過的不能留著；0.9 的備份沒有這個開關，照使用者現在的。
#[test]
fn restoring_a_backup_follows_the_switch() {
    let restore = |mut r: Rig, file: &std::path::Path| {
        let dir = std::mem::replace(&mut r.dir, tempfile::tempdir().unwrap());
        drop(r);
        backup::prepare(dir.path(), file).unwrap();
        assert!(backup::apply(dir.path()).unwrap().unwrap().external);
        lib::rebuild(&mut lib::connect(&dir.path().join("library.db")).unwrap(), &[]).unwrap();
        Rig::open(dir, &[air()], false)
    };
    let keep = tempfile::tempdir().unwrap();
    let r = Rig::new(&plain(), &[air()], false);
    // 還原只收音樂資料夾裡的歌
    lib::kv_set(&lib::connect(&r.dir.path().join("library.db")).unwrap(), "folders", &json!([lib::normpath("/m")])).unwrap();
    let make = |r: &Rig, n: &str| { let d = keep.path().join(n); std::fs::create_dir(&d).unwrap(); backup::make(r.dir.path(), &d, backup::Kind::Manual).unwrap() };
    let old = make(&r, "old");
    r.ext.set_credits(false).unwrap();
    let off = make(&r, "off");
    r.ext.set_credits(true).unwrap();
    assert_eq!(r.fill("鳥の詩").len(), 3);
    let r = restore(r, &off);
    assert!(!r.ext.credits());
    assert_eq!((r.fill("鳥の詩"), r.find("麻枝")), (vec![], vec![]));
    assert_eq!(r.ext.store.with(|db| db.query_row("SELECT COUNT(*) FROM x_item WHERE kind='credit'", [], |r| r.get::<_, i64>(0))).unwrap(), 0);
    let r = restore(r, &old);
    assert!(!r.ext.credits(), "舊備份沒有寫開關");
}

/// 五千張、五萬首都補滿時，每一種畫面要的時間。
#[test]
fn fifty_thousand_songs_stay_quick() {
    let titles: Vec<String> = (0..10).map(|i| format!("第{i}首歌")).collect();
    let names: Vec<String> = (0..5000).map(|i| format!("專輯{i:04}")).collect();
    let all: Vec<(&str, Vec<Song>)> = names.iter().map(|n| (n.as_str(), titles.iter().map(|t| (t.as_str(), 200.0, json!({}))).collect())).collect();
    let r = Rig::new(&all, &[], false);
    let mut ext = rusqlite::Connection::open(r.dir.path().join("external.db")).unwrap();
    let keys: Vec<(i64, String)> = r.db.read(|db| Ok(lib::rows(db, "SELECT id,key FROM albums", vec![])?.iter().map(|x| (x["id"].as_i64().unwrap(), x["key"].as_str().unwrap().to_string())).collect())).unwrap();
    let tx = ext.transaction().unwrap();
    for (i, (_, k)) in keys.iter().enumerate() {
        // 一張五個人，兩千五百位裡輪流；1 號每十張寫一次
        let who: Vec<Value> = (0..5).map(|n| { let id = if n == 0 && i % 10 == 0 { 1 } else { 100 + (i * 7 + n * 13) % 2500 }; json!([mbid(id), format!("作家{id}")]) }).collect();
        let tracks: Vec<Value> = titles.iter().enumerate().map(|(k, t)| json!({"no": k + 1, "title": t, "dur": 200.0, "by": {"composer": [who[k % 5][0]], "lyricist": [who[(k + 1) % 5][0]], "arranger": [who[(k + 2) % 5][0]]}})).collect();
        let sheet = json!({"who": who.iter().map(|w| (w[0].as_str().unwrap().to_string(), json!([w[1], []]))).collect::<HashMap<_, _>>(), "media": [{"no": 1, "video": false, "tracks": tracks}]});
        let names = json!(who.iter().map(|w| format!("{} {}", w[0].as_str().unwrap(), w[1].as_str().unwrap())).collect::<Vec<_>>());
        tx.execute("INSERT INTO x_item(kind,key,state,ref,by,data,due,tries) VALUES('album',?1,'ok','r','auto','{\"staff\":[]}',9e18,0)", [k]).unwrap();
        tx.execute("INSERT INTO x_item(kind,key,state,ref,by,data,options,due,tries) VALUES('credit',?1,'ok','r','auto',?2,?3,9e18,0)", (k, sheet.to_string(), names.to_string())).unwrap();
    }
    tx.commit().unwrap();
    let time = |what: &str, most: u64, f: &dyn Fn()| {
        let t = Instant::now();
        f();
        println!("{what}：{:?}", t.elapsed());
        assert!(t.elapsed() < Duration::from_millis(most), "{what} {:?}", t.elapsed());
    };
    for _ in 0..2 {
        time("寫了五百張的人", 3000, &|| assert_eq!(r.ext.crew_view(&mbid(1)).unwrap().unwrap()["songs"].as_array().unwrap().len(), 500 * 6));
        time("搜尋一個人", 1000, &|| assert_eq!(r.find("作家777").len(), 1));
        time("搜尋很多人", 3000, &|| assert_eq!(r.find("作家").len(), 12));
        time("搜尋沒有的人", 500, &|| assert!(r.find("沒有這個人").is_empty()));
        time("專輯頁", 300, &|| drop(r.ext.album_view(keys[0].0).unwrap()));
        time("還要問哪些", 500, &|| assert_eq!(r.ext.status().unwrap()["credits"], true));
    }
}

/// 發行裡寫的作品編號一起存下，找其他版本時用：作品相同的歌名不同也找得到，不同的歌名相同也不列。關掉線上資料就回到只看標籤。
#[test]
fn works_tell_versions_apart() {
    use rondo_core::versions;
    let by: &[(&str, usize)] = &[("composer", JUN), ("lyricist", JUN)];
    let play = |title: &str, dur: f64, work: usize, how: &[&str]| { let mut s = song(title, dur, by, &[], how); s["recording"]["relations"][0]["work"]["id"] = json!(mbid(work)); s };
    let first = release(900, "空の境界線", &[vec![play("鳥の詩", 360.0, 11, &[]), play("青空", 300.0, 12, &[]), play("春夏秋冬の組曲", 500.0, 11, &["medley"]), song("夏影", 240.0, by, &[], &[])]]);
    let second = release(901, "英語の歌", &[vec![play("Tori no Uta", 300.0, 11, &[]), play("青空 (Live)", 320.0, 13, &[]), play("海", 210.0, 14, &[])]]);
    let mine = |r: &Value| r["media"][0]["tracks"].as_array().unwrap().iter().map(|t| (t["title"].as_str().unwrap().to_string(), t["length"].as_f64().unwrap() / 1000.0)).collect::<Vec<_>>();
    let (a, b) = (mine(&first), mine(&second));
    let tagged = |l: &[(String, f64)]| l.iter().map(|x| (x.0.clone(), x.1)).collect::<Vec<_>>();
    let (a, b) = (tagged(&a), tagged(&b));
    let r = Rig::new(&[("空の境界線", a.iter().map(|x| (x.0.as_str(), x.1, json!({"mb_album": mbid(900)}))).collect()), ("英語の歌", b.iter().map(|x| (x.0.as_str(), x.1, json!({"mb_album": mbid(901)}))).collect())], &[first, second], false);
    for x in ["空の境界線", "英語の歌"] {
        r.album(x);
    }
    r.fill("鳥の詩");
    r.fill("海");
    let near = |t: &str| { let id = r.track(t); r.db.read(|db| versions::find(db, id)).unwrap() };
    assert_eq!(near("鳥の詩"), [(r.track("Tori no Uta"), vec!["other"])]);
    assert_eq!(near("Tori no Uta"), [(r.track("鳥の詩"), vec!["other"])]);
    assert_eq!((near("青空"), near("青空 (Live)")), (vec![], vec![]), "作品不同");
    assert_eq!(near("春夏秋冬の組曲"), vec![], "組曲");
    // 找人不受影響
    assert!(r.find("work").is_empty() && !r.find("麻枝").is_empty());
    r.ext.set_credits(false).unwrap();
    assert_eq!(near("鳥の詩"), vec![]);
}

/// 整張都是翻唱的專輯，曲名和對方都沒有標：不用原曲的編曲。名稱裡剛好有那幾個字母的不算。
#[test]
fn a_cover_album_does_not_take_the_first_arranger() {
    let work: &[(&str, usize)] = &[("composer", JUN), ("arranger", ORITO)];
    for (title, own) in [("歌手 COVERS", false), ("Cover Album", false), ("カバーアルバム", false), ("歌手カバーソングス", false), ("セルフカバー・ベスト", false), ("麻枝准トリビュート", false), ("A Tribute to Key", false), ("Discover", true), ("Recovery", true), ("アンダーカバー", true), ("ディスカバー", true), ("星の歌", true)] {
        let names = [("一", 100.0), ("二", 150.0), ("三", 200.0), ("四", 250.0)];
        let theirs = release(900, title, &[names.map(|(n, sec)| song(n, sec, work, &[], &[])).to_vec()]);
        let r = Rig::new(&[(title, names.map(|(n, sec)| (n, sec, json!({}))).to_vec())], &[theirs], false);
        r.album(title);
        assert_eq!(r.fill("一"), if own { vec!["composer 麻枝准", "arranger 折戸伸治"] } else { vec!["composer 麻枝准"] }, "{title}");
    }
}

/// 關掉之後把資料夾複製一份，像換了版本再打開。
fn copied(r: Rig) -> tempfile::TempDir {
    r.ext.stop();
    let to = tempfile::tempdir().unwrap();
    std::fs::create_dir(to.path().join("covers")).unwrap();
    for f in ["library.db", "external.db"] {
        rusqlite::Connection::open(r.dir.path().join(f)).unwrap().execute("VACUUM INTO ?", [to.path().join(f).to_str().unwrap()]).unwrap();
    }
    to
}

/// 0.10 存的沒有作品編號：背景各問一次就停，不會一直空轉；線上那張已經不在時，原本的作者留著。
#[test]
fn sheets_from_before_are_asked_once_more() {
    let by: &[(&str, usize)] = &[("composer", JUN), ("lyricist", JUN)];
    let mut one = song("渡り鳥の歌", 300.0, by, &[], &[]);
    one["recording"]["relations"][0]["work"]["id"] = json!(mbid(11));
    let made = release(900, "夏の記録", &[vec![one]]);
    let own = |n: usize| json!({"mb_album": mbid(n)});
    let r = Rig::new(&[("夏の記録", vec![("渡り鳥の歌", 300.0, own(900))]), ("消えた一枚", vec![("青空", 300.0, own(901))])], &[made, release(901, "消えた一枚", &[vec![song("青空", 300.0, by, &[], &[])]])], false);
    r.album("夏の記録");
    r.album("消えた");
    assert_eq!((r.fill("渡り鳥の歌").len(), r.fill("青空").len()), (2, 2));
    // 照 0.10 存的樣子改，其他背景工作都當作做完了
    let dir = copied(r);
    let raw = rusqlite::Connection::open(dir.path().join("external.db")).unwrap();
    raw.execute_batch("UPDATE x_item SET data=replace(data,'\"work\"','\"old\"'), options='[]' WHERE kind='credit'; UPDATE x_item SET due=9e18 WHERE kind<>'credit';
        INSERT OR REPLACE INTO x_item(kind,key,state,by,due,tries) VALUES('person','歌手','none','auto',9e18,0);").unwrap();
    let r = Rig::open(dir, &[release(900, "夏の記録", &[vec![{ let mut s = song("渡り鳥の歌", 300.0, by, &[], &[]); s["recording"]["relations"][0]["work"]["id"] = json!(mbid(11)); s }]])], true);
    let left = || raw.query_row("SELECT COUNT(*) FROM x_item WHERE kind='credit' AND instr(options,'rule:2')=0", [], |r| r.get::<_, i64>(0)).unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    while left() > 0 {
        assert!(Instant::now() < end, "沒有重問");
        std::thread::sleep(Duration::from_millis(50));
    }
    let asked = r.releases();
    assert_eq!(asked, 2, "各問一次");
    assert!(raw.query_row("SELECT instr(options,'work:') FROM x_item WHERE kind='credit' AND ref=?", [mbid(900)], |r| r.get::<_, i64>(0)).unwrap() > 0);
    assert_eq!(r.fill("青空").len(), 2, "線上不見了，原本的留著");
    // 之後不再問，也不空轉
    // 清單只有這裡會讀，讀了幾次就看得出有沒有空轉
    let was = r.ext.listed();
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(r.releases(), asked);
    assert!(r.ext.listed() - was < 40, "三秒裡讀了 {} 次清單", r.ext.listed() - was);
}
