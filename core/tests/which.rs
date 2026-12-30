//! 同名的有好幾部時認對哪一部；0.9 以前認錯的，升級後怎麼更正。
use rondo_core::db::Db;
use rondo_core::ext::net::{Reply, Request, Web};
use rondo_core::ext::store::Item;
use rondo_core::ext::{judge, Ext};
use rondo_core::{library as lib, works};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// 一部作品：在哪個網站、種類、名稱、年份、製作的人。
type One = (&'static str, &'static str, &'static str, i64, &'static str);

/// 網址裡的 %E3… 還原成字。
fn plain(s: &str) -> String {
    let (b, mut out, mut i) = (s.as_bytes(), Vec::new(), 0);
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())).flatten();
        out.push(hex.unwrap_or(b[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8(out).unwrap()
}

/// 只有這幾部作品的三個網站，並記下問過什麼。
#[derive(Default)]
struct Sites(Vec<One>, Mutex<Vec<String>>);

impl Web for Sites {
    fn send(&self, r: &Request) -> Result<Reply, String> {
        let ask = plain(&format!("{} {}", r.url, r.body.as_deref().unwrap_or("")));
        self.1.lock().unwrap().push(ask.clone());
        let on = |site: &str| self.0.iter().enumerate().filter(|x| x.1.0 == site && ask.contains(stem(x.1.2))).collect::<Vec<_>>();
        let body = if ask.contains("graphql.anilist.co") {
            json!({"data": {"Page": {"media": on("AniList").into_iter().map(|(i, o)| json!({"id": i + 1, "type": "ANIME", "format": o.1, "title": {"native": o.2, "romaji": "", "english": ""}, "synonyms": [],
                "siteUrl": format!("https://anilist.co/anime/{}", i + 1), "startDate": {"year": o.3}, "relations": {"edges": []}, "characters": {"edges": []}, "staff": {"edges": [{"role": "Music", "node": {"id": 1, "name": {"native": o.4, "full": o.4}}}]}})).collect::<Vec<_>>()}}})
        } else if ask.contains("wbsearchentities") {
            json!({"search": on("Wikidata").into_iter().map(|(i, o)| json!({"id": format!("Q{}", i + 1), "label": o.2, "match": {"text": o.2}})).collect::<Vec<_>>()})
        } else if ask.contains("wbgetentities") {
            let class = |k: &str| match k { "anime" => "Q63952888", "game" => "Q7889", "tv" => "Q5398426", _ => "Q11424" };
            let all: serde_json::Map<String, Value> = self.0.iter().enumerate().filter(|x| x.1.0 == "Wikidata").map(|(i, o)| (format!("Q{}", i + 1), json!({"labels": {"ja": {"value": o.2}}, "claims": {
                "P31": [{"mainsnak": {"datavalue": {"value": {"id": class(o.1)}}}}], "P577": [{"mainsnak": {"datavalue": {"value": {"time": format!("+{}-01-01T00:00:00Z", o.3)}}}}]}}))).collect();
            json!({"entities": all})
        } else if ask.contains("search/subjects") {
            json!({"data": on("Bangumi").into_iter().map(|(i, o)| { let (t, p) = match o.1 { "anime" => (2, "TV"), "movie" => (2, "剧场版"), "game" => (4, "游戏"), "tv" => (6, "日剧"), _ => (6, "电影") };
                json!({"id": i + 1, "type": t, "platform": p, "date": format!("{}-01-01", o.3), "name": o.2, "name_cn": "", "summary": "这个世界里，有一座小小的庭院。", "infobox": [{"key": "音乐", "value": o.4}]}) }).collect::<Vec<_>>()})
        } else {
            return Ok(Reply { status: 404, location: None, retry_after: None, crowded: false, body: vec![] });
        };
        Ok(Reply { status: 200, location: None, retry_after: None, crowded: false, body: body.to_string().into_bytes() })
    }
}

/// 搜尋「フルーツバスケット」也會找到「フルーツバスケット 1st season」。
fn stem(name: &str) -> &str {
    name.trim_start_matches("劇場版 ").split(" 1st").next().unwrap()
}

struct Rig {
    dir: tempfile::TempDir,
    db: Arc<Db>,
    ext: Arc<Ext>,
    web: Arc<Sites>,
}

impl Rig {
    /// 專輯：名稱、年份、演出者。
    fn new(albums: &[(&str, i64, &str)], all: &[One], background: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut db = lib::connect(&dir.path().join("library.db")).unwrap();
        for (i, (album, year, who)) in albums.iter().enumerate() {
            let t = json!({"ok": true, "title": "曲", "album": album, "artist": [who], "track": 1, "dur": 100.0, "year": year});
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (lib::normpath(&format!("{}/m/{i}/1.flac", if cfg!(windows) { "C:" } else { "" })), t.to_string())).unwrap();
        }
        lib::rebuild(&mut db, &[]).unwrap();
        Self::open(dir, all, background)
    }

    fn open(dir: tempfile::TempDir, all: &[One], background: bool) -> Self {
        let path = dir.path().join("library.db");
        let db = Arc::new(Db::open(path.clone()).unwrap());
        let web = Arc::new(Sites(all.to_vec(), Mutex::default()));
        let ext = Ext::open(&path, dir.path(), db.clone(), web.clone(), 0.0, background).unwrap();
        Self { dir, db, ext, web }
    }

    /// 關掉再開，這次會在背景做事。
    fn again(self, all: &[One]) -> Self {
        self.ext.stop();
        let new = tempfile::tempdir().unwrap();
        self.ext.store.with(|db| db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")).unwrap();
        for f in std::fs::read_dir(self.dir.path()).unwrap().flatten().filter(|f| f.path().is_file()) {
            std::fs::copy(f.path(), new.path().join(f.file_name())).unwrap();
        }
        let r = Self::open(new, all, true);
        r.ext.start(Box::new(|_| ()));
        r
    }

    fn page(&self, name: &str) -> (Value, Value) {
        let mut last = Value::Null;
        until(name, || { last = self.ext.work_view(&judge::tkey(name)).unwrap().unwrap(); last["busy"] == false });
        (last["kind"].clone(), last["year"].clone())
    }

    /// 總覽上的種類；沒有查過時也會照專輯名稱寫種類，所以看是不是認出來的年份。
    fn listed(&self, name: &str) -> Value {
        let all = self.db.read(|db| works::list(db, &works::all(db)?.iter().collect::<Vec<_>>())).unwrap();
        all.into_iter().find(|w| w["key"] == judge::tkey(name)).map_or(Value::Null, |w| json!([w["kind"], w["year"]]))
    }

    fn asked(&self, what: &str) -> usize {
        self.web.1.lock().unwrap().iter().filter(|x| x.contains(what)).count()
    }

    /// 0.9 存下的樣子：沒有記號。
    fn old(&self, kind: &str, name: &str, by: &str, v: Value) {
        self.ext.store.put(kind, &judge::tkey(name), &Item { due: 9e12, ..Item::ok("9", by, v) }).unwrap();
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.ext.stop();
    }
}

fn until(what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !f() {
        assert!(Instant::now() < end, "等不到：{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// 專輯名稱、年份、演出者 → 作品頁上的種類與年份；`None` 是空白。
#[test]
fn the_page_shows_the_right_one() {
    let basket: &[One] = &[("AniList", "TV", "フルーツバスケット", 2001, "大地丙太郎"), ("AniList", "TV", "フルーツバスケット 1st season", 2019, "横山克")];
    let april: &[One] = &[("AniList", "TV", "四月の庭", 2014, "甲"), ("Wikidata", "anime", "四月の庭", 2014, ""), ("Wikidata", "film", "四月の庭", 2016, ""), ("Bangumi", "anime", "四月の庭", 2014, "甲"), ("Bangumi", "film", "四月の庭", 2016, "乙")];
    let whale: &[One] = &[("AniList", "MOVIE", "鯨の庭", 1995, "甲"), ("Bangumi", "movie", "鯨の庭", 1995, "甲"), ("Bangumi", "film", "鯨の庭", 2022, "")];
    let both: &[One] = &[("AniList", "TV", "甘い庭", 2015, "同じ人"), ("AniList", "MOVIE", "劇場版 甘い庭", 2016, "丙"), ("Bangumi", "anime", "甘い庭", 2015, "同じ人"), ("Bangumi", "film", "甘い庭", 2015, "同じ人")];
    let ship: &[One] = &[("AniList", "TV", "船の庭", 2015, "甲"), ("Wikidata", "game", "船の庭", 2013, ""), ("Wikidata", "anime", "船の庭", 2015, "")];
    let maiden: &[One] = &[("AniList", "TV", "姫の庭", 2008, "甲")];
    let boys: &[One] = &[("Wikidata", "film", "水の庭", 2001, ""), ("Bangumi", "tv", "水の庭", 2003, "")];
    let space: &[One] = &[("AniList", "TV", "宇宙の庭", 1998, "甲"), ("Wikidata", "tv", "宇宙の庭", 2021, ""), ("Bangumi", "tv", "宇宙の庭", 2021, "")];
    let zero: &[One] = &[("AniList", "TV", "零の庭", 2016, "甲"), ("Bangumi", "anime", "零の庭", 2016, "甲"), ("Bangumi", "anime", "零の庭 3rd season", 2024, "")];
    let twin: &[One] = &[("AniList", "TV", "星の声", 2011, "丙"), ("Bangumi", "anime", "星の声", 2011, "丙"), ("Bangumi", "film", "星の声", 2012, "山田丁")];
    let war: &[One] = &[("AniList", "TV", "戦の庭", 2009, "同じ人"), ("Wikidata", "game", "戦の庭", 2008, ""), ("Wikidata", "anime", "戦の庭", 2009, "")];
    let some = |k: &'static str, y: i64| Some((k, y));
    for (album, year, who, sites, want) in [
        ("TVアニメ「フルーツバスケット」エンディングテーマ", 2019, "別人", basket, some("anime", 2019)),
        ("フルーツバスケット オリジナル・サウンドトラック", 2001, "別人", basket, some("anime", 2001)),
        ("フルーツバスケット オリジナル・サウンドトラック (復刻盤)", 2019, "別人", basket, some("anime", 2001)),
        // 真人電影
        ("映画「四月の庭」オリジナル・サウンドトラック", 2016, "乙", april, some("film", 2016)),
        ("TVアニメ「四月の庭」オリジナル・サウンドトラック", 2016, "乙", april, some("anime", 2014)),
        ("映画「鯨の庭」オリジナル・サウンドトラック", 2022, "乙", whale, some("film", 2022)),
        ("鯨の庭 サウンドトラック", 1995, "乙", whale, some("anime", 1995)),
        // 作曲的人兩邊都做過，專輯寫的是「映画」
        ("映画「甘い庭」オリジナル・サウンドトラック", 2015, "同じ人", both, some("film", 2015)),
        ("Netflix「宇宙の庭」オリジナル・サウンドトラック", 2021, "乙", space, some("tv", 2021)),
        ("フジテレビ系ドラマ「水の庭」オリジナル・サウンドトラック", 2003, "乙", boys, some("tv", 2003)),
        // 遊戲的原聲帶，後來才做成動畫
        ("船の庭 オリジナルサウンドトラック", 2014, "乙", ship, some("game", 2013)),
        ("姫の庭 サウンドトラック", 2007, "乙", maiden, None),
        ("TVアニメ「姫の庭」オープニングテーマ", 2007, "乙", maiden, some("anime", 2008)),
        // 舞台劇這些
        ("舞台「四月の庭」オリジナル・サウンドトラック", 2016, "乙", april, None),
        ("ミュージカル『船の庭』オリジナル・サウンドトラック", 2016, "乙", ship, None),
        ("プラネタリウム番組「鯨の庭」オリジナル・サウンドトラック", 1996, "乙", whale, None),
        // 同一兩年有兩部：專輯上的人在哪一部裡；都沒有就照舊
        ("星の声 オリジナル・サウンドトラック", 2012, "山田丁", twin, some("film", 2012)),
        ("星の声 オリジナル・サウンドトラック", 2012, "別人", twin, some("anime", 2011)),
        ("星の声 オリジナル・モーションピクチャー・サウンドトラック", 2012, "別人", twin, some("film", 2012)),
        // 同一個人做了遊戲與動畫，專輯比動畫早
        ("「戦の庭」オリジナル・サウンドトラック", 2008, "同じ人", war, some("game", 2008)),
        // 很多年後才出的專輯，沒有別部同名：照舊
        ("姫の庭 サウンドトラック", 2020, "乙", maiden, some("anime", 2008)),
        // 第三季的專輯還是同一個系列
        ("TVアニメ「零の庭」キャラクターソングアルバム3", 2025, "乙", zero, some("anime", 2016)),
    ] {
        let r = Rig::new(&[(album, year, who)], sites, false);
        r.ext.start(Box::new(|_| ()));
        let name = judge::works(album).pop().unwrap();
        let want = want.map_or((Value::Null, Value::Null), |(k, y)| (json!(k), json!(y)));
        assert_eq!(r.page(&name), want, "{album} {year}");
        if !want.1.is_null() {
            assert_eq!(r.listed(&name), json!([want.0, want.1]), "總覽和作品頁要一樣：{album}");
        }
    }
}

const FILM: &str = "映画「四月の庭」オリジナル・サウンドトラック";

/// 0.9 認錯的那幾部，更新後在背景慢慢改對；認對的、使用者選過的不再問，也不變。
#[test]
fn only_doubtful_pairs_are_asked_again() {
    let mut albums: Vec<(String, i64)> = (0..60).map(|i| (format!("TVアニメ「{}」オリジナルサウンドトラック", name(i)), 2015)).collect();
    albums.extend([FILM.into(), "舞台「石の庭」オリジナル・サウンドトラック".into(), "映画「風の庭」オリジナル・サウンドトラック".into(), "映画「雨の庭」オリジナル・サウンドトラック".into()].map(|x: String| (x, 2016)));
    let albums: Vec<(&str, i64, &str)> = albums.iter().map(|a| (a.0.as_str(), a.1, "乙")).collect();
    let sites: &[One] = &[("Wikidata", "anime", "四月の庭", 2014, ""), ("Wikidata", "film", "四月の庭", 2016, ""), ("AniList", "TV", "四月の庭", 2014, "甲"), ("Bangumi", "film", "四月の庭", 2016, "乙")];
    let r = Rig::new(&albums, &[], false);
    (0..60).for_each(|i| r.old("work", &name(i), "auto", json!({"title": name(i), "kind": "anime", "year": 2015})));
    let wrong = |y: i64| json!({"title": "別的", "kind": "anime", "format": "TV", "year": y, "cast": [], "series": []});
    r.old("work", "四月の庭", "auto", wrong(2014));
    r.old("anime", "四月の庭", "auto", wrong(2014));
    r.old("work", "石の庭", "auto", wrong(2015));
    // 使用者選的看起來也不合，但那是他選的
    r.old("work", "風の庭", "user", wrong(2001));
    r.ext.store.put("work", "雨の庭", &Item { state: "off".into(), by: "user".into(), due: 9e12, ..Default::default() }).unwrap();
    let r = r.again(sites);
    until("在背景改對", || r.listed("四月の庭") == json!(["film", 2016]));
    until("舞台劇清掉", || r.ext.store.get("work", "石の庭").unwrap().state == "none");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!((r.asked("wbsearchentities"), r.asked("graphql.anilist.co")), (1, 0), "{:?}", r.web.1.lock().unwrap());
    assert!(r.asked("search/subjects") <= 2 && (0..60).all(|i| r.listed(&name(i)) == json!(["anime", 2015])));
    assert_eq!((r.listed("風の庭"), r.listed("雨の庭")), (json!(["anime", 2001]), Value::Null));
    let x = r.ext.store.get("work", "風の庭").unwrap();
    assert_eq!((x.by.as_str(), x.id.as_str(), &x.data["year"]), ("user", "9", &json!(2001)));
    // 看到那一頁時才再問 AniList，問過就不再問
    assert_eq!(r.page("四月の庭"), (json!("film"), json!(2016)));
    let n = r.web.1.lock().unwrap().len();
    assert_eq!((r.asked("graphql.anilist.co"), r.page("四月の庭"), r.web.1.lock().unwrap().len()), (1, (json!("film"), json!(2016)), n));
    // 再開一次也不會重來
    let r = r.again(sites);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!((r.asked("wbsearchentities"), r.asked("graphql.anilist.co"), r.asked("search/subjects")), (0, 0, 0));
}

fn name(i: usize) -> String {
    format!("{}の星", char::from_u32(0x4e00 + i as u32).unwrap())
}

/// 沒有連線：舊的紀錄一筆都不丟，別的作品照舊；退回 0.9 也讀得到。
#[test]
fn nothing_is_lost_without_a_connection() {
    let r = Rig::new(&[(FILM, 2016, "乙"), ("ミュージカル「石の庭」サウンドトラック", 2016, "乙")], &[], false);
    let old = json!({"title": "四月の庭", "kind": "anime", "format": "TV", "year": 2014, "cast": []});
    r.old("anime", "四月の庭", "auto", old.clone());
    r.old("work", "石の庭", "auto", json!({"title": "石の庭", "kind": "game", "year": 2015}));
    r.ext.set_on(false).unwrap();
    // 不知道是哪一部電影，先照舊；舞台劇不必問就知道不是
    assert_eq!(r.page("四月の庭"), (json!("anime"), json!(2014)));
    assert_eq!(r.page("石の庭"), (Value::Null, Value::Null));
    assert_eq!(r.web.1.lock().unwrap().len(), 0);
    let x = r.ext.store.get("anime", &judge::tkey("四月の庭")).unwrap();
    assert_eq!((x.state.as_str(), x.id.as_str(), x.data), ("ok", "9", old));
    assert_eq!(r.ext.store.get("work", &judge::tkey("石の庭")).unwrap().state, "ok");
    assert!(Path::new(r.dir.path()).join("external.db").is_file());
}

/// 0.9 先認錯成動畫，Bangumi 才跟著留白。AniList 更正成空白之後，Bangumi 要再問一次，不必等四十五天。
#[test]
fn a_corrected_pair_asks_bangumi_again() {
    let r = Rig::new(&[(FILM, 2016, "乙")], &[("AniList", "TV", "四月の庭", 2014, "甲"), ("Bangumi", "film", "四月の庭", 2016, "")], false);
    r.old("anime", "四月の庭", "auto", json!({"title": "四月の庭", "kind": "anime", "format": "TV", "year": 2014, "cast": []}));
    r.ext.store.put("bgm:work", "四月の庭", &Item { due: 9e12, ..Item::none(json!({"q": "四月の庭"}), json!([])) }).unwrap();
    r.ext.start(Box::new(|_| ()));
    assert_eq!(r.page("四月の庭"), (json!("film"), json!(2016)));
}

/// 名稱是「〇」開頭的也一樣：總覽和作品頁是同一部，背景問過就停，不會一直排同一筆。
#[test]
fn a_name_starting_with_a_circle_is_not_special() {
    let r = Rig::new(&[("映画「〇〇の庭」オリジナル・サウンドトラック", 2016, "乙")], &[], false);
    r.old("work", "〇〇の庭", "auto", json!({"title": "〇〇の庭", "kind": "anime", "format": "TV", "year": 1996}));
    let r = r.again(&[("Wikidata", "film", "〇〇の庭", 2016, ""), ("Bangumi", "film", "〇〇の庭", 2016, "")]);
    until("在背景改對", || r.listed("〇〇の庭") == json!(["film", 2016]));
    assert_eq!(r.page("〇〇の庭"), (json!("film"), json!(2016)));
}
