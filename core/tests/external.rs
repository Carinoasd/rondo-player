//! 外部資料：用錄好的回應測，不連網。`fixtures/` 是 2026-12-23 實際取得後刪減的回應（歌詞與 AniList 的兩份是自己編的）。
//! 內容授權：MusicBrainz 與 Wikidata 為 CC0，Wikipedia 摘要為 CC BY-SA 4.0（花澤香菜），Bangumi 的介紹為 CC BY-SA（2026-12-25 取得），其餘只留事實資料。
mod common;
use rondo_core::db::Db;
use rondo_core::ext::net::{Nowhere, Reply, Request, Web};
use rondo_core::ext::store::{Item, Store};
use rondo_core::ext::Ext;
use rondo_core::library as lib;
use rusqlite::params;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const RELEASE: &str = "31d065a2-5d12-4567-9def-2b120341b4cc";
const HANAZAWA: &str = "b59a59e9-b997-4a38-855d-19f00ed42e52";
const OTHER: &str = "00000000-0000-4000-8000-000000000001";

macro_rules! fixture {
    ($n:literal) => {
        include_str!(concat!("fixtures/", $n, ".json")).to_string()
    };
}

/// 依網址回覆錄好的內容，並記下送出的每一個要求。
#[derive(Default)]
struct Recorded {
    seen: Mutex<Vec<String>>,
    offline: Mutex<bool>,
    status: Mutex<Option<u16>>,
    /// 網址含有這段文字時回覆的狀態
    bad: Mutex<Vec<(&'static str, u16)>>,
    /// 網址含有這段文字時先做這件事（一次）
    #[allow(clippy::type_complexity)]
    then: Mutex<Option<(&'static str, Box<dyn FnOnce() + Send>)>>,
}

fn image(blue: u8) -> Vec<u8> {
    let mut b = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_fn(500, 400, |x, y| image::Rgb([x as u8, y as u8, blue])).write_to(&mut b, image::ImageFormat::Png).unwrap();
    b.into_inner()
}

fn plain(s: &str) -> String {
    let (mut out, b, mut i) = (Vec::new(), s.as_bytes(), 0);
    while i < b.len() {
        match (b[i], s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())) {
            (b'%', Some(x)) => { out.push(x); i += 3 }
            (x, _) => { out.push(x); i += 1 }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl Web for Recorded {
    fn send(&self, r: &Request) -> Result<Reply, String> {
        let url = plain(r.url);
        let all = format!("{url} {}", r.body.clone().unwrap_or_default());
        self.seen.lock().unwrap().push(all.clone());
        if *self.offline.lock().unwrap() {
            return Err("沒有網路".into());
        }
        if let Some(s) = *self.status.lock().unwrap() {
            return Ok(Reply { status: s, location: None, retry_after: None, crowded: false, body: vec![] });
        }
        let hook = self.then.lock().unwrap().take_if(|h| all.contains(h.0));
        if let Some((_, f)) = hook {
            f();
        }
        if let Some((_, s)) = self.bad.lock().unwrap().iter().find(|b| all.contains(b.0)) {
            return Ok(Reply { status: *s, location: None, retry_after: None, crowded: false, body: vec![] });
        }
        let has = |x: &str| all.contains(x);
        let ok = |b: String| Ok(Reply { status: 200, location: None, retry_after: None, crowded: false, body: b.into_bytes() });
        if has("musicbrainz.org/ws/2/release/?") {
            return ok(if has("けものフレンズ") { fixture!("release_search") } else { json!({"releases": []}).to_string() });
        }
        if has(&format!("musicbrainz.org/ws/2/release/{RELEASE}")) {
            return ok(fixture!("release"));
        }
        if has("musicbrainz.org/ws/2/artist/?") {
            let one = |id: &str, name: &str| json!({"id": id, "name": name, "type": "Person"});
            return ok(json!({"artists": if has("花澤") { vec![one(OTHER, "花澤香菜"), one(HANAZAWA, "花澤香菜")] } else if has("山田太郎") { vec![one(OTHER, "山田太郎")] } else { vec![] }}).to_string());
        }
        if has(&format!("musicbrainz.org/ws/2/artist/{HANAZAWA}")) {
            return ok(fixture!("artist"));
        }
        if has("musicbrainz.org/ws/2/artist/") {
            // 同名但沒有任何關聯的人
            return ok(json!({"id": OTHER, "name": if has(OTHER) { "花澤香菜" } else { "立山秋航" }, "type": "Person", "aliases": [{"name": "山田太郎"}], "relations": [], "release-groups": [{"title": "別的專輯"}]}).to_string());
        }
        if has("coverartarchive.org/release/") {
            return Ok(Reply { status: 307, location: Some("http://archive.org/download/x/front.jpg".into()), retry_after: None, crowded: false, body: vec![] });
        }
        if has("archive.org/download") || has("thumb.wikimedia.org") || has("lain.bgm.tv/pic/") {
            return Ok(Reply { status: 200, location: None, retry_after: None, crowded: false, body: image(if has("lain.bgm.tv") { 30 } else { 90 }) });
        }
        if has("wbsearchentities") {
            return ok(json!({"search": []}).to_string());
        }
        if has("wbgetentities") {
            return ok(fixture!("entities"));
        }
        if has("list=search") {
            return ok(fixture!("wikidata_search"));
        }
        if has("zh.wikipedia.org") {
            return ok(fixture!("wikipedia"));
        }
        if has("commons.wikimedia.org") {
            return ok(fixture!("commons"));
        }
        if has("graphql.anilist.co") {
            return ok(if has("characters(search") { fixture!("anilist_character") } else { fixture!("anilist_media") });
        }
        if has("api.bgm.tv/v0/") {
            let all: Value = serde_json::from_str(&fixture!("bangumi")).unwrap();
            let kemono = has("けものフレンズ");
            if let Some((_, x)) = all["subjects"].as_object().unwrap().iter().find(|x| has(&format!("/persons/{}/subjects", x.0))) {
                return ok(x.to_string());
            }
            let list = if has("search/persons") && has("立山秋航") { &all["persons"] } else if has("search/subjects") && has("[3]") && kemono { &all["albums"] } else if has("search/subjects") && kemono { &all["works"] } else { &Value::Null };
            return ok(json!({"data": list.as_array().cloned().unwrap_or_default()}).to_string());
        }
        if has("lrclib.net/api/search") && has("恋愛サーキュレーション") {
            let song = |id: i64, who: &str, dur: f64, synced: &str| json!({"id": id, "trackName": "恋愛サーキュレーション", "artistName": who, "albumName": "x", "duration": dur, "plainLyrics": "第一行\n第二行", "syncedLyrics": synced});
            return ok(json!([song(1, "別人", 254.0, "[00:01.00]錯的"), song(2, "花澤香菜", 90.0, "[00:01.00]短版"), song(3, "花澤 香菜", 254.0, ""), song(4, "千石撫子(CV:花澤香菜)", 255.0, "[00:01.00]第一行\n[00:02.50]第二行")]).to_string());
        }
        if has("lrclib.net/api/get/3") {
            return ok(json!({"id": 3, "trackName": "恋愛サーキュレーション", "artistName": "花澤 香菜", "plainLyrics": "使用者選的", "duration": 254.0}).to_string());
        }
        Ok(Reply { status: 404, location: None, retry_after: None, crowded: false, body: vec![] })
    }
}

struct Rig {
    dir: tempfile::TempDir,
    web: Arc<Recorded>,
    ext: Arc<Ext>,
    db: Arc<Db>,
}

const SECRET: &str = "使用者秘密資料夾";

/// 備份時要認得哪些檔案在音樂資料夾裡，所以路徑是系統的寫法。
fn home(file: &str) -> String {
    lib::normpath(&format!("{}/home/{SECRET}/{file}", if cfg!(windows) { "C:" } else { "" }))
}

fn fill(path: &Path) {
    let mut db = lib::connect(path).unwrap();
    let release: Value = serde_json::from_str(&fixture!("release")).unwrap();
    let add = |file: String, t: Value| {
        db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (home(&file), t.to_string())).unwrap();
    };
    for (i, t) in release["media"][0]["tracks"].as_array().unwrap().iter().enumerate() {
        add(format!("けもの/{i:02}.flac"), json!({"ok": true, "title": t["title"], "album": "TVアニメ「けものフレンズ」オリジナルサウンドトラック", "albumartist": ["立山秋航"], "artist": ["立山 秋航"],
            "track": i + 1, "dur": t["length"].as_f64().unwrap() / 1000.0 + 0.4, "year": 2017}));
    }
    add("物語/1.flac".into(), json!({"ok": true, "title": "恋愛サーキュレーション", "album": "化物語 キャラクターソング", "artist": ["千石撫子 (CV. 花澤香菜)"], "track": 1, "dur": 254.3}));
    add("他/1.flac".into(), json!({"ok": true, "title": "何か", "album": "誰も知らない", "artist": ["山田太郎"], "composer": ["鈴木"], "track": 1, "dur": 100.0}));
    lib::rebuild(&mut db, &[]).unwrap();
}

impl Rig {
    fn new(background: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("covers")).unwrap();
        fill(&dir.path().join("library.db"));
        Self::open(dir, background)
    }

    fn open(dir: tempfile::TempDir, background: bool) -> Self {
        let (path, web) = (dir.path().join("library.db"), Arc::new(Recorded::default()));
        let db = Arc::new(Db::open(path.clone()).unwrap());
        let ext = Ext::open(&path, &dir.path().join("covers"), db.clone(), web.clone(), 0.0, background).unwrap();
        ext.start(Box::new(|_| ()));
        Self { dir, web, ext, db }
    }

    fn id(&self, sql: &str) -> i64 {
        self.db.read(|db| Ok(lib::ids(db, sql, vec![])?[0])).unwrap()
    }

    fn person(&self, name: &str) -> i64 {
        self.id(&format!("SELECT id FROM people WHERE key='{}'", rondo_core::names::key(name)))
    }

    /// 反覆查看，直到沒有在等的東西。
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
        let id = self.id(&format!("SELECT id FROM albums WHERE title LIKE '%{like}%'"));
        self.settle(|| self.ext.album_view(id).unwrap())
    }

    fn look(&self, name: &str) -> Value {
        let id = self.person(name);
        self.settle(|| self.ext.person_view(id).unwrap())
    }

    fn sent(&self) -> usize {
        self.web.seen.lock().unwrap().len()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.ext.stop();
    }
}

#[test]
fn album_gets_release_staff_work_and_cover() {
    let r = Rig::new(false);
    let v = r.album("けものフレンズ");
    assert_eq!((&v["state"], &v["by"], &v["ref"]), (&json!("ok"), &json!("auto"), &json!(RELEASE)));
    assert_eq!((&v["release"]["first"], &v["release"]["types"]), (&json!("2017-06-07"), &json!(["Album", "Soundtrack"])));
    // 沒有品番可以確認是哪個版本：不顯示品番與發行日
    assert!(v["release"]["edition"] == false && v["release"]["catalog"].is_null() && v["release"]["date"].is_null());
    let composer = v["staff"].as_array().unwrap().iter().find(|s| s["role"] == "composer").unwrap();
    assert_eq!(composer["people"][0]["id"], r.person("立山秋航"));
    assert_eq!((&v["works"][0]["title"], &v["works"][0]["year"]), (&json!("けものフレンズ"), &json!(2017)));
    // 沒有封面的補上，而且是重新編碼過的 JPEG
    let cover = r.settle(|| {
        let a = r.db.read(lib::albums).unwrap().into_iter().find(|a| a["title"].as_str().unwrap().contains("けもの")).unwrap();
        Some(json!({"busy": a["cover"].is_null(), "cover": a["cover"]}))
    })["cover"].clone();
    let file = r.dir.path().join(format!("covers/{}_l.jpg", cover.as_str().unwrap()));
    assert!(std::fs::read(file).unwrap().starts_with(&[0xff, 0xd8]));
    let w = r.settle(|| r.ext.work_view("けものフレンズ").unwrap());
    assert!(w["albums"].as_array().unwrap().len() == 1 && !w["cast"].as_array().unwrap().is_empty());
    // 系列只列動畫，音樂庫裡沒有的不連
    let series: Vec<_> = w["series"].as_array().unwrap().iter().map(|x| (x["rel"].as_str().unwrap(), x["year"].as_i64().unwrap(), x["key"].is_null())).collect();
    assert_eq!(series, [("SIDE_STORY", 2017, true), ("SIDE_STORY", 2018, true), ("SEQUEL", 2019, true)]);
}

/// 線上製作人員：第 `n` 個虛構的編號。
fn mbid(n: usize) -> String {
    format!("00000000-0000-4000-9000-{n:012}")
}

impl Rig {
    /// 像真的對到那樣，寫進一張專輯的製作人員：職務、名字、編號。
    fn staff(&self, like: &str, all: &[(&str, &str, &str)]) -> i64 {
        let id = self.id(&format!("SELECT id FROM albums WHERE title LIKE '%{like}%'"));
        let key = self.db.read(|db| Ok(rondo_core::ext::local::album_key(db, id)?.unwrap())).unwrap();
        let list: Vec<Value> = all.iter().map(|x| json!({"role": x.0, "name": x.1, "ref": x.2})).collect();
        self.ext.store.put("album", &key, &Item::ok(RELEASE, "auto", json!({"id": RELEASE, "title": like, "staff": list}))).unwrap();
        id
    }

    /// 這個編號的人：名字、本機的人、每張專輯與職務。
    fn crew(&self, id: &str) -> (String, Value, Vec<(i64, Vec<String>)>) {
        let v = self.ext.crew_view(id).unwrap().unwrap();
        let albums = v["albums"].as_array().unwrap().iter().map(|a| (a["id"].as_i64().unwrap(), serde_json::from_value(a["roles"].clone()).unwrap())).collect();
        (v["name"].as_str().unwrap_or_default().into(), v["person"].clone(), albums)
    }
}

/// 專輯頁上某個職務的人。
fn role<'a>(v: &'a Value, role: &str) -> &'a Vec<Value> {
    v["staff"].as_array().unwrap().iter().find(|g| g["role"] == role).unwrap()["people"].as_array().unwrap()
}

#[test]
fn online_crew_is_followed_by_id_only() {
    let r = Rig::new(false);
    let (a, b, x) = (mbid(1), mbid(2), mbid(3));
    // 兩個同名的人、同一個人的兩種寫法、沒有編號的人
    let one = r.staff("けもの", &[("mix", "佐藤", &a), ("mastering", "佐藤", &b), ("guitar", "佐藤", &a), ("recording", "無編號", ""), ("producer", "壞編號", "../x")]);
    let two = r.staff("化物語", &[("mix", "佐藤", &a), ("mix", "Sato", &a), ("piano", "別人", &x)]);
    let sent = r.sent();
    assert_eq!(r.crew(&a), ("佐藤".into(), Value::Null, vec![(one, vec!["mix".into(), "guitar".into()]), (two, vec!["mix".into()])]));
    assert_eq!(r.crew(&b).2, [(one, vec!["mastering".to_string()])], "同名的兩個人不混在一起");
    assert_eq!(r.crew(&mbid(9)).2, [], "沒有這個人");
    assert!(r.ext.crew_view("../x").unwrap().is_none() && r.ext.crew_view("").unwrap().is_none() && r.ext.crew_view("%").unwrap().is_none());
    assert_eq!(r.sent(), sent, "打開這一頁不連網");

    let v = r.ext.album_view(one).unwrap().unwrap();
    assert_eq!((&role(&v, "mix")[0]["ref"], &role(&v, "mastering")[0]["ref"]), (&json!(a), &json!(b)));
    assert!(role(&v, "recording")[0].get("ref").is_none() && role(&v, "producer")[0].get("ref").is_none(), "沒有編號的不連");

    // 專輯改成不要配對、改選別的：舊名單馬上不見
    r.ext.pick("album", &one.to_string(), "none").unwrap();
    assert_eq!(r.crew(&a).2, [(two, vec!["mix".to_string()])]);
    assert_eq!(r.crew(&b).2, []);
    r.ext.pick("album", &two.to_string(), OTHER).unwrap();
    assert_eq!(r.crew(&a).2, []);
}

#[test]
fn crew_who_is_in_the_library_stays_the_local_person() {
    let r = Rig::new(false);
    let hana = r.person("花澤香菜");
    let one = r.staff("けもの", &[("background vocals", "Hanazawa Kana", HANAZAWA), ("producer", "花澤香菜", OTHER), ("mix", "山田太郎", OTHER)]);
    let own = r.staff("化物語", &[("piano", "花澤香菜", HANAZAWA)]);
    assert_eq!(r.look("花澤香菜")["ref"], HANAZAWA);
    let v = r.ext.album_view(one).unwrap().unwrap();
    assert!(role(&v, "background vocals")[0]["id"] == hana && role(&v, "background vocals")[0].get("ref").is_none());
    // 名字和本機的人一樣、編號不同：是另一個人
    assert!(role(&v, "producer")[0].get("id").is_none() && role(&v, "producer")[0]["ref"] == OTHER);
    assert_eq!(r.crew(HANAZAWA).1, hana);
    // 本機人物頁列出線上資料裡參與的專輯；本來就在他名下的不重複
    let crew = |r: &Rig| -> Vec<(i64, Value)> { r.look("花澤香菜")["crew"].as_array().unwrap().iter().map(|a| (a["id"].as_i64().unwrap(), a["roles"].clone())).collect() };
    assert_eq!(crew(&r), [(one, json!(["background vocals"]))], "{own}");
    // 改成同名的另一個人，或不要配對
    r.ext.pick("person", &hana.to_string(), OTHER).unwrap();
    assert_eq!(crew(&r), [(one, json!(["producer", "mix"]))]);
    r.ext.pick("person", &hana.to_string(), "none").unwrap();
    assert_eq!(crew(&r), []);
}

#[test]
fn crew_of_five_thousand_albums_is_quick() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("covers")).unwrap();
    let mut db = lib::connect(dir.path().join("library.db").as_path()).unwrap();
    let tx = db.transaction().unwrap();
    for i in 0..5000 {
        tx.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (home(&format!("{i}/1.flac")), json!({"ok": true, "title": "歌", "album": format!("專輯 {i}"), "artist": ["歌手"], "track": 1, "dur": 100.0}).to_string())).unwrap();
    }
    tx.commit().unwrap();
    lib::rebuild(&mut db, &[]).unwrap();
    drop(db);
    let r = Rig::open(dir, false);
    let mut ext = lib::connect(&r.dir.path().join("external.db")).unwrap();
    let tx = ext.transaction().unwrap();
    let keys: Vec<String> = r.db.read(|db| Ok(lib::rows(db, "SELECT key FROM albums", vec![])?.iter().map(|x| x["key"].as_str().unwrap().to_string()).collect())).unwrap();
    for (i, k) in keys.iter().enumerate() {
        // 一張 60 人；1 號每 10 張參與一次
        let staff: Vec<Value> = (0..60).map(|n| json!({"role": "guitar", "name": format!("樂手 {n}"), "ref": mbid(if n == 0 && i % 10 == 0 { 1 } else { 100 + (i * 7 + n) % 9000 })})).collect();
        tx.execute("INSERT INTO x_item(kind,key,state,ref,by,data,due) VALUES('album',?,'ok','r','auto',?,9e18)", (k, json!({"staff": staff}).to_string())).unwrap();
    }
    tx.commit().unwrap();
    let t = Instant::now();
    assert_eq!(r.crew(&mbid(1)).2.len(), 500);
    let took = t.elapsed();
    println!("五千張專輯找一個人：{took:?}");
    assert!(took < Duration::from_secs(1), "{took:?}");
}

#[test]
fn person_needs_proof_and_gets_photo_and_text() {
    let r = Rig::new(false);
    let v = r.look("花澤香菜");
    assert_eq!((&v["state"], &v["ref"]), (&json!("ok"), &json!(HANAZAWA)), "同名的另一個人不能被選上");
    let v = { let id = r.person("花澤香菜"); r.settle(|| r.ext.person_view(id).unwrap().filter(|v| !v["photo"].is_null()).or(Some(json!({"busy": true})))) };
    assert!(v["bio"]["text"].as_str().unwrap().contains("日本女性聲優") && v["bio"]["lang"] == "zh-Hant");
    let nadeko = v["voices"].as_array().unwrap().iter().find(|x| x["name"] == "千石撫子").unwrap();
    assert_eq!(nadeko["id"], r.person("千石撫子"));
    assert!(v["voices"].as_array().unwrap().iter().any(|x| x["name"] == "椎名まゆり" && x.get("id").is_none()));
    assert!(!v.to_string().contains("married") && v["aliases"].as_array().unwrap().iter().any(|a| a == "Kana Hanazawa"));
    let s = &r.ext.sources(10, 0).unwrap()[0];
    assert_eq!((&s["photo"]["author"], &s["photo"]["license"], &s["bio"]["title"]), (&json!("Dick Thomas Johnson from Tokyo, Japan"), &json!("CC BY 2.0"), &json!("花澤香菜")));
    assert_eq!(s["photo"]["license_url"], "https://creativecommons.org/licenses/by/2.0");
    // 只有名字相同
    let v = r.look("山田太郎");
    assert!(v["state"] == "none" && v["bio"].is_null() && v["aliases"].is_null());
    // 角色：由 AniList 補作品
    let v = r.look("千石撫子");
    assert_eq!(v["works"][0]["title"], "化物語");
}

#[test]
fn user_choice_wins_and_can_be_undone() {
    let r = Rig::new(false);
    let id = r.person("花澤香菜").to_string();
    assert_eq!(r.look("花澤香菜")["ref"], HANAZAWA);
    r.ext.pick("person", &id, "none").unwrap();
    let sent = r.sent();
    let v = r.look("花澤香菜");
    assert!(v["state"] == "off" && v["bio"].is_null() && v["aliases"].is_null());
    assert_eq!(r.sent(), sent, "選了不要配對就不再查");
    r.ext.pick("person", &id, OTHER).unwrap();
    let v = r.look("花澤香菜");
    assert_eq!((&v["state"], &v["by"], &v["ref"]), (&json!("ok"), &json!("user"), &json!(OTHER)));
    r.ext.pick("person", &id, "auto").unwrap();
    assert_eq!(r.look("花澤香菜")["ref"], HANAZAWA);
    // 本來查不到的人，專輯對上之後就有編號可查；使用者說不要配對的則不動
    assert_eq!(r.look("山田太郎")["state"], "none");
    r.ext.store.set_hints("某專輯", &[(rondo_core::names::key("山田太郎"), HANAZAWA.into())]).unwrap();
    assert_eq!(r.look("山田太郎")["ref"], HANAZAWA);
    r.ext.store.set_hints("某專輯", &[]).unwrap();
    assert!(r.ext.pick("person", &id, "../x").is_err() && r.ext.pick("wiki", &id, "none").is_err());
    let list = r.ext.options("person", &id, "花澤香菜").unwrap();
    assert_eq!(list["list"].as_array().unwrap().len(), 2);
    // 專輯：不要配對之後，封面和人物線索都收回
    let a = r.id("SELECT id FROM albums WHERE title LIKE '%けもの%'").to_string();
    r.album("けものフレンズ");
    r.ext.pick("album", &a, "none").unwrap();
    let v = r.album("けものフレンズ");
    assert!(v["release"].is_null() && v["staff"] == json!([]));
    assert!(r.db.read(lib::albums).unwrap().iter().all(|a| a["cover"].is_null()));
}

#[test]
fn lyrics_match_singer_and_length() {
    let r = Rig::new(false);
    let id = r.id("SELECT id FROM tracks WHERE title='恋愛サーキュレーション'");
    let v = r.settle(|| r.ext.lyrics_view(id).unwrap());
    assert_eq!(v["lines"], json!([[1.0, "第一行"], [2.5, "第二行"]]));
    r.ext.pick("lyrics", &id.to_string(), "3").unwrap();
    assert_eq!(r.settle(|| r.ext.lyrics_view(id).unwrap())["plain"], "使用者選的");
    let id = r.id("SELECT id FROM tracks WHERE title='何か'");
    let v = r.settle(|| r.ext.lyrics_view(id).unwrap());
    assert!(v["state"] == "none" && v["lines"].is_null() && v["plain"].is_null());
    // 查無結果也記住，不會再問
    let sent = r.sent();
    r.settle(|| r.ext.lyrics_view(id).unwrap());
    assert_eq!(r.sent(), sent);
}

/// 手機下載時要的歌詞只給已經有的：問再多次，也不能多送出一個要求。
#[test]
fn lyrics_for_downloads_never_ask_outside() {
    let r = Rig::new(false);
    let song = r.dir.path().join("歌.flac");
    std::fs::write(&song, b"x").unwrap();
    let id = r.id("SELECT id FROM tracks WHERE title='恋愛サーキュレーション'");
    let db = lib::connect(&r.dir.path().join("library.db")).unwrap();
    for t in ["files", "tracks"] {
        db.execute(&format!("UPDATE {t} SET path=? WHERE id=?"), params![song.to_str().unwrap(), id]).unwrap();
    }
    let kept = |was: &str| r.ext.lyrics_kept(id, was).unwrap().unwrap();
    for _ in 0..3 {
        let (mark, v) = kept("");
        assert!(v.unwrap()["lines"].is_null() && kept(&mark).1.is_none());
    }
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(r.sent(), 0);
    // 在電腦上看過歌詞之後就有了；換一份、調時間都認得出來
    r.settle(|| r.ext.lyrics_view(id).unwrap());
    let sent = r.sent();
    let (mark, v) = kept("");
    assert_eq!(v.unwrap()["lines"], json!([[1.0, "第一行"], [2.5, "第二行"]]));
    r.ext.set_shift(id, 1.5).unwrap();
    let (moved, v) = kept(&mark);
    assert_eq!(v.unwrap()["shift"], 1.5);
    r.ext.pick("lyrics", &id.to_string(), "none").unwrap();
    assert!(kept(&moved).1.unwrap()["lines"].is_null());
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(r.sent(), sent);
}

/// 旁邊的歌詞檔：Big5 的照原來的字顯示，調過的時間還在；看不懂的和沒有歌詞檔一樣，選過的歌詞、調過的時間都不動。
#[test]
fn lyric_files_in_old_encodings() {
    let r = Rig::new(false);
    let song = r.dir.path().join("歌.flac");
    std::fs::write(&song, b"x").unwrap();
    let id = r.id("SELECT id FROM tracks WHERE title='恋愛サーキュレーション'");
    let db = lib::connect(&r.dir.path().join("library.db")).unwrap();
    for t in ["files", "tracks"] {
        db.execute(&format!("UPDATE {t} SET path=? WHERE id=?"), params![song.to_str().unwrap(), id]).unwrap();
    }
    // 本機的歌詞不必等
    let see = || r.settle(|| r.ext.lyrics_view(id).unwrap().map(|v| if v["from"] == "local" { json!({"busy": false, "from": "local", "lines": v["lines"], "shift": v["shift"]}) } else { v }));
    let mine = || r.ext.store.with(|db| db.prepare("SELECT kind||key||ref||by||COALESCE(data,'') FROM x_item WHERE kind IN ('lyrics','shift') ORDER BY 1")?.query_map([], |r| r.get(0))?.collect::<Result<Vec<String>, _>>()).unwrap();
    // 0.8.0 給手機的記號
    let seen = |p: &Path| std::fs::metadata(p).ok().map(|m| (m.len(), m.modified().ok()));
    let old = || rondo_core::ext::tag("kept", &format!("{:?}{:?}NoneNone", seen(&song), seen(&song.with_extension("lrc"))));
    assert_eq!(r.ext.lyrics_kept(id, "").unwrap().unwrap().0, old(), "沒有歌詞檔的，手機不必重拿");
    let put = |e: &'static encoding_rs::Encoding, t: &str| std::fs::write(song.with_extension("lrc"), e.encode(t).0).unwrap();
    put(encoding_rs::BIG5, "[00:01.00]半島鐵盒\r\n[00:05.00]火車叨位去\r\n");
    let right = json!([[1.0, "半島鐵盒"], [5.0, "火車叨位去"]]);
    let v = r.ext.lyrics_kept(id, &old()).unwrap().unwrap().1.expect("手機留著舊的亂碼");
    assert_eq!(v["lines"], right);
    r.ext.set_shift(id, -0.7).unwrap();
    let v = see();
    assert_eq!((&v["from"], &v["lines"], &v["shift"], r.sent()), (&json!("local"), &right, &json!(-0.7), 0));
    // 換成看不懂的：和沒有歌詞檔一樣，看線上有沒有
    put(encoding_rs::WINDOWS_1251, "[00:01.00]Первая строка песни\r\n[00:05.00]Вторая строка песни\r\n");
    let was = mine();
    let v = see();
    assert_eq!((&v["from"], &v["lines"][0], &v["shift"]), (&json!("lrclib"), &json!([1.0, "第一行"]), &json!(0.0)));
    assert!(was.iter().all(|x| mine().contains(x)), "調過的時間不見了");
    // 使用者選過、調過的：顯示那一份，不會再問，也不會被蓋掉
    std::fs::remove_file(song.with_extension("lrc")).unwrap();
    r.ext.pick("lyrics", &id.to_string(), "3").unwrap();
    assert_eq!(see()["plain"], "使用者選的");
    r.ext.set_shift(id, 1.25).unwrap();
    let (was, sent) = (mine(), r.sent());
    put(encoding_rs::WINDOWS_1251, "[00:01.00]Первая строка песни\r\n[00:05.00]Вторая строка песни\r\n");
    let v = see();
    assert_eq!((&v["from"], &v["plain"], &v["shift"]), (&json!("lrclib"), &json!("使用者選的"), &json!(1.25)));
    r.ext.set_shift(id, 2.5).unwrap();
    assert_eq!(see()["shift"], 2.5);
    r.ext.set_shift(id, 1.25).unwrap();
    assert_eq!((mine(), r.sent()), (was, sent));
    // 看得懂的歌詞檔放回來：又是它優先，選過的還留著
    put(encoding_rs::SHIFT_JIS, "[00:01.00]夜の歌\r\n");
    assert_eq!(see()["lines"], json!([[1.0, "夜の歌"]]));
    std::fs::remove_file(song.with_extension("lrc")).unwrap();
    assert_eq!((&see()["plain"], &see()["shift"], r.sent()), (&json!("使用者選的"), &json!(1.25), sent));
}

/// MP3 裡的歌詞：歌詞檔、音檔裡的、線上的，先後和 FLAC 一樣。但以前讀不到，那時候看得到的不能變：
/// 會跟著跑的、選過的、調過時間的線上歌詞照舊。以前下載到手機的重拿一次。
#[test]
fn lyrics_inside_an_mp3() {
    let r = Rig::new(false);
    let song = r.dir.path().join("歌.mp3");
    let put = |words: &str| {
        let tag = [("title", "恋愛サーキュレーション".into()), ("lyrics", format!("jpn\0{words}").into_bytes())];
        std::fs::write(&song, common::mp3(&common::id3(3, &tag[..if words.is_empty() { 1 } else { 2 }]), b"")).unwrap();
    };
    let id = r.id("SELECT id FROM tracks WHERE title='恋愛サーキュレーション'");
    let db = lib::connect(&r.dir.path().join("library.db")).unwrap();
    for t in ["files", "tracks"] {
        db.execute(&format!("UPDATE {t} SET path=? WHERE id=?"), params![song.to_str().unwrap(), id]).unwrap();
    }
    let see = || r.settle(|| r.ext.lyrics_view(id).unwrap().map(|v| if v["from"] == "local" { json!({"busy": false, "lines": v["lines"]}) } else { v }));
    // 0.8.0 讀不到，手機留著的是沒有歌詞
    put("[00:01.00]よるのみち\n[00:12.34]かぜがふいている");
    let right = json!([[1.0, "よるのみち"], [12.34, "かぜがふいている"]]);
    let old = rondo_core::ext::tag("kept", &format!("{:?}NoneNoneNone", std::fs::metadata(&song).ok().map(|m| (m.len(), m.modified().ok()))));
    let (mark, v) = r.ext.lyrics_kept(id, &old).unwrap().unwrap();
    assert_eq!(v.expect("手機沒有重拿")["lines"], right);
    assert!(r.ext.lyrics_kept(id, &mark).unwrap().unwrap().1.is_none(), "只重拿一次");
    assert_eq!((&see()["lines"], r.sent()), (&right, 0));
    // 音檔裡沒有的才看線上的
    put("");
    let online = json!([[1.0, "第一行"], [2.5, "第二行"]]);
    assert_eq!(see()["lines"], online);
    // 以前看得到會跟著跑的，不能變成音檔裡不會動的；音檔裡的也會跟著跑時，和 FLAC 一樣是它優先
    let kept = || r.ext.lyrics_kept(id, "").unwrap().unwrap().1.unwrap();
    put("よるのみち\nかぜがふいている");
    assert_eq!((&see()["lines"], &kept()["lines"]), (&online, &online));
    put("[00:01.00]よるのみち\n[00:12.34]かぜがふいている");
    assert_eq!((&see()["lines"], &kept()["lines"]), (&right, &right));
    // 以前調過時間的
    put("");
    r.ext.set_shift(id, 1.5).unwrap();
    put("[00:01.00]よるのみち\n[00:12.34]かぜがふいている");
    let v = r.settle(|| r.ext.lyrics_view(id).unwrap());
    assert_eq!((&v["from"], &v["lines"], &v["shift"], &kept()["shift"]), (&json!("lrclib"), &online, &json!(1.5), &json!(1.5)));
    r.ext.set_shift(id, 0.0).unwrap();
    assert_eq!(see()["lines"], right);
    // 自己選過的
    let was = r.ext.lyrics_kept(id, "").unwrap().unwrap().0;
    r.ext.pick("lyrics", &id.to_string(), "3").unwrap();
    assert_eq!(see()["plain"], "使用者選的");
    let sent = r.sent();
    assert_eq!(r.ext.lyrics_kept(id, &was).unwrap().unwrap().1.expect("手機也要換")["plain"], "使用者選的");
    r.ext.set_shift(id, 0.5).unwrap();
    assert_eq!(r.settle(|| r.ext.lyrics_view(id).unwrap())["shift"], 0.5);
    std::fs::write(song.with_extension("lrc"), "[00:02.00]歌詞檔").unwrap();
    assert_eq!(see()["lines"], json!([[2.0, "歌詞檔"]]));
    std::fs::remove_file(song.with_extension("lrc")).unwrap();
    put("");
    assert_eq!((&see()["plain"], r.sent()), (&json!("使用者選的"), sent));
}

#[test]
fn background_finishes_survives_rebuild_and_restart() {
    let r = Rig::new(true);
    let done = |r: &Rig| {
        let s = r.ext.status().unwrap();
        s["albums"] == s["albums_done"] && s["people"] == s["people_done"]
    };
    let end = Instant::now() + Duration::from_secs(30);
    // 別處認不出的作品，最後由 Bangumi 補
    while !done(&r) || r.db.read(|db| lib::ids(db, "SELECT COUNT(*) FROM x_item WHERE state='todo'", vec![])).unwrap()[0] > 0 || r.ext.store.get("bgm:work", "けものフレンズ").is_none() {
        assert!(Instant::now() < end, "{}", r.ext.status().unwrap());
        std::thread::sleep(Duration::from_millis(20));
    }
    let seen = r.web.seen.lock().unwrap().join("\n");
    assert!(!seen.contains(SECRET) && !seen.contains("home") && !seen.contains(".flac"), "{seen}");
    assert!(!seen.contains("anilist"), "AniList 不整批抓");
    let path: PathBuf = r.dir.path().join("library.db");
    let before = r.look("花澤香菜");
    {
        let mut db = lib::connect(&path).unwrap();
        db.execute("INSERT INTO likes SELECT path,1 FROM tracks WHERE id=1", []).unwrap();
        lib::rebuild(&mut db, &[]).unwrap();
        lib::scan(&path, &r.dir.path().join("covers"), &["/沒有這個資料夾".into()], &|_, _, _| (), Some(1)).unwrap();
    }
    // 掃描把不在清單裡的檔案拿掉後再加回來，外部資料仍在
    let db = lib::connect(&path).unwrap();
    db.execute_batch("DELETE FROM files").unwrap();
    drop(db);
    fill(&path);
    assert_eq!(r.look("花澤香菜")["bio"], before["bio"]);
    r.ext.stop();
    std::thread::sleep(Duration::from_millis(100));
    let r = { let Rig { .. } = &r; let dir = tempfile::tempdir().unwrap(); copy(r.dir.path(), dir.path()); Rig::open(dir, true) };
    std::thread::sleep(Duration::from_millis(400));
    assert!(done(&r));
    // 剛加到最愛的那首會去找歌詞，其他都不必重抓
    let seen = r.web.seen.lock().unwrap().clone();
    assert!(seen.iter().all(|u| u.contains("lrclib")), "{seen:?}");
}

/// `-shm` 不必複製，打開時會照 `-wal` 重做；Windows 上有人正在寫的時候讀它會被擋下來。
fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for f in std::fs::read_dir(from).unwrap().flatten().filter(|f| !f.file_name().to_string_lossy().ends_with("-shm")) {
        if f.path().is_dir() { copy(&f.path(), &to.join(f.file_name())) } else { std::fs::copy(f.path(), to.join(f.file_name())).unwrap(); }
    }
}

#[test]
fn offline_busy_and_switched_off() {
    let r = Rig::new(true);
    let id = r.person("花澤香菜");
    r.ext.set_on(false).unwrap();
    std::thread::sleep(Duration::from_millis(150));
    let sent = r.sent();
    assert!(r.ext.person_view(id).unwrap().unwrap()["busy"] == false && r.ext.options("person", &id.to_string(), "x").is_err());
    assert!(r.ext.work_view("けものフレンズ").unwrap().unwrap()["busy"] == false);
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(r.sent(), sent, "關掉後完全不連線");
    drop(r);

    let r = Rig::new(false);
    *r.web.offline.lock().unwrap() = true;
    let id = r.person("花澤香菜");
    assert_eq!(r.ext.person_view(id).unwrap().unwrap()["busy"], true);
    std::thread::sleep(Duration::from_millis(100));
    assert!(r.sent() >= 1 && r.ext.store.get("person", "花澤香菜").is_none(), "離線不算查無結果");
    *r.web.offline.lock().unwrap() = false;
    assert_eq!(r.look("花澤香菜")["state"], "ok");
    // 忙線：晚點再試，不會記成查無結果
    *r.web.status.lock().unwrap() = Some(503);
    let v = r.look("山田太郎");
    assert_eq!(v["state"], "todo");
}

/// 從 0.2.0、0.4.0、0.4.5 直接升上來：兩個資料庫都先留一份，原有的內容一筆不少。
#[test]
fn old_libraries_are_backed_up_once_and_keep_everything() {
    // 0.2.0 到 0.4.5 的音樂庫都是這些表，只差版本號；0.3 起才有外部資料
    const OLD: &str = "
CREATE TABLE files(id INTEGER PRIMARY KEY, path TEXT UNIQUE, mtime REAL, size INT, tags TEXT, added REAL);
CREATE TABLE albums(id INTEGER PRIMARY KEY, key TEXT UNIQUE, title TEXT, artist TEXT, year INT, label TEXT,
  catalog TEXT, folder TEXT, cover TEXT, cover_sig TEXT, added REAL, n INT DEFAULT 0, dur REAL, norm TEXT);
CREATE TABLE tracks(id INTEGER PRIMARY KEY, album_id INT, title TEXT, artist TEXT, disc INT, no INT, dur REAL,
  rate INT, bits INT, ext TEXT, path TEXT, added REAL, norm TEXT);
CREATE TABLE people(id INTEGER PRIMARY KEY, key TEXT UNIQUE, name TEXT, is_char INT DEFAULT 0, n INT DEFAULT 0, norm TEXT);
CREATE TABLE credits(track_id INT, person_id INT, role TEXT, char_id INT, pos INT);
CREATE TABLE album_artists(album_id INT, person_id INT, char_id INT, pos INT);
CREATE TABLE likes(path TEXT PRIMARY KEY, at REAL);
CREATE TABLE plays(path TEXT, at REAL);
CREATE TABLE kv(k TEXT PRIMARY KEY, v TEXT);
INSERT INTO likes VALUES('/m/3.flac',5); INSERT INTO plays VALUES('/m/3.flac',6),('/m/4.flac',7);
INSERT INTO kv VALUES('folders','[\"/m\"]'),('player','{\"volume\":55}');";
    let one = |db: &rusqlite::Connection, sql: &str| db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    for (version, ext) in [(0, false), (2, true), (3, true)] {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("library.db");
        assert!(lib::upgrade(&path).unwrap().is_none());
        let old = rusqlite::Connection::open(&path).unwrap();
        old.execute_batch(&format!("{OLD} PRAGMA user_version={version}")).unwrap();
        for i in 1..=30 {
            old.execute("INSERT INTO files VALUES(?1,'/m/'||?1||'.flac',1,1,?2,1)", params![i, json!({"ok": true, "title": format!("歌{i}"), "album": "甲", "dur": 9}).to_string()]).unwrap();
        }
        drop(old);
        if ext {
            let s = Store::open(&path).unwrap();
            s.with(|db| db.execute("INSERT INTO x_item(kind,key,state,by) VALUES('album','甲','off','user')", [])).unwrap();
        }
        let to = lib::upgrade(&path).unwrap().unwrap();
        assert!(lib::upgrade(&path).unwrap().is_none());
        let names: Vec<_> = std::fs::read_dir(to.parent().unwrap()).unwrap().map(|f| f.unwrap().path()).collect();
        assert_eq!(names.len(), if ext { 2 } else { 1 }, "{names:?}");
        let kept = rusqlite::Connection::open(&to).unwrap();
        assert_eq!((one(&kept, "SELECT COUNT(*) FROM files"), one(&kept, "PRAGMA user_version")), (30, version));
        if ext {
            let other = to.with_file_name(to.file_name().unwrap().to_str().unwrap().replace("library", "external"));
            assert_eq!(one(&rusqlite::Connection::open(other).unwrap(), "SELECT COUNT(*) FROM x_item WHERE by='user'"), 1);
        }
        drop(Store::open(&path).unwrap());
        let mut db = lib::connect(&path).unwrap();
        lib::rebuild(&mut db, &["/m".into()]).unwrap();
        assert_eq!((one(&db, "SELECT COUNT(*) FROM tracks"), one(&db, "SELECT COUNT(*) FROM likes"), one(&db, "SELECT COUNT(*) FROM plays"), one(&db, "SELECT COUNT(*) FROM x_item WHERE by='user'")), (30, 1, 2, i64::from(ext)));
        assert_eq!(lib::track_ids(&db, "liked").unwrap(), [3]);
        assert_eq!(lib::kv_get(&db, "player").unwrap()["volume"], 55);
    }
    // 新建的不是舊資料，不必備份
    let tmp = tempfile::tempdir().unwrap();
    drop(lib::open(&tmp.path().join("library.db")).unwrap());
    assert!(lib::upgrade(&tmp.path().join("library.db")).unwrap().is_none());
}

/// 沒有 tag 時，畫面上的名稱是檔名和資料夾名；那是路徑的一部分，不能送出去。
#[test]
fn file_and_folder_names_stay_here() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = lib::connect(&dir.path().join("library.db")).unwrap();
    db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES('/home/x/アニメ「秘密の名前」/檔名文字.flac',1,1,?,1)", [json!({"ok": true, "artist": ["花澤香菜"], "dur": 254.0}).to_string()]).unwrap();
    lib::rebuild(&mut db, &[]).unwrap();
    drop(db);
    let r = Rig::open(dir, false);
    let (album, track) = (r.id("SELECT id FROM albums"), r.id("SELECT id FROM tracks"));
    r.settle(|| r.ext.album_view(album).unwrap());
    r.settle(|| r.ext.lyrics_view(track).unwrap());
    let seen = r.web.seen.lock().unwrap().join("\n");
    assert!(!seen.contains("秘密") && !seen.contains("檔名文字"), "{seen}");
}

/// 查詢途中使用者改選：晚到的回應不能蓋掉。
#[test]
fn late_replies_lose_to_the_user() {
    let r = Rig::new(false);
    let id = r.person("花澤香菜").to_string();
    let during = |url: &'static str, kind: &'static str, id: &str, to: &'static str| {
        let (ext, id) = (r.ext.clone(), id.to_string());
        *r.web.then.lock().unwrap() = Some((url, Box::new(move || ext.pick(kind, &id, to).unwrap())));
    };
    for (to, state, by, want) in [("none", "off", "user", ""), (HANAZAWA, "ok", "user", HANAZAWA), ("auto", "ok", "auto", HANAZAWA)] {
        during("artist/00000000", "person", &id, to);
        r.ext.pick("person", &id, OTHER).unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        while r.web.then.lock().unwrap().is_some() {
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(50));
        let v = r.look("花澤香菜");
        assert_eq!((v["state"].as_str(), v["by"].as_str(), v["ref"].as_str()), (Some(state), Some(by), Some(want)), "{to}");
    }
    let a = r.id("SELECT id FROM albums WHERE title LIKE '%けもの%'").to_string();
    during("archive.org/download", "album", &a, "none");
    r.album("けものフレンズ");
    let end = Instant::now() + Duration::from_secs(10);
    while r.web.then.lock().unwrap().is_some() {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(r.album("けものフレンズ")["state"], "off");
    assert!(r.db.read(lib::albums).unwrap().iter().all(|a| a["cover"].is_null()), "封面也不能留著");
}

/// 封面或照片的網站不通，不能拖累其他資料，也不能一直重查。
#[test]
fn missing_pictures_do_not_block_the_rest() {
    let r = Rig::new(false);
    *r.web.bad.lock().unwrap() = vec![("coverartarchive", 500), ("thumb.wikimedia", 500)];
    let v = r.album("けものフレンズ");
    assert_eq!(v["state"], "ok");
    let key = v["key"].as_str().map(str::to_string).unwrap_or_else(|| r.db.read(|db| Ok(db.query_row("SELECT key FROM albums WHERE title LIKE '%けもの%'", [], |x| x.get(0)).unwrap())).unwrap());
    let end = Instant::now() + Duration::from_secs(10);
    while r.ext.store.get("art", &key).is_none_or(|x| x.tries == 0) {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(5));
    }
    let x = r.ext.store.get("album", &key).unwrap();
    assert!(x.state == "ok" && x.tries == 0 && x.due > lib::now() + 86400.0 * 100.0, "專輯不必重查");
    r.look("花澤香菜");
    let id = r.person("花澤香菜");
    let v = r.settle(|| r.ext.person_view(id).unwrap().filter(|v| !v["bio"].is_null()).or(Some(json!({"busy": true}))));
    assert!(v["photo"].is_null());
    let w = r.ext.store.get("wiki", &rondo_core::names::key("花澤香菜")).unwrap();
    assert!(w.due < lib::now() + 86400.0, "照片過幾個小時再補");
}

/// 小型的假 MusicBrainz：支援合併搜尋、瀏覽、單筆查詢；`busy` 時六次有五次說整體忙線。
struct World {
    releases: Vec<Value>,
    busy: bool,
    seen: Mutex<Vec<String>>,
}

fn uuid(n: usize) -> String {
    format!("00000000-0000-4000-8000-{n:012}")
}

impl World {
    fn new(busy: bool) -> Self {
        // (演出者, 名稱, 品番, 曲數, 附 DVD)；同一位演出者有兩張同名、曲長不同的
        let mut list: Vec<(usize, String, String, usize, bool)> = (0..14).map(|i| (1, format!("青い歌集その{i}"), format!("AAAA-{}", 100 + i), 3 + i % 4, i == 3)).collect();
        list.push((1, "青い歌集その5".into(), "AAAA-900".into(), 5, false));
        list.extend([(2, "赤い歌".into(), "BBBB-1".into(), 4, false), (2, "赤い夜".into(), String::new(), 5, false), (3, "白い朝".into(), "CCCC-1".into(), 4, false)]);
        let releases = list.into_iter().enumerate().map(|(i, (who, title, cat, n, dvd))| {
            let artist = json!({"id": uuid(who), "name": format!("演者{}", ["", "甲", "乙", "丙"][who])});
            let tracks: Vec<Value> = (0..n).map(|k| json!({"title": format!("{title}の曲{k}"), "length": 100_000 + i * 7_000 + k * 11_000, "recording": {"relations": [
                {"type": "composer", "target-type": "artist", "artist": {"id": uuid(50 + i % 3), "name": format!("作曲{}", ["一郎", "二郎", "三郎"][i % 3])}}]}})).collect();
            let mut media = vec![json!({"format": "CD", "track-count": n, "tracks": tracks})];
            if dvd {
                media.push(json!({"format": "DVD-Video", "track-count": 1, "tracks": [{"title": "PV", "length": 1000}]}));
            }
            json!({"id": uuid(100 + i), "title": title, "artist-credit": [{"name": artist["name"], "artist": artist}], "release-group": {"id": uuid(500 + i), "primary-type": "Album"},
                   "label-info": [{"catalog-number": cat}], "media": media, "country": "JP"})
        }).collect();
        Self { releases, busy, seen: Mutex::default() }
    }

    fn brief(r: &Value) -> Value {
        let mut r = r.clone();
        r["track-count"] = json!(r["media"].as_array().unwrap().iter().map(|m| m["track-count"].as_u64().unwrap()).sum::<u64>());
        r["media"].as_array_mut().unwrap().iter_mut().for_each(|m| drop(m.as_object_mut().unwrap().remove("tracks")));
        r
    }

    fn library(&self, path: &Path) {
        let mut db = lib::connect(path).unwrap();
        let mut n = 0;
        let mut add = |album: &str, who: &str, cat: &str, tracks: Vec<(String, f64)>| {
            for (i, (title, dur)) in tracks.into_iter().enumerate() {
                n += 1;
                let t = json!({"ok": true, "title": title, "album": album, "albumartist": [who], "artist": [who], "composer": [format!("作曲{}", ["一郎", "二郎", "三郎"][n % 3])], "catalog": cat, "track": i + 1, "dur": dur});
                db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/{SECRET}/{album}{cat}/{n}.flac"), t.to_string())).unwrap();
            }
        };
        for (i, r) in self.releases.iter().enumerate() {
            let tracks = |shift: f64| r["media"][0]["tracks"].as_array().unwrap().iter().map(|t| (t["title"].as_str().unwrap().to_string(), t["length"].as_f64().unwrap() / 1000.0 + shift)).collect::<Vec<_>>();
            let who = r["artist-credit"][0]["name"].as_str().unwrap();
            // 一半沒有品番；第 7 張曲長完全不同，不能配上
            let cat = if i % 2 == 0 { r["label-info"][0]["catalog-number"].as_str().unwrap() } else { "" };
            if i != 14 {
                add(r["title"].as_str().unwrap(), who, cat, tracks(if i == 7 { 60.0 } else { 0.7 }));
            }
        }
        add("誰も知らない歌", "演者甲", "", vec![("一".into(), 50.0), ("二".into(), 60.0)]);
        lib::rebuild(&mut db, &[]).unwrap();
    }
}

impl Web for World {
    fn send(&self, r: &Request) -> Result<Reply, String> {
        let url = plain(r.url);
        let n = { let mut s = self.seen.lock().unwrap(); s.push(url.clone()); s.len() };
        let reply = |status: u16, crowded: bool, v: Value| Ok(Reply { status, location: None, retry_after: crowded.then_some(1), crowded, body: v.to_string().into_bytes() });
        if !url.contains("musicbrainz.org") {
            return reply(404, false, Value::Null);
        }
        if self.busy && n % 6 != 0 {
            return reply(503, true, Value::Null);
        }
        if let Some((_, q)) = url.split_once("/release/?") {
            let has = |x: &Value| x.as_str().is_some_and(|x| !x.is_empty() && q.contains(&format!("\"{x}\"")));
            let all: Vec<Value> = self.releases.iter().filter(|r| has(&r["title"]) || has(&r["label-info"][0]["catalog-number"]) || q.contains(&format!("\"{}\"", r["label-info"][0]["catalog-number"].as_str().unwrap().to_lowercase()))).map(Self::brief).collect();
            return reply(200, false, json!({"count": all.len(), "releases": all}));
        }
        if url.contains("/release?") {
            // 每頁只給六張，要會翻頁
            let get = |k: &str| url.split(['?', '&']).find_map(|x| x.strip_prefix(k)).unwrap().to_string();
            let (id, from) = (get("artist="), get("offset=").parse::<usize>().unwrap());
            let all: Vec<&Value> = self.releases.iter().filter(|r| r["artist-credit"][0]["artist"]["id"] == json!(id)).collect();
            return reply(200, false, json!({"release-count": all.len(), "release-offset": from, "releases": all.iter().skip(from).take(6).collect::<Vec<_>>()}));
        }
        if let Some((_, x)) = url.split_once("/release/") {
            return match self.releases.iter().find(|r| x.starts_with(r["id"].as_str().unwrap())) {
                Some(r) => reply(200, false, r.clone()),
                None => reply(404, false, Value::Null),
            };
        }
        let people: Vec<Value> = [(1, "演者甲"), (2, "演者乙"), (3, "演者丙"), (50, "作曲一郎"), (51, "作曲二郎"), (52, "作曲三郎")].iter()
            .map(|(i, n)| json!({"id": uuid(*i), "name": n, "type": "Person", "aliases": [], "life-span": {"begin": "1990"}})).collect();
        if let Some((_, q)) = url.split_once("/artist/?") {
            let all: Vec<&Value> = people.iter().filter(|p| q.contains(p["id"].as_str().unwrap()) || q.contains(p["name"].as_str().unwrap())).collect();
            return reply(200, false, json!({"count": all.len(), "artists": all}));
        }
        let mut p = people.iter().find(|p| url.contains(&format!("/artist/{}", p["id"].as_str().unwrap()))).cloned().unwrap_or_default();
        p["relations"] = json!([{"type": "member of band", "target-type": "artist", "direction": "forward", "artist": {"id": uuid(9), "name": "某團"}}]);
        reply(if p["id"].is_null() { 404 } else { 200 }, false, p)
    }
}

/// 整批查和逐筆查的結果必須相同，要求少很多；對方一直忙線也做得完。
#[test]
fn bulk_gives_the_same_answers() {
    let run = |background: bool, busy: bool| {
        let dir = tempfile::tempdir().unwrap();
        let (path, web) = (dir.path().join("library.db"), Arc::new(World::new(busy)));
        web.library(&path);
        let db = Arc::new(Db::open(path.clone()).unwrap());
        let ext = Ext::open(&path, dir.path(), db.clone(), web.clone(), 0.0, background).unwrap();
        ext.start(Box::new(|_| ()));
        let ids = db.read(|db| lib::ids(db, "SELECT id FROM albums ORDER BY id", vec![])).unwrap();
        let end = Instant::now() + Duration::from_secs(40);
        let wait = |f: &dyn Fn() -> bool| while !f() {
            assert!(Instant::now() < end, "{} {:?}", ext.status().unwrap(), web.seen.lock().unwrap().iter().rev().take(5).collect::<Vec<_>>());
            std::thread::sleep(Duration::from_millis(5));
        };
        if !background {
            for id in &ids {
                wait(&|| ext.album_view(*id).unwrap().unwrap()["busy"] == false);
            }
        }
        wait(&|| { let s = ext.status().unwrap(); s["albums"] == s["albums_done"] });
        let asked: Vec<String> = web.seen.lock().unwrap().iter().filter(|u| u.contains("musicbrainz.org") && u.contains("/release")).cloned().collect();
        let got = db.read(|db| lib::rows(db, "SELECT x.key,x.state,x.ref,x.by,x.data FROM x_item x WHERE kind='album' ORDER BY key", vec![])).unwrap();
        let hints = db.read(|db| lib::rows(db, "SELECT * FROM x_hint ORDER BY key,ref,src", vec![])).unwrap();
        if background {
            // 人物先有基本資料，最後連團體也補齊
            wait(&|| db.read(|db| lib::ids(db, "SELECT COUNT(*) FROM x_item WHERE kind='person' AND state='ok' AND due>10 AND data LIKE '%某團%'", vec![])).unwrap()[0] == 6);
            let seen = web.seen.lock().unwrap().join("\n");
            assert!(!seen.contains(SECRET) && seen.contains("arid:("), "{seen}");
        }
        ext.stop();
        (got, hints, asked)
    };
    let (one, hints, single) = run(false, false);
    assert_eq!(one.iter().filter(|x| x["state"] == "ok").count(), 16, "{one:#?}");
    assert_eq!(one.iter().filter(|x| x["state"] == "none").count(), 2);
    let (many, hints2, bulk) = run(true, false);
    assert_eq!(one, many);
    assert_eq!(hints, hints2);
    assert!(bulk.len() * 3 < single.len(), "整批 {} 次，逐筆 {} 次：{bulk:#?}", bulk.len(), single.len());
    assert_eq!(run(true, true).0, one, "忙線時也要做得完");
}

/// 兩片各 13 首、附一片 DVD 的套裝。和真的一樣：搜尋時 26 首對不上（曲數相同的光碟只算一次，DVD 也算進去）。
struct Boxed(Mutex<Vec<String>>);

impl Web for Boxed {
    fn send(&self, r: &Request) -> Result<Reply, String> {
        let url = plain(r.url);
        self.0.lock().unwrap().push(url.clone());
        let disc = |format: &str, n: usize, from: usize| json!({"format": format, "track-count": n, "tracks": (0..n).map(|i| json!({"title": format!("曲{}", from + i), "length": (100 + from + i) * 1000})).collect::<Vec<_>>()});
        let set = json!({"id": uuid(77), "title": "星の庭 COMPLETE BOX", "date": "2012-03-04", "country": "JP", "track-count": 31, "artist-credit": [{"name": "Various Artists", "artist": {"id": uuid(9), "name": "Various Artists"}}],
            "release-group": {"id": uuid(78), "title": "星の庭 COMPLETE BOX"}, "media": [disc("CD", 13, 0), disc("CD", 13, 13), disc("DVD-Video", 5, 90)], "cover-art-archive": {"front": false}});
        let body = if url.contains("/release/?") {
            json!({"count": 1, "releases": if url.contains("星の庭") && url.contains("mediums:[2 TO 99]") { vec![World::brief(&set)] } else { vec![] }})
        } else if url.contains(&format!("/release/{}", uuid(77))) { set } else { Value::Null };
        Ok(Reply { status: if body.is_null() { 404 } else { 200 }, location: None, retry_after: None, crowded: false, body: body.to_string().into_bytes() })
    }
}

/// 套裝最後只用名稱找，找到的照樣逐首比過；以前留白的升級後再查一次。
#[test]
fn boxed_sets_are_found() {
    let dir = tempfile::tempdir().unwrap();
    let (path, web) = (dir.path().join("library.db"), Arc::new(Boxed(Default::default())));
    let mut db = lib::connect(&path).unwrap();
    for (album, discs, shift) in [("星の庭 COMPLETE BOX", 2, 0.0), ("星の庭 COMPLETE BOX 別の曲", 2, 500.0), ("星の庭", 1, 0.0)] {
        for i in 0..26 {
            let t = json!({"ok": true, "title": if shift > 0.0 { format!("別{i}") } else { format!("曲{i}") }, "album": album, "albumartist": ["Various Artists"], "artist": ["甲"], "disc": if discs == 2 { i / 13 + 1 } else { 1 }, "track": i % 13 + 1, "dur": 100.0 + shift + i as f64});
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/{album}/{i}.flac"), t.to_string())).unwrap();
        }
    }
    lib::rebuild(&mut db, &[]).unwrap();
    // 以前查過的：隔很久才會再查
    drop(Store::open(&path).unwrap());
    db.execute_batch("INSERT INTO x_item(kind,key,state,by,due) SELECT 'album',key,'none','auto',9e12 FROM albums; UPDATE x_item SET by='user',state='off' WHERE key LIKE '%別の曲%'; DELETE FROM x_meta WHERE k='sets'").unwrap();
    let ext = Ext::open(&path, dir.path(), Arc::new(Db::open(path.clone()).unwrap()), web.clone(), 0.0, false).unwrap();
    let state = |t: &str| db.query_row("SELECT x.state||' '||x.due FROM albums a JOIN x_item x ON x.kind='album' AND x.key=a.key WHERE a.title=?", [t], |r| r.get::<_, String>(0)).unwrap();
    assert_eq!((state("星の庭 COMPLETE BOX").as_str(), state("星の庭").as_str(), state("星の庭 COMPLETE BOX 別の曲").as_str()), ("none 1.0", "none 9000000000000.0", "off 9000000000000.0"));
    db.execute("UPDATE x_item SET due=1,state='none',by='auto'", []).unwrap();
    ext.start(Box::new(|_| ()));
    let end = Instant::now() + Duration::from_secs(20);
    for id in lib::ids(&db, "SELECT id FROM albums", vec![]).unwrap() {
        while ext.album_view(id).unwrap().unwrap()["busy"] == true {
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    assert!(state("星の庭 COMPLETE BOX").starts_with("ok") && state("星の庭 COMPLETE BOX 別の曲").starts_with("none") && state("星の庭").starts_with("none"));
    assert_eq!(web.0.lock().unwrap().iter().filter(|u| u.contains("mediums:")).count(), 2, "只有好幾片的才多查");
    ext.stop();
}

/// 0.3 留下的失敗紀錄不必等到原本的時間；使用者的選擇不動。
#[test]
fn old_failures_are_retried_after_upgrade() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("library.db");
    let s = Store::open(&path).unwrap();
    s.later("album", "甲", true).unwrap();
    s.with(|db| db.execute_batch("UPDATE x_item SET due=9e9,tries=9; INSERT INTO x_item(kind,key,state,by,due) VALUES('album','乙','off','user',9e9); INSERT INTO x_item(kind,key,state,ref,by,data,due) VALUES('person','梶浦由記','ok','r','user','{\"name\":\"梶浦由記\",\"aliases\":[\"Noir\",\"Noir OST I\",\"Yuki Kajiura\"]}',9e9),('person','壞','ok','r','auto','\"aliases\"',9e9); DELETE FROM x_meta WHERE k='rules'")).unwrap();
    drop(s);
    let s = Store::open(&path).unwrap();
    assert!(s.get("album", "甲").is_some_and(|x| x.due < 10.0 && x.tries == 0) && s.get("album", "乙").is_some_and(|x| x.due > 1e9));
    // 存檔裡混進別名的作品名也拿掉，其他的不動
    let k = s.get("person", "梶浦由記").unwrap();
    assert!(k.data == json!({"name": "梶浦由記", "aliases": ["Yuki Kajiura"]}) && k.by == "user" && k.due > 1e9);
}

/// 以前把「PSYCHO-PASS」認成「YCHO-PASS」。名稱改對之後，使用者替它選過的配對跟著過來；舊的留著給舊版用。
#[test]
fn matches_follow_the_corrected_work_name() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("library.db");
    let mut db = lib::connect(&path).unwrap();
    for (i, album) in ["PSYCHO-PASS サイコパス 2 オリジナル・サウンドトラック", "PSYCHO-PASS Original Soundtrack", "PSYCHIC FORCE ORIGINAL SOUND TRACK", "映画大好きポンポさん オリジナル・サウンドトラック", "映画星の庭 オリジナル・サウンドトラック", "星の庭 オリジナル・サウンドトラック"].iter().enumerate() {
        let t = json!({"ok": true, "title": "曲", "album": album, "artist": ["甲"], "track": 1, "dur": 100.0});
        db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (home(&format!("{i}.flac")), t.to_string())).unwrap();
    }
    lib::rebuild(&mut db, &[]).unwrap();
    db.execute_batch("DELETE FROM x_meta WHERE k='psycho'; INSERT INTO x_item(kind,key,state,ref,by,data,due) VALUES('work','ychopassサイコパス2','ok','Q1','user','{\"kind\":\"anime\"}',9e9),('work','ychopass','ok','Q2','auto','{}',9e9),
        ('work','ychicforce','off','Q1','user','{\"kind\":\"anime\"}',9e9),('work','psychicforce','ok','Q3','auto','{}',9e9),('work','大好きポンポさん','ok','Q4','user','{}',9e9),('work','星の庭','ok','Q5','user','{}',9e9)").unwrap();
    drop(db);
    let open = || Ext::open(&path, tmp.path(), Arc::new(Db::open(path.clone()).unwrap()), Arc::new(Nowhere), 0.0, false).unwrap();
    let (new, old) = ("psychopassサイコパス2", "ychopassサイコパス2");
    let x = open();
    // 自動配到的不能擋住使用者選的
    assert!([new, old, "psychicforce", "ychicforce"].iter().all(|k| x.store.get("work", k).is_some_and(|x| x.id == "Q1" && x.by == "user" && x.data["kind"] == "anime")));
    assert!(x.store.get("work", "psychopass").is_none(), "自動配到的重查就好");
    assert!(x.store.get("work", "映画大好きポンポさん").is_some_and(|x| x.id == "Q4" && x.by == "user"));
    assert!(x.store.get("work", "映画星の庭").is_none(), "以前的名字現在是另一部，分不出說的是哪一部");
    // 之後改回自動，重開也不會又跑回來
    x.store.forget("work", new).unwrap();
    drop(x);
    assert!(open().store.get("work", new).is_none());
}

/// 只有標籤、沒有聲音的 FLAC；同一個欄位可以寫好幾次。
fn flac(path: &Path, tags: &[(&str, &str)]) {
    let info = [vec![0; 10], (44100u64 << 44 | 1 << 41 | 15 << 36 | 4_410_000).to_be_bytes().to_vec(), vec![0; 16]].concat();
    let mut text = [0u32.to_le_bytes(), (tags.len() as u32).to_le_bytes()].concat();
    for (k, v) in tags {
        text.extend([&((k.len() + 1 + v.len()) as u32).to_le_bytes()[..], k.as_bytes(), b"=", v.as_bytes()].concat());
    }
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, [b"fLaC\0\0\0\x22", &info[..], b"\x84", &(text.len() as u32).to_be_bytes()[1..], &text].concat()).unwrap();
}

/// 只認得這幾個人；名字找不到時沒有候選。
struct People(Vec<(usize, &'static str, &'static str)>, Mutex<Vec<String>>);

impl Web for People {
    fn send(&self, r: &Request) -> Result<Reply, String> {
        let url = plain(r.url);
        self.1.lock().unwrap().push(url.clone());
        let all: Vec<Value> = self.0.iter().filter(|p| url.contains(&uuid(p.0)) || url.contains(&format!("\"{}\"", p.1)))
            .map(|p| json!({"id": uuid(p.0), "name": p.1, "type": p.2, "aliases": [], "relations": [], "release-groups": []})).collect();
        let body = if url.contains("/artist/?") { json!({"count": all.len(), "artists": all}) } else if url.contains("/artist/") { all.into_iter().next().unwrap_or_default() } else { json!({"releases": [], "search": []}) };
        Ok(Reply { status: 200, location: None, retry_after: None, crowded: false, body: body.to_string().into_bytes() })
    }
}

/// 一首歌登記了好幾個人的編號，資料庫裡只存第一個：「A×B」不是 A。逐一查、整批查、以前配錯的，都要一樣。
#[test]
fn a_song_by_two_people_is_not_by_the_first_one() {
    // 編號用空白分開的寫成好幾個；用斜線的是舊的格式，接成一長串
    let songs = [
        ("甲野×乙川", "1 2"), ("甲野×乙川", "1/2"), ("甲野", "1"), ("乙川", "2"), ("甲野×丙山", "1"),
        // 只登記一個人，寫法和網站不同；有一首是只登記他的也算
        ("こうの", "1"), ("おつかわ", "2 1"), ("おつかわ", "2"),
        // 名字就是第一個人
        ("丁田(戊井)", "4 5"), ("行方不明", "5 1"),
    ];
    let want = [("こうの", "ok1"), ("おつかわ", "ok2"), ("丁田", "ok4"), ("乙川", "ok2"), ("甲野", "ok1"), ("甲野×丙山", "ok1"), ("甲野×乙川", "none"), ("行方不明", "ok5")];
    for (background, old) in [(false, false), (true, false), (false, true), (true, true)] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.db");
        let mut db = lib::connect(&path).unwrap();
        for (i, (who, ids)) in songs.iter().enumerate() {
            let file = dir.path().join(format!("音樂/{i}.flac"));
            let title = format!("曲{i}");
            let ids: Vec<String> = ids.split(' ').map(|x| x.split('/').map(|i| uuid(i.parse().unwrap())).collect::<Vec<_>>().join("/")).collect();
            let mut t = vec![("TITLE", title.as_str()), ("ARTIST", who), ("ALBUM", "集")];
            t.extend(ids.iter().map(|x| ("MUSICBRAINZ_ARTISTID", x.as_str())));
            flac(&file, &t);
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (file.to_str().unwrap(), rondo_core::tags::read(&file).to_string())).unwrap();
        }
        lib::rebuild(&mut db, &[]).unwrap();
        // 磁碟沒有接上：看不出來的照原本的
        std::fs::remove_file(dir.path().join("音樂/9.flac")).unwrap();
        let key = |n: &str| rondo_core::names::key(n);
        if old {
            // 0.8.0 存下來的；最後兩筆不是照標籤配的
            let s = Store::open(&path).unwrap();
            for (who, id, name, by) in [("甲野×乙川", 1, "甲野", "tag"), ("甲野", 1, "甲野", "tag"), ("乙川", 2, "乙川", "tag"), ("こうの", 1, "甲野", "tag"), ("甲野×丙山", 1, "甲野", "user"), ("行方不明", 5, "戊井", "auto")] {
                s.put("person", &key(who), &Item { due: 9e9, ..Item::ok(&uuid(id), by, json!({"name": name, "aliases": []})) }).unwrap();
            }
            s.set_meta("rules", "3").unwrap();
            drop(s);
            let s = Store::open(&path).unwrap();
            let due: Vec<String> = s.with(|db| db.prepare("SELECT key FROM x_item WHERE due<10 ORDER BY key")?.query_map([], |r| r.get(0))?.collect()).unwrap();
            assert_eq!(due, ["こうの", "甲野×乙川"], "只重查名字對不上的");
        }
        let web = Arc::new(People(vec![(1, "甲野", "Person"), (2, "乙川", "Person"), (4, "丁田", "Character"), (5, "戊井", "Person")], Mutex::default()));
        let ext = Ext::open(&path, dir.path(), Arc::new(Db::open(path.clone()).unwrap()), web.clone(), 0.0, background).unwrap();
        ext.start(Box::new(|_| ()));
        let end = Instant::now() + Duration::from_secs(20);
        for (who, _) in want {
            let id = db.query_row("SELECT id FROM people WHERE key=?", [key(who)], |r| r.get(0)).unwrap();
            while if background { ext.store.get("person", &key(who)).is_none_or(|x| x.state == "todo" || x.due < 10.0) } else { ext.person_view(id).unwrap().unwrap()["busy"] == true } {
                assert!(Instant::now() < end, "{who} {:?}", web.1.lock().unwrap());
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        let got = want.map(|(who, _)| { let x = ext.store.get("person", &key(who)).unwrap(); (who, x.state + x.id.trim_start_matches("00000000-0000-4000-8000-").trim_start_matches('0')) });
        assert_eq!(got.each_ref().map(|x| (x.0, x.1.as_str())), want, "背景 {background}，舊資料 {old}");
        if old {
            assert_eq!(ext.store.get("person", &key("甲野×丙山")).unwrap().by, "user");
        }
        ext.stop();
    }
}

/// 「映画ドラえもん …」連著寫的，作品名留著「映画」；兩個網站登記時有沒有這兩個字都要配得到。
#[test]
fn a_leading_eiga_is_found_with_or_without_it() {
    struct Films(&'static str);
    impl Web for Films {
        fn send(&self, r: &Request) -> Result<Reply, String> {
            let (url, name) = (plain(r.url), self.0);
            let body = if url.contains("anilist") {
                json!({"data": {"Page": {"media": [{"id": 1, "type": "ANIME", "format": "MOVIE", "title": {"native": name}, "startDate": {"year": 2006}}]}}})
            } else if let Some((_, q)) = url.split_once("&search=") {
                // 只找得到用這幾個字開頭的
                json!({"search": if name.starts_with(q) { vec![json!({"id": "Q1", "label": name, "match": {"text": name}})] } else { vec![] }})
            } else {
                json!({"entities": {"Q1": {"labels": {"ja": {"value": name}}, "claims": {"P31": [{"mainsnak": {"datavalue": {"value": {"id": "Q20650540"}}}}]}}}, "releases": []})
            };
            Ok(Reply { status: 200, location: None, retry_after: None, crowded: false, body: body.to_string().into_bytes() })
        }
    }
    for (album, name) in [("映画ドラえもん のび太の恐竜2006 オリジナル・サウンドトラック", "ドラえもん のび太の恐竜2006"), ("映画大好きポンポさん オリジナル・サウンドトラック", "映画大好きポンポさん"), ("映画 聲の形 オリジナル・サウンドトラック", "聲の形")] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.db");
        let mut db = lib::connect(&path).unwrap();
        db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (home("1.flac"), json!({"ok": true, "title": "曲", "album": album, "track": 1, "dur": 100.0, "year": 2010}).to_string())).unwrap();
        lib::rebuild(&mut db, &[]).unwrap();
        let ext = Ext::open(&path, dir.path(), Arc::new(Db::open(path.clone()).unwrap()), Arc::new(Films(name)), 0.0, false).unwrap();
        ext.start(Box::new(|_| ()));
        let end = Instant::now() + Duration::from_secs(20);
        while ext.album_view(1).unwrap().unwrap()["busy"] == true {
            assert!(Instant::now() < end, "{album}");
            std::thread::sleep(Duration::from_millis(5));
        }
        let key = rondo_core::ext::judge::tkey(&rondo_core::ext::judge::works(album)[0]);
        let got = ["work", "anime"].map(|k| ext.store.get(k, &key).filter(|x| x.state == "ok").map(|x| x.data["title"].clone()).unwrap_or_default());
        ext.stop();
        assert_eq!(got, [json!(name), json!(name)], "{album}");
    }
}

/// 錄下來的 MusicBrainz：兩位佐々木望（聲優與作曲家）、田淵智也。
struct Writers(Mutex<Vec<String>>);

impl Web for Writers {
    fn send(&self, r: &Request) -> Result<Reply, String> {
        let url = plain(r.url);
        self.0.lock().unwrap().push(url.clone());
        let all: Value = serde_json::from_str(&fixture!("writers")).unwrap();
        let pick = |k: &str, f: &dyn Fn(&Value) -> bool| all[k].as_array().unwrap().iter().filter(|x| f(x)).cloned().collect::<Vec<_>>();
        let has = |x: &Value| url.contains(x.as_str().unwrap());
        let body = if url.contains("/artist/?") {
            json!({"artists": pick("artists", &|a| has(&a["name"]) || has(&a["id"]))})
        } else if url.contains("/work/?") {
            json!({"works": pick("works", &|w| url.contains(&format!("\"{}\"", w["title"].as_str().unwrap())) && w["relations"].as_array().unwrap().iter().any(|x| has(&x["artist"]["id"])))})
        } else if url.contains("/recording/?") {
            json!({"recordings": []})
        } else if let Some(a) = pick("artists", &|a| url.contains(&format!("/artist/{}", a["id"].as_str().unwrap()))).pop() {
            a
        } else if url.contains("/release/?") {
            json!({"releases": []})
        } else {
            return Ok(Reply { status: 404, location: None, retry_after: None, crowded: false, body: vec![] });
        };
        Ok(Reply { status: 200, location: None, retry_after: None, crowded: false, body: body.to_string().into_bytes() })
    }
}

/// 作詞作曲的人沒有自己的專輯，靠登記在名下的歌分辨；同名的別人、只碰巧一首同名的都不採用。
#[test]
fn writers_are_told_apart_by_their_songs() {
    let find = |name: &str, songs: &[&str], background: bool| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.db");
        let mut db = lib::connect(&path).unwrap();
        for (i, t) in songs.iter().enumerate() {
            let tags = json!({"ok": true, "title": t, "album": "收錄盤", "artist": ["某歌手"], "composer": [name], "track": i + 1, "dur": 240.0});
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/{SECRET}/{i}.flac"), tags.to_string())).unwrap();
        }
        // 沒有寫曲名的檔案，畫面上用檔名代替，不能送出去
        let tags = json!({"ok": true, "album": "收錄盤", "composer": [name], "track": 90, "dur": 1.0});
        db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/{SECRET}/私人檔名{SECRET}.flac"), tags.to_string())).unwrap();
        lib::rebuild(&mut db, &[]).unwrap();
        let web = Arc::new(Writers(Mutex::default()));
        let db = Arc::new(Db::open(path.clone()).unwrap());
        let ext = Ext::open(&path, dir.path(), db.clone(), web.clone(), 0.0, background).unwrap();
        ext.start(Box::new(|_| ()));
        let id = db.read(|db| lib::ids(db, &format!("SELECT id FROM people WHERE key='{}'", rondo_core::names::key(name)), vec![])).unwrap()[0];
        let end = Instant::now() + Duration::from_secs(20);
        while { if !background { ext.person_view(id).unwrap(); } db.read(|db| lib::ids(db, "SELECT COUNT(*) FROM x_item WHERE kind='person' AND state<>'todo'", vec![])).unwrap()[0] < if background { 2 } else { 1 } } {
            assert!(Instant::now() < end, "{:?}", web.0.lock().unwrap());
            std::thread::sleep(Duration::from_millis(5));
        }
        ext.stop();
        assert!(!web.0.lock().unwrap().join("\n").contains(SECRET));
        let got = db.read(|db| lib::rows(db, &format!("SELECT ref FROM x_item WHERE kind='person' AND state='ok' AND key='{}'", rondo_core::names::key(name)), vec![])).unwrap();
        got.first().map(|r| r["ref"].as_str().unwrap()[..8].to_string())
    };
    for background in [false, true] {
        assert_eq!(find("佐々木望", &["ひとひらの涙", "春風 (Instrumental)"], background).as_deref(), Some("b53cc110"));
        assert_eq!(find("田淵智也", &["シュガーソングとビターステップ"], background).as_deref(), Some("f0a525ed"));
        assert_eq!(find("佐々木望", &["春風", "別の歌", "知らない歌"], background), None);
        assert_eq!(find("田淵智也", &["だれかの歌", "ひとひらの涙"], background), None);
        assert_eq!(find("田淵智也", &["天国と地獄"], background).as_deref(), Some("f0a525ed"));
    }
}

/// 調過的歌詞時間記得住，換一份歌詞就回到原本。
#[test]
fn a_drama_is_not_the_anime_of_the_same_name() {
    use rondo_core::ext::{fetch, judge::Hint, net::Net};
    let web = Arc::new(Recorded::default());
    let net = Net::new(web.clone(), 0.0);
    let ask = |kind| fetch::anime(&net, "けものフレンズ", &Default::default(), Hint { kind, year: None }).ok().unwrap();
    assert!(matches!(ask(Some("anime")), fetch::Found::Yes(..)) && matches!(ask(None), fetch::Found::Yes(..)));
    let n = web.seen.lock().unwrap().len();
    assert!(matches!(ask(Some("tv")), fetch::Found::No(_)) && matches!(ask(Some("game")), fetch::Found::No(_)));
    assert_eq!(web.seen.lock().unwrap().len(), n);
    // 比專輯晚好幾年才有的是重製或總集編（這部是 2017 年）
    let year = |y| matches!(fetch::anime(&net, "けものフレンズ", &Default::default(), Hint { kind: Some("anime"), year: Some(y) }).ok().unwrap(), fetch::Found::Yes(..));
    assert!(!year(2014) && year(2016) && year(2026));
}

/// AniList 只回這幾部。格式照錄下來的：角色與製作人員各最多 25 筆，不是全部。
struct Shows(Vec<Value>);

impl Web for Shows {
    fn send(&self, r: &Request) -> Result<Reply, String> {
        let body = if r.url.contains("anilist") { json!({"data": {"Page": {"media": self.0}}}) } else { json!({"search": []}) };
        Ok(Reply { status: 200, location: None, retry_after: None, crowded: false, body: body.to_string().into_bytes() })
    }
}

/// 一部動畫：編號、原文、英文、形式、年份、製作人員。
fn show(id: i64, native: &str, english: &str, format: &str, year: i64, staff: &[&str]) -> Value {
    let edges: Vec<Value> = staff.iter().map(|n| json!({"role": "Music", "node": {"id": 1, "name": {"native": n, "full": n}}})).collect();
    json!({"id": id, "type": "ANIME", "format": format, "title": {"native": native, "romaji": english, "english": english}, "synonyms": [], "siteUrl": format!("https://anilist.co/anime/{id}"),
           "startDate": {"year": year}, "relations": {"edges": []}, "characters": {"edges": []}, "staff": {"edges": edges}})
}

/// 音樂庫裡是這些專輯（名稱、年份、作曲者），看第一張提到的作品配到哪一部；0 是沒有配到。
fn paired(albums: &[(&str, i64, &str)], shows: &[Value]) -> i64 {
    let dir = tempfile::tempdir().unwrap();
    let mut db = lib::connect(&dir.path().join("library.db")).unwrap();
    for (i, (album, year, who)) in albums.iter().enumerate() {
        let t = json!({"ok": true, "title": "曲", "album": album, "artist": [who], "track": 1, "dur": 100.0, "year": if *year > 0 { json!(year) } else { Value::Null }});
        db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (home(&format!("{i}/1.flac")), t.to_string())).unwrap();
    }
    lib::rebuild(&mut db, &[]).unwrap();
    let path = dir.path().join("library.db");
    let ext = Ext::open(&path, dir.path(), Arc::new(Db::open(path.clone()).unwrap()), Arc::new(Shows(shows.to_vec())), 0.0, false).unwrap();
    ext.start(Box::new(|_| ()));
    let end = Instant::now() + Duration::from_secs(20);
    while ext.album_view(1).unwrap().unwrap()["busy"] == true {
        assert!(Instant::now() < end, "{albums:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
    let key = rondo_core::ext::judge::tkey(&rondo_core::ext::judge::works(albums[0].0)[0]);
    let x = ext.store.get("anime", &key).unwrap();
    ext.stop();
    if x.state == "ok" { x.id.parse().unwrap() } else { 0 }
}

/// GraphQL 的網站出錯時也可以回 200，只是沒有內容：不是查不到，已經配好的要留著，過一陣子再問。
#[test]
fn an_empty_reply_does_not_clear_a_paired_show() {
    struct Moody(Mutex<Value>);
    impl Web for Moody {
        fn send(&self, _: &Request) -> Result<Reply, String> {
            Ok(Reply { status: 200, location: None, retry_after: None, crowded: false, body: self.0.lock().unwrap().to_string().into_bytes() })
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    let mut db = lib::connect(&path).unwrap();
    let t = json!({"ok": true, "title": "曲", "album": "蟲師 オリジナルサウンドトラック", "artist": ["増田俊郎"], "track": 1, "dur": 100.0});
    db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (home("甲/1.flac"), t.to_string())).unwrap();
    lib::rebuild(&mut db, &[]).unwrap();
    let web = Arc::new(Moody(Mutex::new(json!({"search": [], "data": {"Page": {"media": [show(457, "蟲師", "MUSHI-SHI", "TV", 2005, &["増田俊郎"])]}}}))));
    let ext = Ext::open(&path, dir.path(), Arc::new(Db::open(path.clone()).unwrap()), web.clone(), 0.0, false).unwrap();
    ext.start(Box::new(|_| ()));
    let see = || {
        ext.store.with(|db| db.execute("UPDATE x_item SET due=1 WHERE kind='anime'", [])).unwrap();
        let end = Instant::now() + Duration::from_secs(20);
        while ext.album_view(1).unwrap().unwrap()["busy"] == true {
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(5));
        }
        ext.store.get("anime", "蟲師").map(|x| (x.state, x.id)).unwrap()
    };
    let good = ("ok".to_string(), "457".to_string());
    assert_eq!(see(), good);
    for odd in [json!({"data": null, "errors": [{"message": "Internal Server Error", "status": 500}]}), json!({"data": {"Page": null}}), json!({"data": {"Page": {"media": null}}})] {
        *web.0.lock().unwrap() = odd.clone();
        assert_eq!(see(), good, "{odd}");
    }
    // 真的沒有這部的才是查不到
    *web.0.lock().unwrap() = json!({"search": [], "data": {"Page": {"media": []}}});
    assert_eq!(see().0, "none");
    ext.stop();
}

/// 重製版的名稱多了年份或「1st season」，只有舊版和專輯寫的完全相同：看專輯上的人在哪一部裡。
#[test]
fn a_remake_is_told_apart_by_its_people() {
    let hunter = [show(136, "HUNTER×HUNTER", "Hunter x Hunter", "TV", 1999, &["古橋一浩"]), show(11061, "HUNTER×HUNTER (2011)", "Hunter x Hunter (2011)", "TV", 2011, &["平野義久"]), show(13271, "劇場版 HUNTER×HUNTER 緋色の幻影", "Hunter x Hunter: Phantom Rouge", "MOVIE", 2013, &["平野義久"])];
    let basket = [show(120, "フルーツバスケット", "Fruits Basket", "TV", 2001, &["大地丙太郎"]), show(105334, "フルーツバスケット 1st season", "Fruits Basket (2019)", "TV", 2019, &["横山克"]), show(111762, "フルーツバスケット 2nd season", "Fruits Basket Season 2", "TV", 2020, &["横山克"])];
    let titan = [show(16498, "進撃の巨人", "Attack on Titan", "TV", 2013, &["荒木哲郎"]), show(20958, "進撃の巨人 Season 2", "Attack on Titan Season 2", "TV", 2017, &["澤野弘之"]), show(99147, "進撃の巨人 Season 3", "Attack on Titan Season 3", "TV", 2018, &["澤野弘之"])];
    let precure = [show(603, "ふたりはプリキュア", "Pretty Cure", "TV", 2004, &["西尾大介"]), show(1005, "ふたりはプリキュア Splash☆Star", "", "TV", 2006, &["佐藤直紀"])];
    for (albums, shows, want) in [
        (vec![("HUNTER×HUNTER オリジナル・サウンドトラック", 2012, "平野義久")], &hunter[..], 11061),
        (vec![("HUNTER×HUNTER オリジナル・サウンドトラック", 0, "平野義久")], &hunter, 11061),
        (vec![("TVアニメ「フルーツバスケット」Original Soundtrack", 2019, "横山克")], &basket, 105334),
        // 舊版的專輯；兩版都有的，照舊
        (vec![("HUNTER×HUNTER オリジナル・サウンドトラック", 1999, "和田薫")], &hunter, 136),
        (vec![("HUNTER×HUNTER オリジナル・サウンドトラック", 1999, "和田薫"), ("HUNTER×HUNTER オリジナル・サウンドトラック 3", 2014, "平野義久")], &hunter, 136),
        // 人都對不上：離舊版十幾年，重製版剛好前一年。復刻盤的年份不算
        (vec![("HUNTER×HUNTER オリジナル・サウンドトラック", 2012, "Various Artists")], &hunter, 11061),
        (vec![("HUNTER×HUNTER オリジナル・サウンドトラック (復刻盤)", 2012, "Various Artists")], &hunter, 136),
        (vec![("フルーツバスケット オリジナルサウンドトラック", 2001, "安部純")], &basket, 120),
        // 作曲者不在第一季的名單裡，但續集、別部不是重製版
        (vec![("TVアニメ「進撃の巨人」オリジナルサウンドトラック", 2013, "澤野弘之")], &titan, 16498),
        (vec![("「進撃の巨人」Season3 オリジナルサウンドトラック", 2018, "澤野弘之")], &titan, 16498),
        (vec![("ふたりはプリキュア オリジナル・サウンドトラック", 2010, "佐藤直紀")], &precure, 603),
    ] {
        assert_eq!(paired(&albums, shows), want, "{albums:?}");
    }
}

/// 真人電影常和同名的電視動畫撞名。
#[test]
fn a_film_is_not_the_series_of_the_same_name() {
    let haga = [show(121, "鋼の錬金術師", "Fullmetal Alchemist", "TV", 2003, &["水島精二"]), show(430, "劇場版 鋼の錬金術師 シャンバラを征く者", "", "MOVIE", 2005, &["大島ミチル"])];
    let lion = [show(21366, "3月のライオン", "March comes in like a lion", "TV", 2016, &["橋本由香利"])];
    let kingdom = [show(12031, "キングダム", "Kingdom", "TV", 2012, &["関美奈子"]), show(101161, "劇場版 うたの☆プリンスさまっ♪ マジLOVEキングダム", "Uta no Prince-sama Movie: Maji LOVE Kingdom", "MOVIE", 2019, &["Elements Garden"])];
    let camp = [show(98444, "ゆるキャン△", "Laid-Back Camp", "TV", 2018, &["京極義昭"]), show(104460, "映画 ゆるキャン△", "Laid-Back Camp The Movie", "MOVIE", 2022, &["立山秋航"])];
    let voice = [show(20954, "聲の形", "A Silent Voice", "MOVIE", 2016, &["山田尚子"])];
    let jungle = [show(2453, "ジャングルブック 少年モーグリ", "The Jungle Book", "TV", 1989, &["島津秀雄"])];
    let game = [show(21875, "ノーゲーム・ノーライフ ゼロ", "No Game, No Life Zero", "MOVIE", 2017, &["いしづかあつこ"]), show(21455, "NEW GAME!", "NEW GAME!", "TV", 2016, &["藤原佳幸"])];
    let (film, tv) = (("映画『鋼の錬金術師』オリジナル・サウンドトラック", 2017, "北里玲二"), ("TVアニメ「鋼の錬金術師」ORIGINAL SOUNDTRACK 1", 2004, "大島ミチル"));
    for (albums, shows, want) in [
        (vec![film], &haga[..], 0),
        (vec![("映画「3月のライオン」オリジナル・サウンドトラック", 2017, "菅野祐悟")], &lion, 0),
        // 同一年的動畫電影只是名稱裡剛好有這幾個字
        (vec![("映画「キングダム」オリジナル・サウンドトラック", 2019, "やまだ豊")], &kingdom, 0),
        // 英文的 Motion Picture 多半是外國的真人電影
        (vec![("The Jungle Book (Original Motion Picture Soundtrack)", 2016, "John Debney")], &jungle, 0),
        // 動畫的專輯；兩種都有；寫明是動畫的
        (vec![tv], &haga, 121), (vec![film, tv], &haga, 121), (vec![("劇場アニメ「3月のライオン」オリジナル・サウンドトラック", 2017, "別人")], &lion, 21366),
        // 專輯上的人在名單裡
        (vec![("映画「3月のライオン」オリジナル・サウンドトラック", 2017, "橋本由香利")], &lion, 21366),
        // 動畫電影：同名的那筆就是電影、那時候另外有動畫電影，或寫的是「劇場版」。名單只有前 25 筆，沒看到作曲者不能說不是
        (vec![("映画「聲の形」オリジナル・サウンドトラック", 2016, "牛尾憲輔")], &voice, 20954),
        (vec![("映画「ゆるキャン△」オリジナル・サウンドトラック", 2022, "立山秋航")], &camp, 98444), (vec![("映画「ゆるキャン△」オリジナル・サウンドトラック", 0, "立山秋航")], &camp, 98444),
        (vec![("劇場版「3月のライオン」オリジナル・サウンドトラック", 2017, "別人")], &lion, 21366),
        // 「ゲーム」是作品自己的名字；寫明是遊戲的才不找動畫
        (vec![("映画『ノーゲーム・ノーライフ ゼロ』オリジナルサウンドトラック", 2017, "藤澤慶昌")], &game, 21875), (vec![("NEW GAME! オリジナルサウンドトラック", 2016, "百石元")], &game, 21455),
        (vec![("PS4ゲーム「NEW GAME!」オリジナルサウンドトラック", 2017, "百石元")], &game, 0),
    ] {
        assert_eq!(paired(&albums, shows), want, "{albums:?}");
    }
}

/// 假的歌詞網站：照歌名搜尋，或拿指定的一份。
struct Words(Vec<Value>);

impl Web for Words {
    fn send(&self, r: &Request) -> Result<Reply, String> {
        let body = match r.url.split_once("/api/get/") {
            // 一份都沒有的時候，什麼都回空的
            Some(_) if self.0.is_empty() => json!([]),
            Some((_, id)) => self.0.iter().find(|x| x["id"].as_i64() == id.parse().ok()).cloned().unwrap_or_default(),
            None if r.url.contains("/api/search") => json!(self.0),
            None => Value::Null,
        };
        Ok(Reply { status: if body.is_null() { 404 } else { 200 }, location: None, retry_after: None, crowded: false, body: body.to_string().into_bytes() })
    }
}

/// 更新後重查歌詞：使用者選的、調過時間的那一份不換也不清掉，不然調的就沒有用了。沒調過的，找得到更好的才換，找不到就留著。
#[test]
fn lyrics_tuned_by_the_user_stay() {
    let one = |id: i64, who: &str| json!({"id": id, "trackName": "歌", "artistName": who, "albumName": "別的", "duration": 200.0, "syncedLyrics": format!("[00:01.00]第{id}份")});
    let (wrong, right) = (one(1, "Mika Nakashima"), one(2, "MIKA"));
    let (mut longer, mut other) = (wrong.clone(), one(3, "MIKA"));
    longer["duration"] = json!(260.0);
    other["trackName"] = json!("別首");
    for (what, tuned, site, want) in [
        ("調過這一份，網站只回空的", Some("1"), vec![], ("ok", "1", 1.5)), ("使用者選的，網站只回空的", None, vec![], ("ok", "1", 0.0)),
        ("調過這一份", Some("1"), vec![&wrong, &right], ("ok", "1", 1.5)), ("調過這一份，網站上已經沒有", Some("1"), vec![&right], ("ok", "1", 1.5)), ("調的是更早的另一份", Some("9"), vec![&wrong, &right], ("ok", "2", 0.0)),
        ("沒有調過", None, vec![&wrong, &right], ("ok", "2", 0.0)), ("沒有調過，也沒有別份", None, vec![&wrong], ("ok", "1", 0.0)),
        ("沒有調過，網站上已經沒有", None, vec![&other], ("none", "", 0.0)), ("沒有調過，長度不同了", None, vec![&longer], ("none", "", 0.0)),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.db");
        let mut db = lib::connect(&path).unwrap();
        db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (home("1.flac"), json!({"ok": true, "title": "歌", "album": "集", "artist": ["MIKA"], "track": 1, "dur": 200.0}).to_string())).unwrap();
        lib::rebuild(&mut db, &[]).unwrap();
        let key = rondo_core::ext::local::song(&db, 1).unwrap().unwrap().key;
        let s = Store::open(&path).unwrap();
        let by = if what.starts_with("使用者選的") { "user" } else { "auto" };
        s.put("lyrics", &key, &Item { due: 9e9, ..Item::ok("1", by, json!({"id": 1, "title": "歌", "artist": "Mika Nakashima", "synced": "[00:01.00]第1份"})) }).unwrap();
        if let Some(of) = tuned {
            s.put("shift", &key, &Item { due: 1e18, ..Item::ok(of, "user", json!(1.5)) }).unwrap();
        }
        s.set_meta("rules", "3").unwrap();
        drop(s);
        let ext = Ext::open(&path, dir.path(), Arc::new(Db::open(path.clone()).unwrap()), Arc::new(Words(site.into_iter().cloned().collect())), 0.0, false).unwrap();
        // 平常到期的也一樣
        ext.store.with(|db| db.execute("UPDATE x_item SET due=1 WHERE kind='lyrics' AND by='user'", [])).unwrap();
        assert!(ext.store.get("lyrics", &key).unwrap().due < 10.0);
        ext.start(Box::new(|_| ()));
        let end = Instant::now() + Duration::from_secs(20);
        let view = loop {
            let v = ext.lyrics_view(1).unwrap().unwrap();
            if v["busy"] == false {
                break v;
            }
            assert!(Instant::now() < end, "{what}");
            std::thread::sleep(Duration::from_millis(5));
        };
        ext.stop();
        let x = ext.store.get("lyrics", &key).unwrap();
        assert_eq!((x.state.as_str(), x.id.as_str(), view["shift"].as_f64().unwrap_or(0.0)), want, "{what}");
        assert_eq!(x.state == "ok", x.data["synced"].as_str().is_some_and(|t| t.starts_with("[00:01.00]")), "{what}");
        assert_eq!(ext.store.get("shift", &key).map(|x| (x.id, x.by)), tuned.map(|x| (x.into(), "user".into())), "{what}");
    }
}

/// 存檔裡有一筆的型別不對：更新時整理不了那幾筆沒關係，不能因此打不開。使用者選過的還在。
#[test]
fn odd_rows_do_not_keep_the_store_shut() {
    for odd in [
        "INSERT INTO x_item(kind,key,state,ref,by,data,due) VALUES('person','甲','ok','r','tag',x'ff00',9e9)",
        "INSERT INTO x_item(kind,key,state,ref,by,data,due) VALUES('person','甲','ok','r','tag',x'22616c696173657322',9e9)",
        "INSERT INTO x_item(kind,key,state,ref,by,data,due) VALUES('person','甲','ok','r','auto','{\"sort\":5}',9e9),('album','專','ok','a','auto','{\"edition\":false}',9e9); INSERT INTO x_hint VALUES('甲','r','專')",
        "INSERT INTO x_item(kind,key,state,ref,by,data,due) VALUES('lyrics','歌|甲|1','ok','1','auto','{\"artist\":5}',9e9)",
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("library.db");
        let s = Store::open(&path).unwrap();
        s.put("person", "選過的", &Item { due: 9e9, ..Item::ok("r", "user", json!({"name": "別人"})) }).unwrap();
        s.with(|db| db.execute_batch(odd)).unwrap();
        s.set_meta("rules", "3").unwrap();
        drop(s);
        for _ in 0..2 {
            let s = Store::open(&path).unwrap_or_else(|e| panic!("{odd}：{e}"));
            assert!(s.get("person", "選過的").is_some_and(|x| x.by == "user" && x.due > 1e9) && s.meta("rules").as_deref() == Some("4"));
        }
    }
}

/// 同名的發行有好幾張；搜尋照這個順序回。
struct Shelf(Vec<Value>, Mutex<Vec<String>>);

impl Web for Shelf {
    fn send(&self, r: &Request) -> Result<Reply, String> {
        let url = plain(r.url);
        self.1.lock().unwrap().push(url.clone());
        let one = url.split_once("/release/").and_then(|x| self.0.iter().find(|r| x.1.starts_with(r["id"].as_str().unwrap())));
        // 一張都沒有的時候，什麼都回空的
        let body = if self.0.is_empty() { json!({}) } else if url.contains("/release/?") { json!({"count": self.0.len(), "releases": self.0}) } else { one.cloned().unwrap_or_default() };
        Ok(Reply { status: if body.is_null() { 404 } else { 200 }, location: None, retry_after: None, crowded: false, body: body.to_string().into_bytes() })
    }
}

/// 以前配對的那一張要再看一次時，同名的很多，重新找不一定找得回來：對的、看不出有錯的都要留著，連封面也是；看得出不對的才清掉。
#[test]
fn a_right_match_is_not_lost_when_checked_again() {
    let (beethoven, karajan, kleiber) = (("Ludwig van Beethoven", "Beethoven, Ludwig van"), ("Herbert von Karajan", "Karajan, Herbert von"), ("Carlos Kleiber", "Kleiber, Carlos"));
    let long = [440.0, 610.0, 310.0, 520.0];
    let title = |i: usize| format!("Symphony No. 5 in C minor, Op. 67: {}", ["I. Allegro con brio", "II. Andante con moto", "III. Allegro", "IV. Allegro"][i]);
    let release = |id: usize, who: &[(&str, &str)], durs: Option<[f64; 4]>, catalog: &str| json!({"id": uuid(id), "title": "Beethoven: Symphony No. 5", "release-group": {"id": uuid(1000 + id)}, "label-info": [{"catalog-number": catalog}],
        "artist-credit": who.iter().map(|w| json!({"name": w.0, "artist": {"id": w.0, "name": w.0, "sort-name": w.1, "type": "Person"}})).collect::<Vec<_>>(),
        "media": [{"track-count": 4, "tracks": (0..4).map(|i| json!({"title": title(i), "length": durs.map(|d| d[i] * 1000.0)})).collect::<Vec<_>>()}]});
    for (what, artist, credit, durs, edition, kept) in [
        ("曲長都對", karajan.0, vec![beethoven, karajan], Some(long), false, true), ("沒有曲長，演奏者對", karajan.0, vec![beethoven, karajan], None, false, true),
        ("兩邊都只寫作曲者", beethoven.0, vec![beethoven], None, false, true), ("寫成不同的文字", "カラヤン", vec![beethoven, karajan], None, false, true),
        ("別人的演奏", karajan.0, vec![beethoven, kleiber], None, false, false), ("曲長不同", karajan.0, vec![beethoven, karajan], Some(long.map(|d| d + 30.0)), false, false),
        // 以前 8.550056 和 8.557920 都當成「8」
        ("品番切壞時配到的", beethoven.0, vec![beethoven], None, true, false), ("網站上已經沒有", karajan.0, vec![], None, false, false), ("網站只回空的", karajan.0, vec![], None, false, true),
    ] {
        for background in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("library.db");
            let mut db = lib::connect(&path).unwrap();
            for (i, dur) in long.iter().enumerate() {
                let t = json!({"ok": true, "title": title(i), "album": "Beethoven: Symphony No. 5", "artist": [artist], "albumartist": [artist], "composer": [beethoven.0], "track": i + 1, "dur": dur + 0.3, "catalog": if edition { "8.550056" } else { "" }});
                db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (home(&format!("{i}.flac")), t.to_string())).unwrap();
            }
            lib::rebuild(&mut db, &[]).unwrap();
            let key: String = db.query_row("SELECT key FROM albums", [], |r| r.get(0)).unwrap();
            let s = Store::open(&path).unwrap();
            s.put("album", &key, &Item { due: 1.0, ..Item::ok(&uuid(200), "auto", json!({"title": "Beethoven: Symphony No. 5", "edition": edition, "art": {"cover": "封面"}})) }).unwrap();
            s.set_art(&key, Some("封面")).unwrap();
            drop(s);
            let mut all: Vec<Value> = (1..=10).map(|i| release(i, &[beethoven, ("Someone Else", "Else, Someone")], Some(long.map(|d| d + 20.0 * i as f64)), "")).collect();
            if what == "網站只回空的" {
                all.clear();
            } else if !credit.is_empty() {
                all.push(release(200, &credit, durs, if edition { "8.557920" } else { "" }));
            }
            let web = Arc::new(Shelf(all, Mutex::default()));
            let ext = Ext::open(&path, dir.path(), Arc::new(Db::open(path.clone()).unwrap()), web.clone(), 0.0, background).unwrap();
            // 連封面都處理完才會通知
            let (told, done) = std::sync::mpsc::channel();
            let told = Mutex::new(told);
            ext.start(Box::new(move |m| if m["kind"] == "album" { let _ = told.lock().unwrap().send(()); }));
            if !background {
                assert_eq!(ext.album_view(1).unwrap().unwrap()["busy"], true);
            }
            done.recv_timeout(Duration::from_secs(20)).unwrap_or_else(|_| panic!("{what} {:?}", web.1.lock().unwrap()));
            ext.stop();
            let art: Option<String> = db.query_row("SELECT cover FROM x_art WHERE key=?", [&key], |r| r.get(0)).ok();
            let x = ext.store.get("album", &key).unwrap();
            assert_eq!((x.state.as_str(), x.id == uuid(200), art.is_some()), (if kept { "ok" } else { "none" }, kept, kept), "{what}，背景 {background}");
        }
    }
}

/// 0.8.0 的規則是 3。只有看得出可能配錯的要再查一次；沒配到的專輯與人物很多，全部重查要好幾個小時。
#[test]
fn new_rules_ask_again_only_about_what_may_be_wrong() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("library.db");
    let s = Store::open(&path).unwrap();
    let put = |kind: &str, key: &str, state: &str, by: &str, data: Value| s.put(kind, key, &Item { state: state.into(), id: "r".into(), by: by.into(), data, due: 9e9, ..Default::default() }).unwrap();
    for (kind, key, state, by) in [("anime", "甲", "ok", "auto"), ("anime", "乙", "none", "auto"), ("anime", "ノーゲームノーライフゼロ", "none", "auto"), ("anime", "newgame", "off", "user"), ("work", "甲", "ok", "auto"), ("work", "丙", "off", "user"), ("album", "丁", "none", "auto"), ("album", "戊", "ok", "user"), ("person", "己", "none", "auto"), ("lyrics", "庚", "none", "auto")] {
        put(kind, key, state, by, Value::Null);
    }
    // 專輯上有古典作曲家，又不確定是哪個版本：可能是別人的演奏
    put("person", "ベートーヴェン", "ok", "release", json!({"name": "Ludwig van Beethoven", "sort": "Beethoven, Ludwig van"}));
    put("person", "澤野弘之", "ok", "release", json!({"name": "澤野弘之", "sort": "Sawano, Hiroyuki"}));
    for (key, by, edition, who) in [("交響曲", "auto", false, "ベートーヴェン"), ("交響曲，品番相同", "auto", true, "ベートーヴェン"), ("交響曲，使用者選的", "user", false, "ベートーヴェン"), ("動畫原聲帶", "auto", false, "澤野弘之")] {
        put("album", key, "ok", by, json!({"title": key, "edition": edition}));
        s.set_hints(key, &[(who.into(), "r".into())]).unwrap();
    }
    // 品番有點的，以前只看點前面
    for (key, by, no) in [("四季", "auto", "8.557920"), ("四季，使用者選的", "user", "8.557920"), ("四季，照標籤的編號", "tag", "8.557920"), ("歌集", "auto", "LACA-9001"), ("沒有品番", "auto", "")] {
        put("album", key, "ok", by, json!({"title": key, "edition": true, "catalog": no}));
    }
    // 歌詞：演出者只是名字裡剛好有這幾個字的
    for (key, by, who) in [("歌|mika|200", "auto", "Mika Nakashima"), ("歌|mika|201", "user", "Mika Nakashima"), ("歌|mika|202", "auto", "MIKA & Ariana Grande"), ("歌|千石撫子(cv.花澤香菜)|203", "auto", "花澤 香菜"), ("歌|花澤香菜|204", "auto", "Kana Hanazawa"), ("歌||205", "auto", "別人")] {
        put("lyrics", key, "ok", by, json!({"title": "歌", "artist": who}));
    }
    s.set_meta("rules", "3").unwrap();
    drop(s);
    for _ in 0..2 {
        let s = Store::open(&path).unwrap();
        let due: Vec<String> = s.with(|db| db.prepare("SELECT kind||key FROM x_item WHERE due<10 ORDER BY 1")?.query_map([], |r| r.get(0))?.collect()).unwrap();
        assert_eq!(due, ["album交響曲", "album四季", "animeノーゲームノーライフゼロ", "anime甲", "lyrics歌|mika|200"]);
    }
}

#[test]
fn lyrics_shift_is_remembered_for_that_text() {
    let r = Rig::new(false);
    let id = r.id("SELECT id FROM tracks WHERE title='恋愛サーキュレーション'");
    let see = |r: &Rig| r.settle(|| r.ext.lyrics_view(id).unwrap());
    let v = see(&r);
    assert!(v["shift"] == 0.0 && v["lines"][0] == json!([1.0, "第一行"]), "{v}");
    assert!(r.ext.set_shift(id, 61.0).is_err() && r.ext.set_shift(id, f64::NAN).is_err() && r.ext.set_shift(-1, 1.0).is_err());
    r.ext.set_shift(id, -0.7).unwrap();
    assert_eq!(see(&r)["shift"], -0.7);
    r.ext.pick("lyrics", &id.to_string(), "3").unwrap();
    assert_eq!(see(&r)["shift"], 0.0);
    r.ext.set_shift(id, 1.25).unwrap();
    r.ext.stop();
    let dir = tempfile::tempdir().unwrap();
    copy(r.dir.path(), dir.path());
    let r = Rig::open(dir, false);
    assert_eq!(see(&r)["shift"], 1.25);
    // 備份與還原之後也還在（備份只收音樂資料夾裡的檔案）
    lib::kv_set(&lib::connect(&r.dir.path().join("library.db")).unwrap(), "folders", &json!([home("")])).unwrap();
    let data = r.dir.path().to_path_buf();
    let kept = tempfile::tempdir().unwrap();
    let file = rondo_core::backup::make(&data, kept.path(), rondo_core::backup::Kind::Manual).unwrap();
    r.ext.set_shift(id, 0.0).unwrap();
    r.ext.stop();
    let dir = tempfile::tempdir().unwrap();
    copy(&data, dir.path());
    drop(r);
    rondo_core::backup::prepare(dir.path(), &file).unwrap();
    rondo_core::backup::apply(dir.path()).unwrap().unwrap();
    lib::rebuild(&mut lib::connect(&dir.path().join("library.db")).unwrap(), &[]).unwrap();
    let r = Rig::open(dir, false);
    assert_eq!(see(&r)["shift"], 1.25);
    // 備份檔不可信：看不懂的當作沒有調過
    for bad in ["999", "\"1\"", "[1]", "壞"] {
        r.ext.store.with(|db| db.execute("UPDATE x_item SET data=? WHERE kind='shift'", [bad])).unwrap();
        assert_eq!(see(&r)["shift"], 0.0);
    }
    r.ext.set_shift(id, 0.0).unwrap();
    assert_eq!(see(&r)["shift"], 0.0);
}

/// 別處沒有的才問 Bangumi；簡體轉成繁體，有中文就不留日文。
#[test]
fn bangumi_fills_what_is_blank() {
    let r = Rig::new(false);
    let w = r.settle(|| r.ext.work_view("けものフレンズ").unwrap());
    // 名稱、種類、年份仍是 AniList 的，介紹是補上的
    assert_eq!((&w["kind"], &w["year"], &w["intro"]["lang"]), (&json!("anime"), &json!(2017), &json!("zh-Hant")));
    let text = w["intro"]["text"].as_str().unwrap();
    assert!(text.contains("建造於這個世界某處的超巨大綜合動物園") && !text.contains("つくられた"), "{text}");
    // 維基百科沒有的人補上介紹；已經有的不問
    let v = r.look("立山秋航");
    assert!(v["bio"]["text"].as_str().unwrap_or_default().starts_with("日本のドラマー、作曲家") && v["bio"]["lang"] == "ja", "{v} {:?}", r.web.seen.lock().unwrap().iter().filter(|u| u.contains("bgm")).collect::<Vec<_>>());
    let v = r.look("花澤香菜");
    assert!(v["bio"]["text"].as_str().unwrap().contains("日本女性聲優") && v["bio"]["lang"] == "zh-Hant");
    let seen = r.web.seen.lock().unwrap().join("\n");
    assert!(!seen.lines().any(|u| u.contains("search/persons") && u.contains("花澤香菜")), "{seen}");
    assert!(seen.contains("search/persons") && !seen.contains(SECRET) && !seen.contains(".flac"));
    // 沒有佐證的同名、查不到的，都留白
    let v = r.look("山田太郎");
    assert!(v["bio"].is_null() && v["begin"].is_null());
    // 來源頁列得出每一筆的出處
    let all = r.ext.sources(50, 0).unwrap();
    let find = |name: &str| all.as_array().unwrap().iter().find(|x| rondo_core::names::key(x["name"].as_str().unwrap()) == rondo_core::names::key(name)).cloned().unwrap_or_default();
    assert_eq!((&find("立山秋航")["bio"]["url"], &find("立山秋航")["bio"]["site"]), (&json!("https://bgm.tv/person/12727"), &json!("Bangumi")));
    assert_eq!((&find("けものフレンズ")["bio"]["url"], &find("けものフレンズ")["work"]), (&json!("https://bgm.tv/subject/176478"), &json!("けものフレンズ")));
    assert_eq!(find("花澤香菜")["bio"]["site"], "Wikipedia");
    // 使用者說不要配對的人：補過的清掉，也不再問
    r.ext.pick("person", &r.person("立山秋航").to_string(), "none").unwrap();
    let asked = |r: &Rig| r.web.seen.lock().unwrap().iter().filter(|u| u.contains("bgm.tv")).count();
    let before = asked(&r);
    assert!(r.look("立山秋航")["bio"].is_null());
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(asked(&r), before);
}

/// AniList 已經認出來就先補介紹，不等很慢的 Wikidata。
#[test]
fn introductions_do_not_wait_for_a_slow_site() {
    let r = Rig::new(false);
    *r.web.then.lock().unwrap() = Some(("www.wikidata.org", Box::new(|| std::thread::sleep(Duration::from_secs(3)))));
    let end = Instant::now() + Duration::from_secs(8);
    loop {
        let w = r.ext.work_view("けものフレンズ").unwrap().unwrap();
        if w["intro"].is_object() {
            assert_eq!((&w["kind"], &w["busy"]), (&json!("anime"), &json!(true)));
            break;
        }
        assert!(Instant::now() < end, "{w}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// AniList 與 Wikidata 都認不出來的，種類與年份也用它補；使用者說不要配對的不問。
#[test]
fn bangumi_names_the_kind_and_year() {
    let r = Rig::new(false);
    *r.web.bad.lock().unwrap() = vec![("graphql.anilist.co", 404)];
    let w = r.settle(|| r.ext.work_view("けものフレンズ").unwrap());
    assert_eq!((&w["title"], &w["kind"], &w["year"], &w["cast"]), (&json!("けものフレンズ"), &json!("anime"), &json!(2017), &json!([])));
    let list = r.db.read(|db| rondo_core::works::list(db, &rondo_core::works::all(db)?.iter().collect::<Vec<_>>())).unwrap();
    assert_eq!((&list[0]["kind"], &list[0]["year"]), (&json!("anime"), &json!(2017)));
    r.ext.pick("work", "けものフレンズ", "none").unwrap();
    let sent = r.sent();
    let w = r.settle(|| r.ext.work_view("けものフレンズ").unwrap());
    assert!(w["intro"].is_null() && w["kind"].is_null(), "{w}");
    assert_eq!(r.sent(), sent);
    assert!(r.ext.store.get("bgm:work", "けものフレンズ").is_none());
}

/// 封面庫沒有的封面用 Bangumi 的；關掉這個來源時，從它來的一次全部清掉，其他的不動。
#[test]
fn bangumi_is_cleared_in_one_step() {
    let r = Rig::new(true);
    *r.web.bad.lock().unwrap() = vec![("coverartarchive", 404)];
    let cover = |r: &Rig| r.db.read(lib::albums).unwrap().into_iter().find(|a| a["title"].as_str().unwrap().contains("けもの")).unwrap()["cover"].clone();
    let end = Instant::now() + Duration::from_secs(20);
    while cover(&r).is_null() {
        assert!(Instant::now() < end, "{:?}", r.web.seen.lock().unwrap());
        std::thread::sleep(Duration::from_millis(10));
    }
    let file = r.dir.path().join(format!("covers/{}_l.jpg", cover(&r).as_str().unwrap()));
    assert!(file.exists());
    r.settle(|| r.ext.work_view("けものフレンズ").unwrap());
    assert!(!r.look("立山秋航")["bio"].is_null());
    let count = |sql: &str| r.ext.store.with(|db| db.query_row(sql, [], |x| x.get::<_, i64>(0))).unwrap();
    let rest = count("SELECT COUNT(*) FROM x_item WHERE kind NOT LIKE 'bgm:%'");
    assert!(count("SELECT COUNT(*) FROM x_item WHERE kind LIKE 'bgm:%' AND state='ok'") >= 3);

    r.ext.set_bangumi(false).unwrap();
    assert_eq!((count("SELECT COUNT(*) FROM x_item WHERE kind LIKE 'bgm:%'"), count("SELECT COUNT(*) FROM x_art")), (0, 0));
    assert!(cover(&r).is_null() && !file.exists());
    let v = r.album("けものフレンズ");
    assert!(v["state"] == "ok" && !v["staff"].as_array().unwrap().is_empty() && r.look("花澤香菜")["bio"].is_object());
    assert_eq!(count("SELECT COUNT(*) FROM x_item WHERE kind NOT LIKE 'bgm:%'"), rest);
    // 關掉之後不再問，重開也記得
    let asked = |r: &Rig| r.web.seen.lock().unwrap().iter().filter(|u| u.contains("bgm.tv")).count();
    let before = asked(&r);
    r.settle(|| r.ext.work_view("けものフレンズ").unwrap());
    assert!(r.look("立山秋航")["bio"].is_null() && r.ext.status().unwrap()["bangumi"] == false);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(asked(&r), before);
    let r = { let dir = tempfile::tempdir().unwrap(); copy(r.dir.path(), dir.path()); r.ext.stop(); Rig::open(dir, true) };
    assert!(!r.ext.bangumi());
    // 再打開就重新補
    r.ext.set_bangumi(true).unwrap();
    assert!(!r.look("立山秋航")["bio"].is_null());
}

/// 有封面的、使用者自己選過配對的專輯，都不用 Bangumi 的封面；之後封面庫有了，用封面庫的。
#[test]
fn bangumi_covers_give_way() {
    let r = Rig::new(false);
    let key = r.db.read(|db| Ok(db.query_row("SELECT key FROM albums WHERE title LIKE '%けもの%'", [], |x| x.get::<_, String>(0)).unwrap())).unwrap();
    let id = r.id("SELECT id FROM albums WHERE title LIKE '%けもの%'");
    let art = |r: &Rig| r.ext.store.with(|db| db.query_row("SELECT (SELECT cover FROM x_art WHERE key=?)", [&key], |x| x.get::<_, Option<String>>(0))).unwrap();
    *r.web.bad.lock().unwrap() = vec![("coverartarchive", 404), ("lain.bgm.tv", 404)];
    // 自己選的：不問
    r.ext.pick("album", &id.to_string(), RELEASE).unwrap();
    r.album("けものフレンズ");
    std::thread::sleep(Duration::from_millis(200));
    r.album("けものフレンズ");
    assert!(!r.web.seen.lock().unwrap().iter().any(|u| u.contains("bgm.tv") && u.contains("[3]")));
    // 改回自動：問得到就先用著；重新查專輯時不會不見
    *r.web.bad.lock().unwrap() = vec![("coverartarchive", 404)];
    r.ext.pick("album", &id.to_string(), "auto").unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while art(&r).is_none() {
        r.album("けものフレンズ");
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(10));
    }
    r.ext.store.set_art(&key, None).unwrap();
    assert!(art(&r).is_some());
    r.ext.store.set_art(&key, Some("0123456789abcdef0123")).unwrap();
    r.ext.store.fill_art(&key).unwrap();
    assert_eq!(art(&r).as_deref(), Some("0123456789abcdef0123"));
    // 清掉來源時，別處來的封面不動
    r.ext.set_bangumi(false).unwrap();
    assert_eq!(art(&r).as_deref(), Some("0123456789abcdef0123"));
}

/// 只有這幾張專輯的音樂庫：專輯名稱、年份、演出者。
fn small(albums: &[(&str, i64, &str)]) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("covers")).unwrap();
    let mut db = lib::connect(&dir.path().join("library.db")).unwrap();
    for (i, (album, year, artist)) in albums.iter().enumerate() {
        let tags = json!({"ok": true, "title": format!("歌{i}"), "album": album, "artist": [artist], "track": 1, "dur": 200, "year": year});
        db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (home(&format!("{i}.flac")), tags.to_string())).unwrap();
    }
    lib::rebuild(&mut db, &[]).unwrap();
    drop(db);
    Rig::open(dir, false)
}

impl Rig {
    /// 每張專輯都打開過一次，再看這個人。
    fn seen_all(&self, name: &str) -> Value {
        for id in self.db.read(|db| lib::ids(db, "SELECT id FROM albums WHERE n>0", vec![])).unwrap() {
            self.settle(|| self.ext.album_view(id).unwrap());
        }
        let id = self.person(name);
        self.settle(|| self.ext.person_view(id).unwrap())
    }
}

/// 角色、歌的數量、專輯的數量、作品
fn roles(v: &Value) -> Vec<(String, i64, usize, usize)> {
    v["roles"].as_array().unwrap().iter().map(|r| (r["char"]["name"].as_str().unwrap().into(), r["n"].as_i64().unwrap(), r["albums"].as_array().unwrap().len(), r["works"].as_array().unwrap().len())).collect()
}

const SONGS: &str = "TVアニメ「けものフレンズ」キャラクターソング";

#[test]
fn a_voice_actor_lists_characters_with_their_songs() {
    let r = small(&[(SONGS, 2017, "かばん(CV:内田彩)、サーバル(尾崎由香)"), ("よその歌", 2015, "別の子(CV:内田彩)"), ("内田彩 ベスト", 2016, "内田彩")]);
    let v = r.seen_all("内田彩");
    assert_eq!(roles(&v), [("かばん".into(), 1, 1, 1), ("別の子".into(), 1, 1, 0), ("ラッキービースト".into(), 0, 0, 1)], "有歌的在前，沒有歌的只列音樂庫裡的作品");
    assert!(v["roles"][0]["char"]["id"].is_number() && v["roles"][0]["albums"][0]["title"] == SONGS && v["roles"][2]["works"][0]["key"] == "けものフレンズ");
    // 標籤和角色表的寫法不同，不列兩次
    let same = small(&[(SONGS, 2017, "サーバルちゃん(CV:尾崎由香)")]);
    assert_eq!(roles(&same.seen_all("尾崎由香")), [("サーバルちゃん".into(), 1, 1, 1)]);
    // 標籤沒寫是誰配的
    let c = r.seen_all("サーバル");
    assert_eq!((&c["cast"], &c["works"][0]["title"]), (&json!([{"name": "尾崎由香"}]), &json!("けものフレンズ")));
    // 標籤寫了的照標籤，不另外列
    assert_eq!(r.seen_all("かばん")["cast"], json!([]));
}

#[test]
fn voices_stay_blank_when_it_may_be_another_production() {
    for (album, year, who) in [
        ("舞台「けものフレンズ」オリジナルサウンドトラック", 2017, "サーバル(別の人)"), ("ドラマCD「けものフレンズ」", 2017, "サーバル"), ("実写映画「けものフレンズ」", 2017, "サーバル"), ("Live Action「けものフレンズ」アニメ「けものフレンズ」サウンドトラック", 2017, "サーバル"),
        (SONGS, 2024, "サーバル"), (SONGS, 2019, "サーバル"), (SONGS, 2017, "サーバル(少年時代)"), (SONGS, 2018, "サーバル（幼少期：別の人）"),
        ("バレエ「けものフレンズ」アニメ「けものフレンズ」音楽集", 2017, "サーバル"), ("TVアニメ「けものフレンズ」ミュージカル版 歌集", 2017, "サーバル"), ("けものフレンズ オリジナルサウンドトラック", 2017, "サーバル"), ("ゲーム「けものフレンズ」サウンドトラック", 2017, "サーバル"), ("無關的專輯", 2017, "サーバル"),
    ] {
        // 另一張讓角色表查得到
        let r = small(&[(album, year, who), ("TVアニメ「けものフレンズ」オリジナルサウンドトラック", 2017, "立山秋航")]);
        assert_eq!(r.seen_all("サーバル")["cast"], json!([]), "{album} {year}");
    }
    // 同名、但標籤沒說過他是聲優，也不在那部動畫的專輯上
    let r = small(&[("別人的專輯", 2017, "内田彩"), ("TVアニメ「けものフレンズ」オリジナルサウンドトラック", 2017, "立山秋航")]);
    assert_eq!(roles(&r.seen_all("内田彩")), []);
    // 短的名稱常常是歌手
    let r = small(&[(SONGS, 2017, "かばん")]);
    assert_eq!(r.seen_all("かばん")["cast"], json!([]));
}

#[test]
fn a_chosen_work_and_the_switches_decide_about_voices() {
    let r = small(&[(SONGS, 2017, "かばん(CV:内田彩)、サーバル")]);
    assert_eq!(roles(&r.seen_all("内田彩")).len(), 2);
    let pick = |data: Value| r.ext.store.put("work", "けものフレンズ", &Item::ok("Q1", "user", data)).unwrap();
    for (kind, year, n) in [("anime", 2017, 2), ("game", 2017, 1), ("anime", 2006, 1)] {
        pick(json!({"title": "けものフレンズ", "kind": kind, "year": year}));
        assert_eq!((roles(&r.seen_all("内田彩")).len(), r.seen_all("サーバル")["cast"].as_array().unwrap().len()), (n, n - 1), "{kind} {year}");
    }
    r.ext.pick("work", "けものフレンズ", "none").unwrap();
    assert_eq!(roles(&r.seen_all("内田彩")), [("かばん".into(), 1, 1, 0)], "不要配對：只剩標籤寫的");
    let r = small(&[(SONGS, 2017, "かばん(CV:内田彩)、サーバル")]);
    r.ext.pick("person", &r.person("内田彩").to_string(), "none").unwrap();
    r.ext.pick("person", &r.person("サーバル").to_string(), "none").unwrap();
    assert_eq!((roles(&r.seen_all("内田彩")).len(), &r.seen_all("サーバル")["cast"]), (1, &json!([])), "這個人不要配對");
    // 總開關關著：標籤寫的照樣有，一個要求都沒有
    let r = small(&[(SONGS, 2017, "かばん(CV:内田彩)")]);
    r.ext.set_on(false).unwrap();
    assert_eq!(roles(&r.seen_all("内田彩")), [("かばん".into(), 1, 1, 0)]);
    assert!(r.web.seen.lock().unwrap().is_empty());
}

#[test]
fn a_voice_actor_page_asks_for_the_shows_on_their_albums_once() {
    let r = small(&[(SONGS, 2017, "かばん(CV:内田彩)"), ("TVアニメ「別作」サウンドトラック", 2017, "知らない人")]);
    let id = r.person("内田彩");
    let v = r.settle(|| r.ext.person_view(id).unwrap());
    assert_eq!(roles(&v).len(), 2, "沒開過專輯也查得到");
    let asked = || r.web.seen.lock().unwrap().iter().filter(|x| x.contains("graphql.anilist.co")).cloned().collect::<Vec<_>>();
    assert!(asked().len() == 1 && asked()[0].contains("けものフレンズ"), "只問他掛名的：{:?}", asked());
    r.settle(|| r.ext.person_view(id).unwrap());
    assert_eq!(asked().len(), 1);
}

/// 角色表照這裡寫的，不問 AniList。
fn aired(r: &Rig, name: &str, year: i64, format: &str, cast: Value) {
    let cast: Vec<Value> = cast.as_array().unwrap().iter().map(|c| json!({"name": c[0], "cv": c[1]})).collect();
    r.ext.store.put("anime", &rondo_core::ext::judge::tkey(name), &Item { due: 9e18, ..Item::ok("1", "auto", json!({"title": name, "kind": "anime", "format": format, "year": year, "cast": cast})) }).unwrap();
}

#[test]
fn voices_stay_blank_when_two_fit() {
    let see = |cast: Value| {
        let r = small(&[("TVアニメ「星の庭」キャラクターソング", 2015, "星野そら")]);
        aired(&r, "星の庭", 2015, "TV", cast);
        r.look("星野そら")["cast"].clone()
    };
    assert_eq!(see(json!([["星野そら", ["甲野一"]]])), json!([{"name": "甲野一"}]));
    assert_eq!(see(json!([["星野そら", ["甲野一", "乙野二"]]])), json!([]), "一個角色兩位聲優");
    assert_eq!(see(json!([["星野そら", ["甲野一"]], ["星野そら", ["乙野二"]]])), json!([]), "兩個同名的角色");
}

#[test]
fn a_film_album_needs_to_say_it_is_animated() {
    // 只看角色表會不會用在這張專輯上：他在專輯上，也配了這一部
    for (album, format, n) in [("映画「星の庭」サウンドトラック", "MOVIE", 0), ("アニメ映画「星の庭」サウンドトラック", "MOVIE", 1), ("劇場版「星の庭」サウンドトラック", "MOVIE", 1), ("劇場版「星の庭」サウンドトラック", "TV", 0),
        ("星の庭 サウンドトラック", "TV", 1), ("バレエ「星の庭」サウンドトラック", "TV", 0), ("TVアニメ「星の庭」舞台版 サウンドトラック", "TV", 0)] {
        let r = small(&[(album, 2015, "甲野一")]);
        aired(&r, "星の庭", 2015, format, json!([["星野そら", ["甲野一"]]]));
        assert_eq!(roles(&r.look("甲野一")).len(), n, "{album} {format}");
    }
}

#[test]
fn a_boxed_set_counts_as_one_album_for_a_character() {
    let r = small(&[("歌の大全集 一", 2015, "星野そら(CV:甲野一)"), ("歌の大全集 二", 2015, "星野そら(CV:甲野一)")]);
    assert_eq!(roles(&r.look("甲野一")), [("星野そら".into(), 2, 2, 0)]);
    let db = rusqlite::Connection::open(r.dir.path().join("library.db")).unwrap();
    db.execute("INSERT OR REPLACE INTO lb_disc(album_id,main,pos,title) SELECT id,(SELECT min(id) FROM albums),id,'歌の大全集' FROM albums", []).unwrap();
    assert_eq!(roles(&r.look("甲野一")), [("星野そら".into(), 2, 1, 0)]);
}

#[test]
fn a_short_name_needs_its_work_on_the_album() {
    use rondo_core::ext::{fetch, judge::Person, net::Net};
    struct One;
    impl Web for One {
        fn send(&self, _: &Request) -> Result<Reply, String> {
            let cv = json!([{"name": {"native": "戸松遥"}}]);
            let one = json!({"id": 1, "name": {"native": "アスナ"}, "media": {"edges": [{"node": {"type": "ANIME", "title": {"native": "没落予定の貴族"}}, "voiceActors": cv}]}});
            Ok(Reply { status: 200, location: None, retry_after: None, crowded: false, body: json!({"data": {"Page": {"characters": [one]}}}).to_string().into_bytes() })
        }
    }
    let ask = |album: &str| {
        let p = Person { key: "アスナ".into(), name: "アスナ".into(), is_char: true, cast: ["戸松遥".to_string()].into(), albums: [rondo_core::ext::judge::tkey(album)].into(), ..Default::default() };
        matches!(fetch::character(&Net::new(Arc::new(One), 0.0), &p).ok().unwrap(), fetch::Found::Yes(..))
    };
    assert!(!ask("TVアニメ「ソードアート・オンライン」ソング") && ask("TVアニメ「没落予定の貴族」ソング"));
}

#[test]
fn a_voice_actor_page_asks_for_four_shows_each_time_it_opens() {
    let titles: Vec<String> = (0..6).map(|i| format!("TVアニメ「作品{}」ソング", ["甲", "乙", "丙", "丁", "戊", "己"][i])).collect();
    let r = small(&titles.iter().map(|t| (t.as_str(), 2017, "星野そら(CV:甲野一)")).collect::<Vec<_>>());
    let id = r.person("甲野一");
    let asked = || r.web.seen.lock().unwrap().iter().filter(|x| x.contains("graphql.anilist.co")).count();
    // 和頁面一樣：第一次打開，之後更新時帶著正在問的
    let open = || {
        let mut v = r.ext.person_view(id).unwrap().unwrap();
        let end = Instant::now() + Duration::from_secs(20);
        while v["busy"] == true {
            assert!(Instant::now() < end, "一直沒有結果：{v}");
            std::thread::sleep(Duration::from_millis(10));
            let tags: Vec<&str> = v["tags"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
            v = r.ext.person_again(id, Some(&tags.join(","))).unwrap().unwrap();
        }
    };
    open();
    assert_eq!(asked(), 4);
    open();
    assert_eq!(asked(), 6);
}

#[test]
fn lyrics_use_the_spellings_already_known() {
    use rondo_core::ext::local;
    let r = Rig::new(false);
    let id = r.id("SELECT id FROM tracks WHERE title='恋愛サーキュレーション'");
    let song = |r: &Rig| r.db.read(|db| local::song(db, id)).unwrap().unwrap();
    let plain = song(&r);
    assert!(plain.also.is_empty());
    // 沒找到歌詞之後，才知道這個人是誰
    r.ext.store.put("lyrics", &plain.key, &rondo_core::ext::store::Item::none(json!([]), json!([]))).unwrap();
    r.ext.store.put("lyrics", "別的歌|別人|100", &rondo_core::ext::store::Item::none(json!([]), json!([]))).unwrap();
    r.ext.store.put("lyrics", "獨唱|花澤香菜|200", &rondo_core::ext::store::Item::none(json!([]), json!([]))).unwrap();
    r.look("花澤香菜");
    let now = song(&r);
    assert!(now.also.contains(&"kanahanazawa".to_string()) && now.key == plain.key, "{:?}", now.also);
    // 名字帶角色的歌，鍵是整串演出者，等平常的時間到了再查；別人的歌不動
    assert!(r.ext.store.get("lyrics", "別的歌|別人|100").unwrap().due > 10.0);
    assert_eq!(r.ext.store.get("lyrics", "獨唱|花澤香菜|200").unwrap().due, 1.0);
}

#[test]
fn lyrics_prefer_the_original_script() {
    use rondo_core::ext::{fetch, local::Song, net::Net};
    let net = Net::new(Arc::new(Two), 0.0);
    let song = Song { key: String::new(), title: "くじけない".into(), artist: "林原めぐみ".into(), album: String::new(), dur: 200.0, path: String::new(), named: true, names: vec!["林原めぐみ".into()], also: vec!["megumihayashibara".into()] };
    let fetch::Found::Yes(d, _) = fetch::lyrics(&net, &song, None).ok().unwrap() else { panic!() };
    assert_eq!(d["id"], 2);
    // 別人唱的，知道再多寫法也不算
    let other = Song { artist: "別人".into(), names: vec!["別人".into()], also: vec!["someoneelse".into()], ..song };
    assert!(matches!(fetch::lyrics(&net, &other, None).ok().unwrap(), fetch::Found::No(_)));
}

/// 同一首歌的羅馬字版與日文版；歌詞是自己編的。
struct Two;
impl Web for Two {
    fn send(&self, r: &Request) -> Result<Reply, String> {
        let one = |id: i64, who: &str, d: f64, text: &str| json!({"id": id, "trackName": "くじけない", "artistName": who, "duration": d, "plainLyrics": text, "syncedLyrics": ""});
        let body = if r.url.contains("/api/search") { json!([one(1, "Megumi Hayashibara", 200.0, "ichi gyoume"), one(2, "林原めぐみ", 202.0, "いち行目")]).to_string() } else { "{}".into() };
        Ok(Reply { status: 200, location: None, retry_after: None, crowded: false, body: body.into_bytes() })
    }
}
