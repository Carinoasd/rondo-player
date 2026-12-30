//! Bangumi 這個來源：關掉、改選、還原備份、連不上的時候。用假的網站回答，不連網。
use rondo_core::db::Db;
use rondo_core::ext::net::{Reply, Request, Web};
use rondo_core::ext::store::{Item, Store};
use rondo_core::ext::{judge, Ext};
use rondo_core::{backup, library as lib, works};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Said = Result<Reply, String>;
type Rule = Arc<dyn Fn(&str) -> Said + Send + Sync>;

fn answer(status: u16, body: Vec<u8>) -> Said {
    Ok(Reply { status, location: None, retry_after: None, crowded: false, body })
}

fn data(v: Value) -> Said {
    answer(200, v.to_string().into_bytes())
}

/// 名稱不同，圖就不同。
fn picture(of: &str) -> Vec<u8> {
    let c = of.bytes().fold([9u8, 7, 5], |c, b| [c[0].wrapping_mul(31) ^ b, c[1].wrapping_add(b), c[2] ^ b]);
    let mut b = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(40, 40, image::Rgb(c)).write_to(&mut b, image::ImageFormat::Png).unwrap();
    b.into_inner()
}

fn plain(s: &str) -> String {
    let (b, mut out, mut i) = (s.as_bytes(), Vec::new(), 0);
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())).flatten();
        out.push(hex.unwrap_or(b[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8(out).unwrap()
}

/// 別的網站都查無結果；Bangumi 要什麼有什麼。
#[derive(Default)]
struct Site {
    seen: Mutex<Vec<String>>,
    /// 網址或內容含有這段文字時改這樣回，後加的優先
    rules: Mutex<Vec<(&'static str, Rule)>>,
}

impl Site {
    fn rule(&self, has: &'static str, f: impl Fn(&str) -> Said + Send + Sync + 'static) {
        self.rules.lock().unwrap().push((has, Arc::new(f)));
    }

    fn asked(&self, has: &str) -> usize {
        self.seen.lock().unwrap().iter().filter(|u| u.contains(has)).count()
    }
}

impl Web for Site {
    fn send(&self, r: &Request) -> Said {
        let all = format!("{} {}", plain(r.url), r.body.clone().unwrap_or_default());
        self.seen.lock().unwrap().push(all.clone());
        let rule = self.rules.lock().unwrap().iter().rev().find(|x| all.contains(x.0)).map(|x| x.1.clone());
        if let Some(f) = rule {
            return f(&all);
        }
        let ask: Value = serde_json::from_str(r.body.as_deref().unwrap_or("null")).unwrap_or_default();
        let word = ask["keyword"].as_str().unwrap_or_default();
        if all.contains("search/subjects") && ask["filter"]["type"] == json!([3]) {
            return data(json!({"data": [{"id": 9, "type": 3, "name": word, "name_cn": "", "date": "2017-05-05", "infobox": [{"key": "艺术家", "value": "星野歌"}], "images": {"large": format!("https://lain.bgm.tv/pic/{}.jpg", word.len())}}]}));
        }
        if all.contains("search/subjects") {
            return data(json!({"data": [tv(word, "2017-04-01")]}));
        }
        if all.contains("search/persons") {
            return data(json!({"data": [{"id": 5, "name": word, "summary": "这是一位来自北海道的歌手，出道于二零一零年。", "infobox": [], "birth_year": 1980, "birth_mon": 1, "birth_day": 2}]}));
        }
        if all.contains("api.bgm.tv") && all.contains("/subjects") {
            return data(json!([{"type": 3, "staff": "艺术家", "name": title(0), "name_cn": ""}, {"type": 3, "staff": "艺术家", "name": title(1), "name_cn": ""}]));
        }
        if all.contains("lain.bgm.tv") {
            return answer(200, picture(&all));
        }
        if all.contains("musicbrainz.org") {
            return data(json!({"count": 0, "releases": [], "artists": []}));
        }
        if all.contains("graphql.anilist.co") {
            return data(json!({"data": {"Page": {"media": [], "characters": []}}}));
        }
        if all.contains("www.wikidata.org") {
            return data(json!({"search": []}));
        }
        answer(404, vec![])
    }
}

/// 還原備份時要認得哪些檔案在音樂資料夾裡，所以路徑是系統的寫法。
fn music(file: &str) -> String {
    lib::normpath(&format!("{}/m/{file}", if cfg!(windows) { "C:" } else { "" }))
}

/// Bangumi 的一部電視動畫。
fn tv(name: &str, date: &str) -> Value {
    json!({"id": 7, "type": 2, "platform": "TV", "name": name, "name_cn": "", "date": date, "summary": "这个世界里，有一座小小的庭院，女孩们在这里开始了新的旅程。", "infobox": []})
}

fn title(n: usize) -> String {
    format!("TVアニメ「{}作品」オリジナルサウンドトラック", "星".repeat(n + 2))
}

struct Rig {
    dir: tempfile::TempDir,
    site: Arc<Site>,
    /// 通知過畫面哪些種類更新了
    told: Arc<Mutex<Vec<String>>>,
    ext: Arc<Ext>,
    db: Arc<Db>,
}

impl Rig {
    /// `n` 張沒有封面的專輯，都是同一位歌手。
    fn new(n: usize, background: bool, pace: f64) -> Self {
        Self::with(&(0..n).map(|n| (title(n), Some(2017))).collect::<Vec<_>>(), Site::default(), background, pace)
    }

    /// 專輯名稱與年份。
    fn with(albums: &[(String, Option<i64>)], site: Site, background: bool, pace: f64) -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("covers")).unwrap();
        let mut db = lib::connect(&dir.path().join("library.db")).unwrap();
        for (a, (album, year)) in albums.iter().enumerate() {
            for i in 1..=2 {
                let t = json!({"ok": true, "title": format!("曲{a}の{i}"), "album": album, "albumartist": ["星野歌"], "artist": ["星野歌"], "track": i, "dur": 100.0, "year": year});
                db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (music(&format!("{a}/{i}.flac")), t.to_string())).unwrap();
            }
        }
        lib::kv_set(&db, "folders", &json!([music("")])).unwrap();
        lib::rebuild(&mut db, &[]).unwrap();
        Self::open(dir, site, background, pace)
    }

    fn open(dir: tempfile::TempDir, site: Site, background: bool, pace: f64) -> Self {
        let (path, site, told) = (dir.path().join("library.db"), Arc::new(site), Arc::new(Mutex::new(Vec::new())));
        let db = Arc::new(Db::open(path.clone()).unwrap());
        let ext = Ext::open(&path, &dir.path().join("covers"), db.clone(), site.clone(), pace, background).unwrap();
        let news = told.clone();
        ext.start(Box::new(move |m: Value| news.lock().unwrap().push(m["kind"].as_str().unwrap().to_string())));
        Self { dir, site, told, ext, db }
    }

    /// 關掉再開；沒有在背景做事。
    fn again(self) -> Self {
        self.again_with(&[])
    }

    fn again_with(self, files: &[(&str, &str)]) -> Self {
        self.ext.stop();
        let dir = tempfile::tempdir().unwrap();
        copy(self.dir.path(), dir.path());
        files.iter().for_each(|f| std::fs::write(dir.path().join(f.0), f.1).unwrap());
        Self::open(dir, Site::default(), false, 0.0)
    }

    fn album(&self, n: usize) -> (i64, String) {
        self.db.read(|db| Ok(db.query_row("SELECT id,key FROM albums WHERE title=?", [title(n)], |r| Ok((r.get(0)?, r.get(1)?))).unwrap())).unwrap()
    }

    fn person(&self) -> (i64, String) {
        self.db.read(|db| Ok(db.query_row("SELECT id,key FROM people WHERE name='星野歌'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap())).unwrap()
    }

    fn cover(&self, n: usize) -> Option<String> {
        self.db.read(lib::albums).unwrap().into_iter().find(|a| a["title"] == title(n)).unwrap()["cover"].as_str().map(str::to_string)
    }

    fn files(&self) -> usize {
        std::fs::read_dir(self.dir.path().join("covers")).unwrap().count()
    }

    fn rows(&self) -> i64 {
        self.count("SELECT COUNT(*) FROM x_item WHERE kind LIKE 'bgm:%'")
    }

    fn count(&self, sql: &str) -> i64 {
        self.ext.store.with(|db| db.query_row(sql, [], |r| r.get(0))).unwrap()
    }

    fn put(&self, kind: &str, key: &str, by: &str, v: Value) {
        self.ext.store.put(kind, key, &Item { due: 9e12, ..Item::ok("1", by, v) }).unwrap();
    }

    fn settle(&self, f: impl Fn() -> Option<Value>) -> Value {
        let mut last = Value::Null;
        until("不再等待", || { last = f().unwrap(); last["busy"] == false });
        last
    }

    fn see(&self, n: usize) -> Value {
        let id = self.album(n).0;
        self.settle(|| self.ext.album_view(id).unwrap())
    }

    fn who(&self) -> Value {
        let id = self.person().0;
        self.settle(|| self.ext.person_view(id).unwrap())
    }

    fn work(&self, name: &str) -> Value {
        self.settle(|| self.ext.work_view(&judge::tkey(name)).unwrap())
    }

    fn overview(&self) -> Vec<Value> {
        self.db.read(|db| works::list(db, &works::all(db)?.iter().collect::<Vec<_>>())).unwrap()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.ext.stop();
    }
}

fn copy(from: &Path, to: &Path) {
    for f in std::fs::read_dir(from).unwrap().flatten() {
        let to = to.join(f.file_name());
        if f.path().is_dir() {
            std::fs::create_dir_all(&to).unwrap();
            copy(&f.path(), &to);
        } else {
            std::fs::copy(f.path(), to).unwrap();
        }
    }
}

fn until(what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !f() {
        assert!(Instant::now() < end, "等不到：{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn rest(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

/// 背景正在一張一張補的時候關掉：不再送出任何要求，資料與圖檔都清光。
#[test]
fn switching_off_stops_the_work_at_hand() {
    let r = Rig::new(30, true, 0.02);
    until("補到幾張", || r.site.asked("lain.bgm.tv") >= 3);
    r.ext.set_bangumi(false).unwrap();
    // 剛好已經送出的那一次不算
    rest(50);
    let n = r.site.asked("bgm.tv");
    rest(1000);
    assert_eq!(r.site.asked("bgm.tv"), n, "關掉後還在問");
    assert_eq!((r.rows(), r.files(), r.count("SELECT COUNT(*) FROM x_art")), (0, 0, 0));
}

/// 圖片下載到一半、對方說忙線要等的時候關掉，都一樣。
#[test]
fn switching_off_midway_leaves_nothing() {
    let r = Rig::new(1, false, 0.0);
    let ext = r.ext.clone();
    r.site.rule("lain.bgm.tv", move |all| {
        ext.set_bangumi(false).unwrap();
        answer(200, picture(all))
    });
    r.see(0);
    rest(100);
    assert_eq!((r.site.asked("lain.bgm.tv"), r.rows(), r.files(), r.cover(0)), (1, 0, 0, None));

    // 等的時間照原本的百分之一：45 秒是 0.45 秒
    let r = Rig::new(3, true, 0.01);
    r.site.rule("api.bgm.tv", |_| Ok(Reply { status: 429, location: None, retry_after: Some(45), crowded: false, body: vec![] }));
    until("問過一次", || r.site.asked("bgm.tv") > 0);
    r.ext.set_bangumi(false).unwrap();
    rest(20);
    let n = r.site.asked("bgm.tv");
    r.site.rules.lock().unwrap().clear();
    rest(900);
    assert_eq!((r.site.asked("bgm.tv"), r.rows()), (n, 0), "等完又送一次");
    // 再打開就接著補
    r.ext.set_bangumi(true).unwrap();
    until("補上封面", || r.cover(0).is_some());
}

/// 改選配對時，從 Bangumi 補的資料與圖檔一起清掉；別張還在用同一張圖就留著。
#[test]
fn a_new_choice_takes_the_picture_away() {
    let r = Rig::new(3, false, 0.0);
    // 第一、第三張是同一張圖
    r.site.rule("lain.bgm.tv", |all| answer(200, picture(if all.contains(&title(1).len().to_string()) { "二" } else { "一" })));
    for n in 0..3 {
        r.see(n);
    }
    assert!(r.cover(0).is_some() && r.cover(0) == r.cover(2) && r.cover(0) != r.cover(1));
    assert_eq!(r.files(), 4);
    let pick = |n: usize| r.ext.pick("album", &r.album(n).0.to_string(), "none").unwrap();
    pick(0);
    assert!(r.cover(0).is_none() && r.ext.store.get("bgm:art", &r.album(0).1).is_none());
    assert_eq!(r.files(), 4, "第三張還在用");
    pick(1);
    assert_eq!(r.files(), 2);
    pick(2);
    assert_eq!((r.files(), r.count("SELECT COUNT(*) FROM x_item WHERE kind IN ('bgm:art','bgm:file')")), (0, 0));
    // 人物也是
    assert!(r.who()["bio"].is_object());
    r.ext.pick("person", &r.person().0.to_string(), "none").unwrap();
    assert!(r.ext.store.get("bgm:person", &r.person().1).is_none() && r.who()["bio"].is_null());
}

/// 關掉時，別處也在用的同一張圖不能刪：檔案裡的、使用者自己換的、封面庫的、人物的照片。
#[test]
fn pictures_in_use_elsewhere_stay() {
    let r = Rig::new(2, false, 0.0);
    r.site.rule("lain.bgm.tv", |_| answer(200, picture("同一張")));
    r.see(0);
    let h = r.cover(0).unwrap();
    let (other, who) = (r.album(1).1, r.person().1);
    let run = |sql: &str| lib::connect(&r.dir.path().join("library.db")).unwrap().execute_batch(&sql.replace("[圖]", &h).replace("[專輯]", &other).replace("[人]", &who)).unwrap();
    for (what, on, off) in [
        ("檔案裡的", "UPDATE albums SET cover='[圖]' WHERE key='[專輯]'", "UPDATE albums SET cover=NULL"),
        ("自己換的", "INSERT INTO lb_cover VALUES('[圖]',x'00',1)", "DELETE FROM lb_cover"),
        ("牆上別張的", "INSERT INTO x_art VALUES('[專輯]','[圖]')", "DELETE FROM x_art WHERE key='[專輯]'"),
        ("封面庫的", "INSERT INTO x_item(kind,key,state,by,data) VALUES('album','[專輯]','ok','auto','{\"art\":{\"cover\":\"[圖]\"}}')", "DELETE FROM x_item WHERE kind='album' AND key='[專輯]'"),
        ("照片", "INSERT INTO x_item(kind,key,state,by,data) VALUES('wiki','[人]','ok','auto','{\"photo\":{\"cover\":\"[圖]\"}}')", "DELETE FROM x_item WHERE kind='wiki'"),
    ] {
        run(on);
        r.ext.set_bangumi(false).unwrap();
        assert_eq!((r.cover(0), r.files()), (None, 2), "{what}");
        run(off);
        r.ext.set_bangumi(true).unwrap();
        r.see(0);
        assert_eq!(r.cover(0).as_ref(), Some(&h), "{what}");
    }
    // 封面庫給這一張專輯的剛好也是同一張：封面照樣在
    r.put("album", &r.album(0).1, "auto", json!({"art": {"cover": h}}));
    r.ext.set_bangumi(false).unwrap();
    assert_eq!((r.cover(0), r.files()), (Some(h.clone()), 2));
    r.ext.store.forget("album", &r.album(0).1).unwrap();
    // 重新查到別張圖：換下來的要刪
    r.ext.set_bangumi(true).unwrap();
    r.see(0);
    r.site.rule("lain.bgm.tv", |_| answer(200, picture("換了一張")));
    r.ext.store.with(|db| db.execute("UPDATE x_item SET due=1 WHERE kind='bgm:art'", [])).unwrap();
    r.see(0);
    assert!(r.cover(0).is_some_and(|c| c != h));
    until("換下來的那張刪掉", || r.files() == 2);
    r.ext.set_bangumi(false).unwrap();
    assert_eq!((r.cover(0), r.files(), r.rows()), (None, 0, 0));
}

/// 圖檔當下刪不掉（Windows 上正在讀）：先記著，之後再刪。
#[test]
fn pictures_that_could_not_go_are_tried_again() {
    let r = Rig::new(1, false, 0.0);
    r.see(0);
    let large = r.dir.path().join(format!("covers/{}_l.jpg", r.cover(0).unwrap()));
    let block = |large: &Path, on: bool| if on { std::fs::remove_file(large).unwrap(); std::fs::create_dir_all(large.join("x")).unwrap() } else { std::fs::remove_dir_all(large).unwrap(); std::fs::write(large, b"x").unwrap() };
    block(&large, true);
    r.ext.set_bangumi(false).unwrap();
    assert!(r.cover(0).is_none());
    assert_eq!(r.files(), 1);
    block(&large, false);
    // 清單可能來自別人給的備份檔：不像檔名的不能照著刪
    r.ext.store.put("bgm:file", "../別的", &Item::ok("", "user", Value::Null)).unwrap();
    let r = r.again_with(&[("別的_s.jpg", "不能刪"), ("別的_l.jpg", "不能刪")]);
    assert_eq!((r.files(), r.rows(), r.ext.bangumi()), (0, 0, false));
    assert!(["s", "l"].iter().all(|k| r.dir.path().join(format!("別的_{k}.jpg")).exists()));
    // 開著的時候改選，也一樣
    r.ext.set_bangumi(true).unwrap();
    r.see(0);
    let (large, id) = (r.dir.path().join(format!("covers/{}_l.jpg", r.cover(0).unwrap())), r.album(0).0.to_string());
    block(&large, true);
    r.ext.pick("album", &id, "none").unwrap();
    assert_eq!(r.files(), 1);
    block(&large, false);
    assert_eq!(r.again().files(), 0);
}

/// 還原備份：關著時的備份，資料要跟著清掉；舊版的備份沒有這個開關，照使用者現在的。
#[test]
fn restoring_a_backup_respects_the_switch() {
    let restore = |r: Rig, file: &Path| {
        r.ext.stop();
        let dir = tempfile::tempdir().unwrap();
        copy(r.dir.path(), dir.path());
        drop(r);
        backup::prepare(dir.path(), file).unwrap();
        assert!(backup::apply(dir.path()).unwrap().unwrap().external);
        lib::rebuild(&mut lib::connect(&dir.path().join("library.db")).unwrap(), &[]).unwrap();
        Rig::open(dir, Site::default(), false, 0.0)
    };
    let keep = tempfile::tempdir().unwrap();
    let make = |r: &Rig| backup::make(r.dir.path(), keep.path(), backup::Kind::Manual).unwrap();

    let r = Rig::new(1, false, 0.0);
    r.ext.set_bangumi(false).unwrap();
    let off = make(&r);
    r.ext.set_bangumi(true).unwrap();
    r.see(0);
    assert!(r.work("星星作品")["intro"].is_object() && r.cover(0).is_some());
    let r = restore(r, &off);
    assert_eq!((r.ext.bangumi(), r.rows(), r.files(), r.cover(0)), (false, 0, 0, None));

    // 0.8.0 的備份
    r.ext.store.with(|db| db.execute("DELETE FROM x_meta WHERE k='bangumi'", [])).unwrap();
    let old = make(&r);
    r.ext.set_bangumi(false).unwrap();
    let r = restore(r, &old);
    assert!(!r.ext.bangumi(), "使用者關掉的，不能又打開");
    r.ext.set_bangumi(true).unwrap();
    assert!(restore(r, &old).ext.bangumi());
}

/// 只補種類、年份與介紹，名稱照音樂庫的，搜尋才找得到；別處認得出來的以別處為準。
#[test]
fn the_name_stays_as_it_was() {
    let site = Site::default();
    site.rule("search/subjects", |_| data(json!({"data": [{"id": 8, "type": 4, "platform": "游戏", "name": "ファイナルファンタジーX", "date": "2017-07-19", "summary": "这是一部关于旅行的角色扮演游戏。", "infobox": [{"key": "别名", "value": "FINAL FANTASY X"}]}]})));
    let r = Rig::with(&[("FINAL FANTASY X Original Soundtrack".into(), Some(2017))], site, false, 0.0);
    let w = r.work("FINAL FANTASY X");
    assert_eq!((&w["title"], &w["kind"], &w["year"], &w["url"]), (&json!("FINAL FANTASY X"), &json!("game"), &json!(2017), &json!("https://bgm.tv/subject/8")));
    assert!(w["intro"]["text"].as_str().unwrap().contains("關於旅行"));
    let o = &r.overview()[0];
    assert_eq!((&o["title"], &o["kind"], &o["year"]), (&json!("FINAL FANTASY X"), &json!("game"), &json!(2017)));
    r.put("anime", "finalfantasyx", "auto", json!({"title": "別處的名稱", "kind": "anime", "year": 2016, "sure": true}));
    let (o, w) = (&r.overview()[0], r.work("FINAL FANTASY X"));
    assert_eq!((&o["title"], &o["kind"], &o["year"], &w["kind"]), (&json!("別處的名稱"), &json!("anime"), &json!(2016), &json!("anime")));
}

/// 畫面上的種類、年份和介紹要是同一部；對不上就不放介紹。
#[test]
fn the_introduction_is_of_the_same_work() {
    let r = Rig::new(1, false, 0.0);
    let see = |known: Value, theirs: Value| {
        r.put("anime", "星星作品", "auto", known);
        let mut x = json!({"title": "星星作品", "intro": "这个世界里，有一座小小的庭院。"});
        x.as_object_mut().unwrap().extend(theirs.as_object().unwrap().clone());
        r.put("bgm:work", "星星作品", "auto", x);
        let w = r.ext.work_view("星星作品").unwrap().unwrap();
        (w["kind"].clone(), w["intro"].is_object())
    };
    assert_eq!(see(json!({"kind": "anime", "year": 2015}), json!({"kind": "anime", "year": 2016})), (json!("anime"), true));
    assert_eq!(see(json!({"kind": "anime", "year": 2015}), json!({"kind": "film", "year": 2015})), (json!("anime"), false), "同一年的真人電影");
    assert_eq!(see(json!({"kind": "anime", "year": 2015}), json!({"kind": "anime", "year": 2019})), (json!("anime"), false), "重製版");
    // 動畫電影在 Wikidata 是電影
    assert_eq!(see(json!({"kind": "film", "year": 2015}), json!({"kind": "anime", "year": 2015, "cinema": true})), (json!("film"), true));
    assert_eq!(see(json!({"kind": "film", "year": 2015}), json!({"kind": "anime", "year": 2015, "cinema": false})), (json!("film"), false));
}

/// Wikidata 列出同名、同年的電影卻分不出是哪一部：只看年份對上的遊戲不能算。
#[test]
fn another_kind_on_wikidata_leaves_it_blank() {
    for (kind, want) in [("film", false), ("game", true)] {
        let site = Site::default();
        site.rule("search/subjects", |_| data(json!({"data": [{"id": 8, "type": 4, "platform": "游戏", "name": "星の庭", "date": "2017-03-22", "summary": "这是一部关于旅行的角色扮演游戏。", "infobox": []}]})));
        let r = Rig::with(&[("星の庭 オリジナル・サウンドトラック".into(), Some(2017))], site, false, 0.0);
        r.ext.store.put("work", "星の庭", &Item { due: 9e12, ..Item::none(Value::Null, json!([{"title": "星の庭", "kind": kind, "year": 2017}])) }).unwrap();
        let w = r.work("星の庭");
        assert_eq!((w["kind"] == "game", w["intro"].is_object()), (want, want), "{w}");
    }
}

/// 專輯沒寫年份，背景先問的時候還分不出是哪一部；之後別處認出來了，就再問一次，不必等四十五天。
#[test]
fn a_better_clue_asks_again() {
    let r = Rig::with(&[("星の庭 ORIGINAL SOUNDTRACK".into(), None)], Site::default(), true, 0.0);
    until("背景問過，分不出來", || r.ext.store.get("bgm:work", "星の庭").is_some_and(|x| x.state == "none"));
    r.site.rule("graphql.anilist.co", |_| data(json!({"data": {"Page": {"media": [{"id": 1, "type": "ANIME", "format": "TV", "title": {"native": "星の庭"}, "synonyms": [], "siteUrl": "https://anilist.co/anime/1", "startDate": {"year": 2017}, "relations": {"edges": []}, "characters": {"edges": []}}]}}})));
    until("有介紹", || r.work("星の庭")["intro"].is_object());
    assert_eq!(r.work("星の庭")["kind"], "anime");
}

/// 使用者自己選過的人物與專輯，舊的自動配對（退回舊版改選、還原備份時會留下來）不拿出來用；維基百科有的以它為準。
#[test]
fn leftovers_do_not_show_on_the_users_choice() {
    let r = Rig::new(1, false, 0.0);
    let (_, who) = r.person();
    let ours = json!({"bio": "这是一位来自北海道的歌手。", "begin": "1980-01-02"});
    r.put("bgm:person", &who, "auto", ours);
    r.put("person", &who, "auto", json!({"name": "星野歌"}));
    let v = r.who();
    assert!(v["bio"]["text"].as_str().unwrap().contains("來自北海道") && v["begin"] == "1980-01-02");
    // 來源頁上的人物也一樣
    let listed = |r: &Rig| r.ext.sources(50, 0).unwrap().as_array().unwrap().iter().any(|x| x["id"].is_i64() && x["bio"]["site"] == "Bangumi");
    assert!(listed(&r));
    r.put("wiki", &who, "auto", json!({"bio": {"text": "維基的簡介", "lang": "zh-Hant"}}));
    assert_eq!(r.who()["bio"]["text"], "維基的簡介");
    r.ext.store.forget("wiki", &who).unwrap();
    r.put("person", &who, "user", json!({"name": "別的星野歌"}));
    let v = r.who();
    assert!(v["bio"].is_null() && v["begin"].is_null(), "{v}");
    assert!(!listed(&r));

    let r = Rig::new(1, true, 0.0);
    until("補上封面", || r.cover(0).is_some());
    let (_, key) = r.album(0);
    r.put("album", &key, "user", json!({}));
    r.ext.store.put("art", &key, &Item { due: 9e12, ..Item::none(Value::Null, Value::Null) }).unwrap();
    r.ext.store.set_art(&key, None).unwrap();
    assert_eq!(r.cover(0), None);
    // 背景也不替使用者選過的補
    r.ext.store.forget("bgm:art", &key).unwrap();
    let n = r.site.asked("[3]");
    r.ext.nudge();
    rest(200);
    assert_eq!((r.site.asked("[3]"), r.cover(0)), (n, None));
}

/// 封面庫查過也沒有的，才輪到 Bangumi。
#[test]
fn the_cover_archive_goes_first() {
    let r = Rig::new(1, false, 0.0);
    let (_, key) = r.album(0);
    r.put("album", &key, "auto", json!({}));
    let art = |state: &str| r.ext.store.put("art", &key, &Item { state: state.into(), by: "auto".into(), due: 9e12, tries: 1, ..Default::default() }).unwrap();
    art("todo");
    r.see(0);
    rest(100);
    assert_eq!(r.site.asked("[3]"), 0);
    art("none");
    r.see(0);
    assert!(r.site.asked("[3]") == 1 && r.cover(0).is_some());
}

/// 只有 Bangumi 連不上、一直忙線時，專輯頁、人物頁、作品頁不會停在等待中；連得上了就補上。
#[test]
fn an_unreachable_site_keeps_no_page_waiting() {
    let down: [fn(&str) -> Said; 2] = [|_| Err("連不上".into()), |_| Ok(Reply { status: 429, location: None, retry_after: Some(3600), crowded: false, body: vec![] })];
    for (n, f) in down.into_iter().enumerate() {
        let r = Rig::new(1, false, 0.01);
        r.site.rule("api.bgm.tv", f);
        r.see(0);
        until("告訴畫面不必等", || r.told.lock().unwrap().iter().any(|k| k.starts_with("bgm:")));
        r.who();
        r.work("星星作品");
        assert!(r.site.asked("api.bgm.tv") > 0);
        if n == 0 {
            r.site.rules.lock().unwrap().clear();
            until("補上了", || { r.see(0); r.who()["bio"].is_object() && r.cover(0).is_some() });
        }
    }
}

/// 音樂庫裡怎麼寫這個人，介紹裡就怎麼寫；不然照條目的原名。
#[test]
fn introductions_spell_names_like_the_library() {
    let r = Rig::new(1, false, 0.0);
    let mut db = lib::connect(&r.dir.path().join("library.db")).unwrap();
    for (i, who) in ["石黒昇", "藤原里", "山田准"].iter().enumerate() {
        let t = json!({"ok": true, "title": "曲", "album": "別的", "artist": [who], "track": i + 1, "dur": 100.0});
        db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (music(&format!("別的/{i}.flac")), t.to_string())).unwrap();
    }
    lib::rebuild(&mut db, &[]).unwrap();
    r.put("bgm:work", "星星作品", "auto", json!({"title": "星星作品", "kind": "anime", "year": 2017, "intro": "由石黑升监督，藤原里和山田准主演，在这里开始的故事。"}));
    assert_eq!(r.work("星星作品")["intro"]["text"], "由石黑昇監督，藤原里和山田准主演，在這裡開始的故事。");
    // 音樂庫裡沒有這個寫法時，照條目自己的原名
    r.put("bgm:person", &r.person().1, "auto", json!({"name": "石川昇", "bio": "石川升是一位来自北海道的歌手。"}));
    assert_eq!(r.who()["bio"]["text"], "石川昇是一位來自北海道的歌手。");
}

/// 開著的時候留下的紀錄，不影響關著時的檢查：重開後仍是關的。
#[test]
fn the_switch_is_remembered() {
    let r = Rig::new(1, false, 0.0);
    assert!(r.ext.bangumi());
    r.ext.set_bangumi(false).unwrap();
    let r = r.again();
    assert!(!r.ext.bangumi() && Store::open(&r.dir.path().join("library.db")).unwrap().meta("bangumi").as_deref() == Some("0"));
    r.see(0);
    assert_eq!(r.site.asked("bgm.tv"), 0);
}
