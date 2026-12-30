//! 下載過的離線角色資料：下載、換上、清掉，以及什麼時候才用。匯出是假的，不連網。
use rondo_core::db::Db;
use rondo_core::ext::net::{flow, Reply, Request, Web};
use rondo_core::ext::store::{Item, Store};
use rondo_core::ext::{songs, Ext};
use rondo_core::library as lib;
use rondo_core::rule::Rule;
use rondo_core::works;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const LATEST: &str = "https://raw.githubusercontent.com/bangumi/Archive/master/aux/latest.json";
const FILE: &str = "https://github.com/bangumi/Archive/releases/download/archive/dump-2026-12-22.zip";
const REAL: &str = "https://release-assets.githubusercontent.com/x/dump.zip?sig=1";

/// 一部作品：名稱、年份、種類（1 是 TV、2 是 OVA、3 是劇場版），與（角色、聲優、關聯種類）。
type Show = (&'static str, i64, i64, &'static [(&'static str, &'static str, i64)]);

const SHOWS: &[Show] = &[
    ("星の庭", 1985, 1, &[("星野そら", "甲野一", 0)]),
    ("星の庭", 2022, 1, &[("星野そら", "乙川二", 0), ("子供から", "乙川二", 0), ("子供から", "丙山三", 0), ("吹替の人", "丁田四", 0), ("吹替の人", "Dub", 5), ("外国の人", "陈某", 0), ("外国の人", "戊井五", 4), ("謎の人", "？？？", 0), ("訳だけの人", "Dub", 1)]),
    ("海の家", 2010, 1, &[("朽木るみ", "己田六", 0), ("脇役の人", "庚野七", 0)]),
    ("海の家", 2011, 3, &[("朽木るみ", "己田六", 0), ("脇役の人", "辛島八", 0)]),
];

fn zip(files: &[(&str, String)]) -> Vec<u8> {
    let (mut out, mut dir) = (Vec::new(), Vec::new());
    for (name, text) in files {
        let mut z = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
        z.write_all(text.as_bytes()).unwrap();
        let body = z.finish().unwrap();
        // 和真的一樣：大小寫在後面與目錄裡，不在開頭
        let head = |sizes: bool| [&[20, 0, 8, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0][..], &(if sizes { body.len() as u32 } else { 0 }).to_le_bytes(), &(if sizes { text.len() as u32 } else { 0 }).to_le_bytes(), &(name.len() as u16).to_le_bytes(), &[0, 0]].concat();
        let at = out.len() as u32;
        out.extend([b"PK\x03\x04", &head(false)[..], name.as_bytes(), &body, b"PK\x07\x08", &[0; 12]].concat());
        dir.extend([b"PK\x01\x02\x14\x00", &head(true)[..], &[0; 10], &at.to_le_bytes(), name.as_bytes()].concat());
    }
    let (n, at) = (files.len() as u16, out.len() as u32);
    out.extend(&dir);
    out.extend([b"PK\x05\x06\0\0\0\0", &n.to_le_bytes()[..], &n.to_le_bytes(), &(dir.len() as u32).to_le_bytes(), &at.to_le_bytes(), &[0, 0]].concat());
    out
}

/// 仿官方的匯出；另外塞一千部沒有人要的，像真的一樣多。
fn dump(shows: &[Show]) -> Vec<u8> {
    zip(&files(shows))
}

fn files(shows: &[Show]) -> Vec<(&'static str, String)> {
    let (mut subjects, mut chars, mut people, mut links) = (String::new(), String::new(), String::new(), String::new());
    let mut n = 0;
    let mut add = |title: &str, kind: i64, year: i64, platform: i64, cast: &[(&str, &str, i64)]| {
        n += 1;
        subjects += &format!("{}\n", json!({"id": n, "type": kind}).to_string().replace('}', &format!(",{}", &json!({"name": title, "date": format!("{year}-04-01"), "platform": platform, "summary": "很長\n的"}).to_string()[1..])));
        let mut last = "";
        for (i, (who, cv, rel)) in cast.iter().enumerate() {
            let id = |k: usize| n * 100 + k as i64;
            // 同一個角色接著寫的是同一個編號
            let c = if *who == last { id(i - 1) } else { id(i) };
            if *who != last {
                chars += &format!("{}\n", json!({"id": c}).to_string().replace('}', &format!(",{}", &json!({"name": who, "infobox": ""}).to_string()[1..])));
            }
            last = who;
            people += &format!("{}\n", json!({"id": id(i)}).to_string().replace('}', &format!(",{}", &json!({"name": cv}).to_string()[1..])));
            links += &format!("{}\n", json!({"person_id": id(i), "subject_id": n, "character_id": c, "type": rel, "summary": ""}));
        }
    };
    for (title, year, platform, cast) in shows {
        add(title, 2, *year, *platform, cast);
    }
    add("星の庭", 4, 2022, 1, &[("遊戲的人", "壬生九", 0)]);
    for i in 0..1100 {
        add(&format!("別的動畫{i}"), 2, 2000, 1, &[("路人", "某人", 0)]);
    }
    vec![("subject.jsonlines", subjects), ("person.jsonlines", people), ("character.jsonlines", chars), ("episode.jsonlines", "壞的".into()), ("person-characters.jsonlines", links)]
}

/// 一張單曲：名稱、演出者、日期、說明、曲目，與（動畫的編號、關聯種類）。
type Single = (&'static str, &'static str, &'static str, &'static str, &'static [&'static str], &'static [(i64, i64)]);

const SINGLES: &[Single] = &[
    ("GO! GO! 星", "放課後の庭", "2022-04-20", "TVアニメ「星の庭」オープニングテーマ", &["GO! GO! 星", "別の歌", "GO! GO! 星 (Instrumental)"], &[(2, 3003)]),
    // 主題歌是第二首：說明寫了；另一張沒有任何旁證
    ("表の歌", "歌手甲", "2010-05-01", "カップリングにTVアニメ「海の家」のエンディングテーマ「裏の歌」を収録", &["表の歌", "裏の歌"], &[(3, 3004)]),
    ("どっちの歌", "歌手甲", "2010-05-01", "", &["どっちの歌", "もう一つ"], &[(3, 3004)]),
    // 只有一首；三個人一起唱，也用在劇場版
    ("みんなの歌", "星野そら(CV:乙川二)、海野(CV:丙山三)、森(CV:丁田四)", "2010-06-01", "", &["みんなの歌"], &[(3, 3005), (4, 3005)]),
    // 不同歌手的同名歌
    ("Promise", "歌手乙", "2010-06-01", "", &["Promise"], &[(3, 3003)]),
    ("古い歌/新しい歌", "歌手丙", "2010-06-01", "", &["古い歌", "新しい歌"], &[(3, 3003)]),
];

/// 上面那份匯出，加上單曲。
fn with_songs(shows: &[Show], singles: &[Single]) -> Vec<u8> {
    let mut all = files(shows);
    let (mut links, mut tracks) = (String::new(), String::new());
    for (n, (name, artist, date, about, songs, on)) in singles.iter().enumerate() {
        let id = 90_000 + n as i64;
        all[0].1 += &format!("{{\"id\":{id},\"type\":3,{}\n", &json!({"name": name, "date": date, "platform": 0, "infobox": format!("{{{{Infobox Album\r\n|艺术家= {artist}\r\n}}}}"), "summary": about}).to_string()[1..]);
        for (i, t) in songs.iter().enumerate() {
            tracks += &format!("{}\n", json!({"id": id * 100 + i as i64, "name": t, "description": "\"subject_id\":1,", "disc": 1, "sort": i + 1, "type": 0, "subject_id": id}));
        }
        for (a, t) in *on {
            links += &format!("{}\n{}\n", json!({"subject_id": a, "relation_type": t, "related_subject_id": id}), json!({"subject_id": id, "relation_type": t, "related_subject_id": a}));
        }
    }
    all[3].1 = tracks;
    all.extend([("subject-relations.jsonlines", links), ("subject-persons.jsonlines", String::new())]);
    zip(&all)
}

/// 假的 GitHub。
struct Hub {
    file: Mutex<Vec<u8>>,
    /// 說明裡寫的雜湊；空的就是對的
    sum: Mutex<String>,
    to: Mutex<String>,
    slow: AtomicBool,
    pulls: AtomicUsize,
}

impl Hub {
    fn new(file: Vec<u8>) -> Arc<Self> {
        Arc::new(Self { file: Mutex::new(file), sum: Mutex::default(), to: Mutex::new(REAL.into()), slow: AtomicBool::new(false), pulls: AtomicUsize::new(0) })
    }
}

fn reply(status: u16, body: Vec<u8>, location: Option<String>) -> Result<Reply, String> {
    Ok(Reply { status, location, retry_after: None, crowded: false, body })
}

impl Web for Hub {
    fn send(&self, r: &Request) -> Result<Reply, String> {
        if r.url != LATEST {
            return reply(404, vec![], None);
        }
        let file = self.file.lock().unwrap();
        let mut sum = self.sum.lock().unwrap().clone();
        if sum.is_empty() {
            sum = Sha256::digest(&*file).iter().map(|b| format!("{b:02x}")).collect();
        }
        reply(200, json!({"browser_download_url": FILE, "size": file.len(), "digest": format!("sha256:{sum}"), "created_at": "2026-12-22T21:03:42Z"}).to_string().into_bytes(), None)
    }

    fn pull(&self, url: &str, put: &mut dyn FnMut(&[u8]) -> Result<(), String>) -> Result<Reply, String> {
        self.pulls.fetch_add(1, Ordering::SeqCst);
        match url {
            FILE => reply(302, vec![], Some(self.to.lock().unwrap().clone())),
            REAL => {
                let file = self.file.lock().unwrap().clone();
                for b in file.chunks(4096) {
                    put(b)?;
                    if self.slow.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(30));
                    }
                }
                reply(200, vec![], None)
            }
            _ => panic!("不該連到 {url}"),
        }
    }
}

struct Lab {
    dir: tempfile::TempDir,
    db: Arc<Db>,
    ext: Arc<Ext>,
    hub: Arc<Hub>,
}

impl Lab {
    /// （專輯、年份、演出者）
    fn new(albums: &[(&str, i64, &str)], shows: &[Show]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.db");
        let mut db = lib::connect(&path).unwrap();
        for (i, (album, year, who)) in albums.iter().enumerate() {
            let t = json!({"ok": true, "title": format!("曲{i}"), "album": album, "artist": [who], "year": year, "track": 1, "dur": 240});
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/m/{i}.flac"), t.to_string())).unwrap();
        }
        lib::rebuild(&mut db, &[]).unwrap();
        let (hub, db) = (Hub::new(dump(shows)), Arc::new(Db::open(path.clone()).unwrap()));
        let ext = Ext::open(&path, dir.path(), db.clone(), hub.clone(), 0.0, false).unwrap();
        Self { dir, db, ext, hub }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn state(&self) -> Value {
        self.ext.status().unwrap()["cast"].clone()
    }

    fn get(&self) -> Value {
        assert!(self.ext.get_cast());
        self.wait()
    }

    fn wait(&self) -> Value {
        let t = Instant::now();
        while self.state()["on"] == true {
            assert!(t.elapsed() < Duration::from_secs(60));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!self.file("cast.zip").exists() && !self.file("cast.new").exists(), "下載的整包用完就刪");
        self.state()
    }

    fn view(&self, name: &str) -> Value {
        let id = self.db.read(|db| lib::ids(db, "SELECT id FROM people WHERE name=?", vec![name.to_string().into()])).unwrap();
        self.ext.person_view(*id.first().unwrap_or_else(|| panic!("沒有 {name}"))).unwrap().unwrap()
    }

    /// 人物頁上的聲優。
    fn cv(&self, name: &str) -> Vec<String> {
        self.view(name)["cast"].as_array().unwrap().iter().map(|c| format!("{}{}", c["name"].as_str().unwrap(), c["from"].as_str().map(|f| format!("（{f}）")).unwrap_or_default())).collect()
    }
}

fn song(work: &str) -> String {
    format!("TVアニメ「{work}」キャラクターソング")
}

/// 同名的重製版看年份；兩位聲優、首發不是日文、只有譯配、沒有名字的，都留白。遊戲不算。
#[test]
fn it_fills_only_what_is_certain() {
    let (new, sea) = (song("星の庭"), song("海の家"));
    let film = "劇場版アニメ「海の家」主題歌";
    let l = Lab::new(&[(&new, 1986, "星野そら"), (&format!("{new} 2"), 2022, "子供から"), (&format!("{new} 3"), 2022, "吹替の人"), (&format!("{new} 4"), 2022, "外国の人"), (&format!("{new} 5"), 2022, "謎の人"), (&format!("{new} 6"), 2022, "訳だけの人"),
        (&format!("{new} 7"), 2022, "遊戲的人"), (&sea, 2010, "朽木るみ"), (film, 2011, "脇役の人")], SHOWS);
    assert_eq!((l.state()["works"].clone(), l.cv("星野そら")), (Value::Null, vec![]), "沒有下載就和以前一樣");
    let s = l.get();
    assert_eq!((&s["works"], &s["at"], &s["error"]), (&json!(1104), &json!("2026-12-22"), &Value::Null), "{s}");
    assert_eq!(l.cv("星野そら"), ["甲野一（Bangumi）"], "1986 年的是舊的那部");
    assert_eq!(l.cv("吹替の人"), ["丁田四（Bangumi）"], "英文配音不影響原聲");
    for who in ["子供から", "外国の人", "謎の人", "訳だけの人", "遊戲的人"] {
        assert!(l.cv(who).is_empty(), "{who} {:?}", l.cv(who));
    }
    assert_eq!(l.cv("朽木るみ"), ["己田六（Bangumi）"]);
    // TV 版與隔年的劇場版換了人：專輯說是哪一部就是哪一部，沒說的留白
    assert_eq!(l.cv("脇役の人"), ["辛島八（Bangumi）"]);
    for (album, want) in [(sea.as_str(), vec!["庚野七（Bangumi）"]), ("アニメ「海の家」キャラクターソング", vec![])] {
        let l = Lab::new(&[(album, 2010, "脇役の人")], SHOWS);
        l.get();
        assert_eq!(l.cv("脇役の人"), want, "{album}");
    }
}

/// 舊動畫的復刻盤寫的是現在的年份，不能配成重製版的聲優。舞台劇、真人版也不用。
#[test]
fn reissues_and_other_stagings_stay_empty() {
    for (album, year, want) in [("TVアニメ「星の庭」キャラクターソング", 2022, 1), ("TVアニメ「星の庭」音楽集 復刻盤", 2022, 0), ("TVアニメ「星の庭」40周年記念盤", 2022, 0), ("TVアニメ「星の庭」COMPLETE BOX", 2023, 0), ("TVアニメ「星の庭」キャラクターソング", 2015, 0),
        ("TVアニメ「星の庭」 音楽全史", 2022, 0), ("TVアニメ「星の庭」音楽集 (ANIMEX1200シリーズ)", 2022, 0), ("TVアニメ「星の庭」音楽集 [SHM-CD]", 2022, 0), ("懐かしのTVアニメ「星の庭」名曲選", 2022, 0), ("TVアニメ「星の庭」1985年版 音楽集", 2022, 0), ("TVアニメ「星の庭」音楽集 2022", 2022, 1),
        ("舞台「星の庭」オリジナル・サウンドトラック", 2022, 0), ("実写ドラマ「星の庭」オリジナル・サウンドトラック", 2022, 0), ("「星の庭」オリジナル・サウンドトラック", 2022, 0)] {
        let l = Lab::new(&[(album, year, "星野そら")], SHOWS);
        l.get();
        assert_eq!(l.cv("星野そら").len(), want, "{album} {year}");
    }
}

/// AniList 已經有的不動；它沒列到的角色才加，姓名寫反的照 Bangumi 的順序，也寫明來源。
#[test]
fn anilist_comes_first() {
    let sea = song("海の家");
    let l = Lab::new(&[(&sea, 2010, "朽木るみ"), (&format!("{sea} 2"), 2010, "脇役の人"), (&format!("{sea} 3"), 2010, "別の役")], &SHOWS[2..3]);
    let store = Store::open(&l.file("library.db")).unwrap();
    let anime = json!({"title": "海の家", "year": 2010, "format": "TV", "cast": [{"name": "朽木るみ", "cv": ["六己田"]}, {"name": "別の役", "cv": ["癸生十"]}]});
    store.put("anime", "海の家", &Item { due: 9e9, ..Item::ok("1", "auto", anime) }).unwrap();
    assert_eq!((l.cv("朽木るみ"), l.cv("脇役の人"), l.cv("別の役")), (vec!["六己田".to_string()], vec![], vec!["癸生十".to_string()]));
    l.get();
    assert_eq!((l.cv("朽木るみ"), l.cv("脇役の人"), l.cv("別の役")), (vec!["己田六（Bangumi）".to_string()], vec!["庚野七（Bangumi）".to_string()], vec!["癸生十".to_string()]));
    // 使用者說這部作品不要配對
    store.put("work", "海の家", &Item { by: "user".into(), state: "off".into(), due: 9e9, ..Item::ok("", "user", Value::Null) }).unwrap();
    assert_eq!((l.cv("朽木るみ"), l.cv("脇役の人")), (vec![], vec![]));
}

/// 聲優頁的角色：靠離線資料才連到歌的寫明來源；標籤自己寫的、AniList 也有的不寫。
#[test]
fn roles_say_where_they_come_from() {
    let (sea, star) = (song("海の家"), song("星の庭"));
    let l = Lab::new(&[(&sea, 2010, "朽木るみ"), (&sea, 2010, "己田六"), (&format!("{sea} 2"), 2010, "脇役の人(CV:庚野七)"), (&star, 2022, "星野そら"), (&star, 2022, "乙川二")], SHOWS);
    let store = Store::open(&l.file("library.db")).unwrap();
    store.put("anime", "星の庭", &Item { due: 9e9, ..Item::ok("1", "auto", json!({"title": "星の庭", "year": 2022, "format": "TV", "cast": [{"name": "星野そら", "cv": ["乙川二"]}]})) }).unwrap();
    let roles = |who: &str| l.view(who)["roles"].as_array().unwrap().iter().map(|r| format!("{} {} {}", r["char"]["name"].as_str().unwrap(), r["n"], r["from"].as_str().unwrap_or("-"))).collect::<Vec<_>>();
    assert_eq!((roles("己田六"), roles("庚野七"), roles("乙川二")), (vec![], vec!["脇役の人 1 -".to_string()], vec!["星野そら 1 -".to_string()]));
    l.get();
    assert_eq!((roles("己田六"), roles("庚野七"), roles("乙川二")), (vec!["朽木るみ 1 Bangumi".to_string()], vec!["脇役の人 1 -".to_string()], vec!["星野そら 1 -".to_string()]));
}

/// 下載壞掉、取消、轉到別的網域、關掉 Bangumi：原本的留著或整個清掉，音樂庫一個字都不動。
#[test]
fn downloading_is_all_or_nothing() {
    let l = Lab::new(&[(&song("星の庭"), 2022, "星野そら")], SHOWS);
    let library = || l.db.read(|db| lib::rows(db, "SELECT group_concat(name||COALESCE(sql,'')) s,(SELECT COUNT(*) FROM people) n,(SELECT COUNT(*) FROM x_item) x FROM sqlite_master", vec![])).unwrap();
    let was = library();
    // 還沒有的時候失敗
    *l.hub.sum.lock().unwrap() = "0".repeat(64);
    let s = l.get();
    assert!(s["works"].is_null() && s["error"] == "下載的檔案和說明的不同", "{s}");
    l.hub.sum.lock().unwrap().clear();
    *l.hub.to.lock().unwrap() = "https://evil.example/dump.zip".into();
    assert_eq!(l.get()["error"], "對方轉到別的地方，沒有下載");
    *l.hub.to.lock().unwrap() = REAL.into();
    assert_eq!(l.get()["works"], 1104);
    // 已經是最新的不再下載
    let n = l.hub.pulls.load(Ordering::SeqCst);
    assert_eq!((&l.get()["works"], l.hub.pulls.load(Ordering::SeqCst)), (&json!(1104), n));
    // 換新的時候：內容不對、取消，都還是舊的
    *l.hub.file.lock().unwrap() = zip(&[("subject.jsonlines", String::new())]);
    let s = l.get();
    assert!(s["works"] == 1104 && s["error"] == "壓縮檔裡沒有 person-characters.jsonlines", "{s}");
    *l.hub.file.lock().unwrap() = dump(&SHOWS[..1]);
    l.hub.slow.store(true, Ordering::SeqCst);
    assert!(l.ext.get_cast() && !l.ext.get_cast(), "一次只做一個");
    while l.state()["done"].as_u64().unwrap_or(0) == 0 { std::thread::sleep(Duration::from_millis(2)); }
    l.ext.offline.halt();
    let s = l.wait();
    assert!(s["works"] == 1104 && s["error"].is_null(), "取消不是錯誤 {s}");
    assert_eq!(l.cv("星野そら"), ["乙川二（Bangumi）"]);
    // 做到一半關掉程式留下的，下次開啟時清掉；壞掉的檔案當成沒有
    std::fs::write(l.file("cast.zip"), b"half").unwrap();
    let open = |dir: &Path| Ext::open(&dir.join("library.db"), dir, l.db.clone(), l.hub.clone(), 0.0, false).unwrap();
    assert!(open(l.dir.path()).status().unwrap()["cast"]["works"] == 1104 && !l.file("cast.zip").exists());
    let other = tempfile::tempdir().unwrap();
    std::fs::write(other.path().join("cast.db"), b"broken").unwrap();
    assert!(open(other.path()).status().unwrap()["cast"]["works"].is_null());
    // 下載途中關掉 Bangumi：不會又冒出來
    assert!(l.ext.get_cast());
    l.ext.set_bangumi(false).unwrap();
    assert!(l.wait()["works"].is_null() && !l.file("cast.db").exists() && !l.ext.get_cast());
    assert_eq!((l.cv("星野そら"), library()), (vec![], was));
}

/// 角色上千的長篇、好幾張專輯：人物頁不能因此變慢。
#[test]
fn a_huge_cast_stays_fast() {
    let cast: Vec<(&str, &str, i64)> = (0..1000).map(|i| (&*format!("端役の{i}番").leak(), &*format!("声優の{i}番").leak(), 0)).collect();
    let titles: Vec<String> = (0..12).map(|i| format!("{} {i}", song("長い話"))).collect();
    let l = Lab::new(&titles.iter().map(|t| (&**t, 2000, "端役の7番")).collect::<Vec<_>>(), &[("長い話", 2000, 1, cast.leak())]);
    let anime = json!({"title": "長い話", "year": 2000, "format": "TV", "cast": (0..25).map(|i| json!({"name": format!("端役の{i}番"), "cv": [format!("の声優{i}番")]})).collect::<Vec<_>>()});
    Store::open(&l.file("library.db")).unwrap().put("anime", "長い話", &Item { due: 9e9, ..Item::ok("1", "auto", anime) }).unwrap();
    l.get();
    let t = Instant::now();
    assert_eq!(l.cv("端役の7番"), ["声優の7番（Bangumi）"]);
    assert!(t.elapsed() < Duration::from_millis(700), "{:?}", t.elapsed());
}

/// 檔案後來壞掉或被改過：人物頁照常，只是當成沒有下載。
#[test]
fn a_damaged_file_does_not_break_the_page() {
    let l = Lab::new(&[(&song("星の庭"), 2022, "星野そら")], SHOWS);
    l.get();
    let (id, file) = (l.view("星野そら")["key"].clone(), l.file("cast.db"));
    let page: i64 = rusqlite::Connection::open(&file).unwrap().query_row("SELECT rootpage FROM sqlite_master WHERE name='i_key'", [], |r| r.get(0)).unwrap();
    let mut b = std::fs::read(&file).unwrap();
    b[(page as usize - 1) * 4096..page as usize * 4096].fill(0x5a);
    std::fs::write(&file, b).unwrap();
    l.ext.offline.reopen();
    assert_eq!(l.state()["works"], 1104, "開得起來，用到才知道壞了");
    let v = l.view("星野そら");
    assert_eq!((&v["key"], &v["cast"]), (&id, &json!([])));
    assert!(l.state()["works"].is_null(), "壞掉的不再當成有");
    // 整理好的時候別的程式剛好開著舊的，Windows 換不掉：等它放開
    let held = rusqlite::Connection::open(&file).unwrap();
    held.query_row("SELECT 1 FROM meta LIMIT 1", [], |_| Ok(())).unwrap();
    let free = std::thread::spawn(move || { std::thread::sleep(Duration::from_millis(1500)); drop(held) });
    let s = l.get();
    free.join().unwrap();
    assert_eq!((&s["works"], &s["error"]), (&json!(1104), &Value::Null), "可以重新下載");
    assert_eq!(l.cv("星野そら"), ["乙川二（Bangumi）"]);
}

/// 檔案刪不掉（別的程式開著）的時候，關掉 Bangumi 還是要清掉其他的，而且不再用它。
#[test]
fn turning_bangumi_off_clears_the_rest_even_if_the_file_stays() {
    let l = Lab::new(&[(&song("星の庭"), 2022, "星野そら")], SHOWS);
    l.get();
    let store = Store::open(&l.file("library.db")).unwrap();
    store.put("bgm:work", "星の庭", &Item { due: 9e9, ..Item::ok("1", "auto", json!({"text": "介紹"})) }).unwrap();
    // Windows 上別的程式開著就刪不掉；別的系統照樣刪得掉，所以換成一個資料夾
    let other = rusqlite::Connection::open(l.file("cast.db")).unwrap();
    other.query_row("SELECT COUNT(*) FROM work", [], |r| r.get::<_, i64>(0)).unwrap();
    if !cfg!(windows) {
        std::fs::remove_file(l.file("cast.db")).unwrap();
        std::fs::create_dir(l.file("cast.db")).unwrap();
    }
    assert!(l.ext.set_bangumi(false).is_err());
    let left = l.db.read(|db| lib::rows(db, "SELECT COUNT(*) n FROM x_item WHERE kind='bgm:work'", vec![])).unwrap()[0]["n"].clone();
    assert_eq!((left, l.cv("星野そら"), l.state()["works"].clone()), (json!(0), vec![], Value::Null));
}

/// 問題報告裡看得到為什麼下載失敗。
#[test]
fn the_report_keeps_why_it_failed() {
    for m in ["整理離線的歌曲資料失敗：匯出的格式不同", "離線的歌曲資料壞了，不再使用：", "對片頭曲與片尾曲失敗：", "下載離線的角色資料失敗：下載的檔案和說明的不同", "下載離線的角色資料失敗：對方一直沒有回應", "離線的角色資料壞了，不再使用："] {
        assert_eq!(rondo_core::report::distill(m), m);
    }
}

/// 下載到一半對方不再送東西（休眠、換網路）：可以取消，太久也會自己停。
#[test]
fn a_stalled_download_can_be_stopped() {
    struct Stuck(bool);
    impl std::io::Read for Stuck {
        fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
            if std::mem::take(&mut self.0) { b[0] = 7; return Ok(1); }
            std::thread::sleep(Duration::from_secs(30));
            Ok(0)
        }
    }
    let t = Instant::now();
    let (mut asked, mut seen) = (0, 0);
    let r = flow(Stuck(true), Duration::from_secs(60), &mut |b| { seen += b.len(); asked += usize::from(b.is_empty()); if asked == 2 { Err("停止".into()) } else { Ok(()) } });
    assert_eq!((r, seen), (Err("停止".to_string()), 1));
    assert_eq!(flow(Stuck(false), Duration::from_millis(400), &mut |_| Ok(())), Err("對方一直沒有回應".to_string()));
    assert!(t.elapsed() < Duration::from_secs(10));
    let (big, mut out) = (vec![9u8; 1_000_000], Vec::<u8>::new());
    flow(std::io::Cursor::new(big.clone()), Duration::from_secs(5), &mut |b| { out.extend(b); Ok(()) }).unwrap();
    assert_eq!(out, big);
}

/// 歌名、演出者、專輯、年份。
fn singles(songs: &[(&str, &str, &str, i64)]) -> Lab {
    singles_of(SHOWS, SINGLES, songs)
}

fn singles_of(shows: &[Show], dump: &[Single], songs: &[(&str, &str, &str, i64)]) -> Lab {
    let l = Lab::new(&[], shows);
    *l.hub.file.lock().unwrap() = with_songs(shows, dump);
    let tags = |t: &(&str, &str, &str, i64)| json!({"ok": true, "title": t.0, "artist": [t.1], "album": t.2, "year": t.3, "track": 1, "disc": 1, "dur": 200, "rate": 44100, "bits": 16}).to_string();
    let mut db = lib::connect(&l.file("library.db")).unwrap();
    for (i, t) in songs.iter().enumerate() {
        db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/歌/{i}/1.flac"), tags(t))).unwrap();
    }
    lib::rebuild(&mut db, &[]).unwrap();
    l
}

/// 每首歌屬於哪部、什麼歌。
fn themes(l: &Lab) -> Vec<String> {
    l.db.read(|db| Ok(songs::themes(db, "1", &[])?.into_iter().map(|t| {
        let title: String = db.query_row("SELECT title FROM tracks WHERE id=?", [t.id], |r| r.get(0)).unwrap();
        format!("{title}→{} {:?}", t.name, t.uses)
    }).collect())).unwrap()
}

/// 歌名與演出者都要對得上；同一張的另一首、只有歌名相同的、伴奏與成員自己唱的都不算。
#[test]
fn a_single_finds_its_anime() {
    let l = singles(&[
        ("GO! GO! 星 (TV size)", "放課後の庭", "アニソン合輯", 2023), ("GO!GO!星", "別の人", "翻唱", 2023), ("GO! GO! 星 (Instrumental)", "放課後の庭", "GO! GO! 星", 2022), ("別の歌", "放課後の庭", "GO! GO! 星", 2022),
        ("表の歌", "歌手甲", "表の歌", 2010), ("裏の歌", "歌手甲", "表の歌", 2010), ("どっちの歌", "歌手甲", "どっちの歌", 2010),
        ("みんなの歌", "星野そら・海野・森", "みんなの歌", 2010), ("みんなの歌", "海野(CV:丙山三)", "独唱", 2012),
        ("Promise", "歌手乙", "Promise", 2010), ("Promise", "歌手乙", "昔の専輯", 2003), ("Promise", "歌手丁", "Promise", 2010), ("古い歌", "歌手丙", "古い歌/新しい歌", 2010),
    ]);
    assert!(l.state()["songs"].is_null() && themes(&l).is_empty() && !l.ext.match_songs().unwrap());
    let s = l.get();
    assert!(s["songs"].as_i64() > Some(0) && s["error"].is_null(), "{s}");
    assert!(l.ext.songs_due());
    assert!(l.ext.match_songs().unwrap() && !l.ext.match_songs().unwrap(), "沒變就說沒變");
    assert!(!l.ext.songs_due(), "下次開啟不必再對");
    assert_eq!(themes(&l), ["GO! GO! 星 (TV size)→星の庭 [0]", "裏の歌→海の家 [1]", "みんなの歌→海の家 [2]", "Promise→海の家 [0]"]);
    // 總覽、作品頁、播放都列這幾首；劇場版和 TV 版名稱相同，算同一部
    let v = l.ext.work_view("海の家").unwrap().unwrap();
    let all = l.db.read(works::all).unwrap();
    let sea = all.iter().find(|w| w.key == "海の家").unwrap();
    let list = l.db.read(|db| works::list(db, &[sea])).unwrap();
    assert_eq!((v["songs"].as_array().unwrap().len(), sea.songs.len(), l.db.read(|db| works::tracks(db, sea)).unwrap().len(), &list[0]["n"]), (3, 3, 3, &json!(3)));
    assert_eq!((&list[0]["kind"], &list[0]["year"], &v["kind"], &v["year"]), (&json!("anime"), &json!(2010), &json!("anime"), &json!(2010)));
    let rule = |op: &str| { let r = Rule::parse(&json!({"rules": [{"f": "work", "op": op, "v": "海の家"}]})).unwrap(); l.db.read(|db| rondo_core::rule::run(db, &r, 0)).unwrap().len() };
    assert_eq!((rule("is"), rule("not")), (3, 10));
    // 改了標籤，還沒重新對之前不會留著舊的
    let edit = rusqlite::Connection::open(l.file("library.db")).unwrap();
    edit.execute("UPDATE tracks SET title='別首' WHERE title='裏の歌'", []).unwrap();
    assert_eq!(themes(&l).len(), 3);
}

/// 查過維基百科，真的匯出裡配錯的那幾種：說明和關聯說的不同、一張兩用、說的是別的作品、`TV EDIT` 不是片尾、播完很久才出的。
#[test]
fn the_ways_it_went_wrong_stay_empty() {
    let shows: &[Show] = &[("海の家", 2010, 1, &[]), ("海の家 第2期", 2012, 1, &[]), ("川の家", 2010, 3, &[])];
    let one: &[(i64, i64)] = &[(1, 3003)];
    let songs: &[Single] = &[
        ("曲がり道", "甲", "2010-05-01", "アニメ「海の家」第1期エンディング・テーマの本作は、秋色のバラード", &["曲がり道", "別の歌"], one),
        ("青い空", "甲", "2010-05-01", "『海の家』のOP、EDテーマ・シングル。", &["青い空", "ひまわり"], &[(1, 3004)]),
        ("看板", "甲", "2010-05-01", "アニメ『海の家』最終回用エンディング曲「本当の歌」他を収録したシングル。", &["看板", "本当の歌"], &[(1, 3004)]),
        ("主役", "甲", "2010-05-01", "アニメ『海の家』のエンディングテーマ「主役」。ドラマ『よそ』の挿入歌「脇役」と、PSP用ゲーム『よそ』のOPテーマ「端役」を収録", &["主役", "脇役", "端役"], &[(1, 3004)]),
        ("短い歌", "甲", "2010-05-01", "", &["短い歌", "もう一つ", "短い歌 (TV EDIT)"], one),
        ("遅い歌", "甲", "2019-05-01", "", &["遅い歌"], &[(3, 3003)]),
        ("表紙", "甲", "2010-05-01", "アニメ『海の家』エンディングテーマ「表紙」と、TBS系『全力!よその番』のエンディングテーマ「裏表紙」を収録", &["表紙", "裏表紙", "見返し <FINAL FANTASY XIII 挿入歌>"], &[(1, 3004)]),
        ("二期の歌", "甲", "2012-05-01", "", &["二期の歌"], &[(2, 3003)]),
        ("ずっとの歌", "甲", "2010-05-01", "", &["ずっとの歌"], &[(1, 3005), (2, 3005)]),
    ];
    let l = singles_of(shows, songs, &[
        ("曲がり道", "甲", "曲がり道", 2010), ("青い空", "甲", "青い空", 2010), ("看板", "甲", "看板", 2010), ("本当の歌", "甲", "看板", 2010), ("主役", "甲", "主役", 2010), ("脇役", "甲", "主役", 2010), ("端役", "甲", "主役", 2010),
        ("短い歌", "甲", "短い歌", 2010), ("遅い歌", "甲", "遅い歌", 2019), ("表紙", "甲", "表紙", 2010), ("裏表紙", "甲", "表紙", 2010), ("見返し", "甲", "表紙", 2010), ("二期の歌", "甲", "二期の歌", 2012), ("ずっとの歌", "甲", "ずっとの歌", 2010),
        ("二期の歌", "甲", "甲 LIVE TOUR 2013", 2013), ("二期の歌", "甲 & 乙", "合唱", 2013), ("二期の歌 (2020)", "甲", "録り直し", 2020), ("二期の歌", "甲", "ラブライブ！の歌", 2013),
    ]);
    l.get();
    l.ext.match_songs().unwrap();
    assert_eq!(themes(&l), ["本当の歌→海の家 [1]", "主役→海の家 [1]", "短い歌→海の家 [0]", "表紙→海の家 [1]", "二期の歌→海の家 [0]", "ずっとの歌→海の家 [2]", "二期の歌→海の家 [0]"]);
    // 同一頁裡看得出是第幾季；好幾季都用的只寫系列
    let whole = |t: &str| {
        let id = l.db.read(|db| lib::ids(db, "SELECT album_id FROM tracks WHERE title=? ORDER BY id LIMIT 1", vec![t.to_string().into()])).unwrap()[0];
        l.ext.album_view(id).unwrap().unwrap()["songs"][0]["title"].as_str().unwrap().to_string()
    };
    assert_eq!((whole("短い歌"), whole("二期の歌"), whole("ずっとの歌")), ("海の家".into(), "海の家 第2期".into(), "海の家".into()));
}

/// 同一張單曲買了兩種版本、其中一種收起來的，作品裡只列一次。
#[test]
fn a_hidden_edition_is_not_listed_twice() {
    let l = singles(&[("Promise", "歌手乙", "Promise", 2010), ("Promise", "歌手乙", "Promise (初回限定盤)", 2010)]);
    l.get();
    l.ext.match_songs().unwrap();
    let count = || {
        let all = l.db.read(works::all).unwrap();
        let sea = all.iter().find(|w| w.key == "海の家").unwrap();
        (l.db.read(|db| works::tracks(db, sea)).unwrap().len(), l.db.read(|db| works::list(db, &[sea])).unwrap()[0]["n"].clone())
    };
    let ids = l.db.read(|db| lib::ids(db, "SELECT id FROM albums ORDER BY id", vec![])).unwrap();
    let mut db = lib::connect(&l.file("library.db")).unwrap();
    rondo_core::editions::change(&mut db, "split", &ids).unwrap();
    assert_eq!(count(), (2, json!(2)));
    rondo_core::editions::change(&mut db, "merge", &ids).unwrap();
    assert_eq!(count(), (1, json!(1)));
}

/// 配錯的可以單獨拿掉，也放得回來；使用者說不要配對的作品不列。
#[test]
fn a_wrong_one_can_be_taken_off() {
    let l = singles(&[("GO! GO! 星", "放課後の庭", "GO! GO! 星", 2022), ("Promise", "歌手乙", "Promise", 2010)]);
    l.get();
    l.ext.match_songs().unwrap();
    let id = l.db.read(|db| lib::ids(db, "SELECT id FROM tracks WHERE title='Promise'", vec![])).unwrap()[0];
    let album = l.db.read(|db| lib::ids(db, "SELECT album_id FROM tracks WHERE title='Promise'", vec![])).unwrap()[0];
    assert!(l.ext.set_song(id, "別的", false).is_err());
    l.ext.set_song(id, "海の家", false).unwrap();
    assert!(l.ext.match_songs().unwrap() && l.ext.work_view("海の家").unwrap().is_none());
    let v = l.ext.album_view(album).unwrap().unwrap();
    assert_eq!((&v["songs"], &v["taken"]), (&json!([]), &json!([{"id": id, "key": "海の家", "title": "海の家"}])));
    // 清掉再下載，拿掉的還是拿掉的
    l.ext.offline.clear().unwrap();
    assert!(l.ext.match_songs().unwrap() && themes(&l).is_empty() && !l.file("songs.db").exists());
    l.get();
    l.ext.match_songs().unwrap();
    assert_eq!(themes(&l), ["GO! GO! 星→星の庭 [0]"]);
    l.ext.set_song(id, "海の家", true).unwrap();
    l.ext.match_songs().unwrap();
    assert_eq!((themes(&l).len(), &l.ext.album_view(album).unwrap().unwrap()["songs"]), (2, &json!([{"id": id, "key": "海の家", "title": "海の家", "uses": [0]}])));
    l.ext.pick("work", "海の家", "none").unwrap_err(); // 不在專輯名稱裡的作品沒有得選
    Store::open(&l.file("library.db")).unwrap().put("work", "海の家", &Item { by: "user".into(), state: "off".into(), due: 9e9, ..Item::ok("", "user", Value::Null) }).unwrap();
    assert_eq!((&l.ext.album_view(album).unwrap().unwrap()["songs"], &l.ext.work_view("海の家").unwrap().unwrap()["songs"]), (&json!([]), &json!([])));
    let all = l.db.read(works::all).unwrap();
    assert_eq!(l.db.read(|db| works::list(db, &all.iter().collect::<Vec<_>>())).unwrap().len(), 1);
}

/// 0.9 下載過角色的：同一份再下載一次，只補歌曲，`cast.db` 一個位元都不動。壞掉、關掉 Bangumi 就沒有。
#[test]
fn an_older_download_only_gets_the_songs() {
    let l = singles(&[("Promise", "歌手乙", "Promise", 2010)]);
    l.get();
    std::fs::remove_file(l.file("songs.db")).unwrap();
    let (cast, n) = (std::fs::read(l.file("cast.db")).unwrap(), l.hub.pulls.load(Ordering::SeqCst));
    assert!(l.state()["songs"].is_null() && l.state()["works"] == 1104);
    // 途中取消的不換上去
    l.hub.slow.store(true, Ordering::SeqCst);
    assert!(l.ext.get_cast());
    while l.state()["done"].as_u64().unwrap_or(0) == 0 { std::thread::sleep(Duration::from_millis(2)); }
    l.ext.offline.halt();
    assert!(l.wait()["songs"].is_null() && !l.file("songs.new").exists());
    l.hub.slow.store(false, Ordering::SeqCst);
    let s = l.get();
    assert!(s["songs"].as_i64() > Some(0) && s["error"].is_null() && l.hub.pulls.load(Ordering::SeqCst) > n, "{s}");
    assert_eq!(std::fs::read(l.file("cast.db")).unwrap(), cast);
    let n = l.hub.pulls.load(Ordering::SeqCst);
    l.get();
    assert_eq!(l.hub.pulls.load(Ordering::SeqCst), n, "都有了就不再下載");
    l.ext.match_songs().unwrap();
    assert_eq!(themes(&l).len(), 1);
    std::fs::write(l.file("songs.db"), b"broken").unwrap();
    assert!(l.ext.songs_due());
    assert!(l.state()["songs"].is_null() && l.ext.match_songs().unwrap() && themes(&l).is_empty());
    l.get();
    l.ext.match_songs().unwrap();
    assert_eq!(themes(&l).len(), 1);
    l.ext.set_bangumi(false).unwrap();
    assert!(!l.file("songs.db").exists() && l.ext.match_songs().unwrap() && themes(&l).is_empty());
}

/// 關著的時候別的版本更正過，或還原了拿掉別首的備份：首數都沒變，下次開啟還是要重新對。
#[test]
fn a_change_made_elsewhere_is_noticed() {
    let l = singles(&[("Promis", "歌手乙", "Promise", 2010), ("裏の歌", "歌手甲", "表の歌", 2010), ("みんなの歌", "星野そら・海野・森", "みんなの歌", 2010)]);
    l.get();
    l.ext.match_songs().unwrap();
    assert!(!l.ext.songs_due() && themes(&l).len() == 2);
    // 0.9 更正了歌名
    let mut db = lib::connect(&l.file("library.db")).unwrap();
    db.execute("UPDATE files SET tags=replace(tags,'Promis\"','Promise\"')", []).unwrap();
    lib::rebuild(&mut db, &[]).unwrap();
    assert!(l.ext.songs_due());
    l.ext.match_songs().unwrap();
    assert!(!l.ext.songs_due() && themes(&l).len() == 3);
    // 拿掉的換成另一首
    let id = |t: &str| l.db.read(|db| lib::ids(db, "SELECT id FROM tracks WHERE title=?", vec![t.to_string().into()])).unwrap()[0];
    l.ext.set_song(id("裏の歌"), "海の家", false).unwrap();
    l.ext.match_songs().unwrap();
    let was: String = l.ext.store.with(|x| x.query_row("SELECT key FROM x_item WHERE kind='song'", [], |r| r.get(0))).unwrap();
    l.ext.store.with(|x| x.execute("UPDATE x_item SET key=? WHERE kind='song'", [was.replace("裏の歌", "みんなの歌").replace("歌手甲", "星野そら・海野・森")])).unwrap();
    assert!(l.ext.songs_due());
}

/// 拿掉之後才加進那一季的專輯：作品的鍵換了，拿掉的還是拿掉的，也放得回來。
#[test]
fn taken_off_stays_off_when_the_album_arrives() {
    let shows: &[Show] = &[("海の家", 2010, 1, &[]), ("海の家 第2期", 2012, 1, &[])];
    let l = singles_of(shows, &[("二期の歌", "甲", "2012-05-01", "", &["二期の歌"], &[(2, 3003)])], &[("二期の歌", "甲", "二期の歌", 2012), ("別の曲", "乙", "別の専輯", 2012)]);
    l.get();
    l.ext.match_songs().unwrap();
    let id = l.db.read(|db| lib::ids(db, "SELECT id FROM tracks WHERE title='二期の歌'", vec![])).unwrap()[0];
    l.ext.set_song(id, "海の家", false).unwrap();
    assert!(l.ext.match_songs().unwrap() && themes(&l).is_empty());
    let mut db = lib::connect(&l.file("library.db")).unwrap();
    db.execute("UPDATE files SET tags=replace(tags,'別の専輯','TVアニメ「海の家 第2期」サントラ')", []).unwrap();
    lib::rebuild(&mut db, &[]).unwrap();
    l.ext.match_songs().unwrap();
    assert!(themes(&l).is_empty(), "{:?}", themes(&l));
    l.ext.set_song(id, "海の家", true).unwrap();
    l.ext.match_songs().unwrap();
    assert_eq!(themes(&l), ["二期の歌→海の家 第2期 [0]"]);
}

/// 拿掉之後改了歌名、演出者或換了一份檔案，配錯的不會自己回來；換成別的歌的不跟。
#[test]
fn taken_off_stays_off_when_the_song_is_renamed() {
    let l = singles(&[("Promise", "歌手乙", "Promise", 2010), ("Promise", "歌手乙", "精選", 2012), ("表の歌", "歌手甲", "表の歌", 2010)]);
    let at = |i: usize| l.db.read(|db| lib::ids(db, "SELECT id FROM tracks WHERE path=?", vec![format!("/歌/{i}/1.flac").into()])).unwrap()[0];
    // 0.10 拿掉的沒有記是哪一首；開啟時照那時的歌名找出來
    l.ext.store.put("song", "promise|歌手乙|200", &Item { state: "off".into(), by: "user".into(), data: json!([["海の家", "海の家"]]), ..Default::default() }).unwrap();
    let db = || lib::connect(&l.file("library.db")).unwrap();
    rondo_core::upkeep::rekey(&db()).unwrap();
    l.get();
    l.ext.match_songs().unwrap();
    assert!(themes(&l).is_empty(), "{:?}", themes(&l));
    let tag = |i: usize, set: &str| {
        db().execute("UPDATE files SET tags=json_patch(tags,?) WHERE path=?", [set, &format!("/歌/{i}/1.flac")]).unwrap();
        lib::rebuild(&mut db(), &[]).unwrap();
        rondo_core::upkeep::rekey(&db()).unwrap();
        l.ext.match_songs().unwrap();
        themes(&l)
    };
    let none: [&str; 0] = [];
    assert_eq!(tag(0, r#"{"title":"Promise (Album ver.)"}"#), none, "歌名加了字");
    assert_eq!(tag(0, r#"{"artist":["歌手乙","合音丙"]}"#), none, "演出者多一位");
    assert_eq!(tag(0, r#"{"artist":["歌手乙"]}"#), none);
    assert_eq!(tag(0, r#"{"dur":201.6}"#), none, "換成長度不同的一份");
    assert_eq!(tag(1, r#"{"dur":199.0}"#), none, "另一張裡的同一首");
    let taken = l.ext.album_view(l.db.read(|db| lib::ids(db, "SELECT album_id FROM tracks WHERE id=?", vec![at(0).into()])).unwrap()[0]).unwrap().unwrap()["taken"].clone();
    assert_eq!(taken, json!([{"id": at(0), "key": "海の家", "title": "海の家"}]), "放得回來");
    l.ext.set_song(at(0), "海の家", true).unwrap();
    l.ext.match_songs().unwrap();
    assert_eq!(themes(&l), ["Promise (Album ver.)→海の家 [0]"]);
    // 歌名與長度都不同：是別的歌
    assert_eq!(tag(1, r#"{"title":"GO! GO! 星","artist":["放課後の庭"],"year":2022,"dur":90}"#).len(), 2);
}

/// 剛拿掉就改名，中間沒有掃描過也一樣。
#[test]
fn taken_off_is_remembered_at_once() {
    let l = singles(&[("Promise", "歌手乙", "Promise", 2010)]);
    l.get();
    l.ext.match_songs().unwrap();
    let id = l.db.read(|db| lib::ids(db, "SELECT id FROM tracks", vec![])).unwrap()[0];
    l.ext.set_song(id, "海の家", false).unwrap();
    let mut db = lib::connect(&l.file("library.db")).unwrap();
    let t = Instant::now();
    while !lib::kv_get(&db, "song_keys").is_some_and(|v| v[id.to_string()] == "promise|歌手乙|200") {
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", lib::kv_get(&db, "song_keys"));
        std::thread::sleep(Duration::from_millis(5));
    }
    db.execute("UPDATE files SET tags=json_patch(tags,'{\"title\":\"Promise (Album ver.)\"}')", []).unwrap();
    lib::rebuild(&mut db, &[]).unwrap();
    rondo_core::upkeep::rekey(&db).unwrap();
    l.ext.match_songs().unwrap();
    assert!(themes(&l).is_empty(), "{:?}", themes(&l));
}

/// 好幾季都用、只寫系列名稱時拿掉的，後來加進其中一季的專輯也還是拿掉的。
#[test]
fn taken_off_covers_every_season() {
    let shows: &[Show] = &[("海の家", 2010, 1, &[]), ("海の家 第2期", 2012, 1, &[])];
    let l = singles_of(shows, &[("ずっとの歌", "甲", "2010-05-01", "", &["ずっとの歌"], &[(1, 3005), (2, 3005)])], &[("ずっとの歌", "甲", "ずっとの歌", 2010), ("別の曲", "乙", "別の専輯", 2012)]);
    l.get();
    l.ext.match_songs().unwrap();
    let id = l.db.read(|db| lib::ids(db, "SELECT id FROM tracks WHERE title='ずっとの歌'", vec![])).unwrap()[0];
    l.ext.set_song(id, "海の家", false).unwrap();
    let mut db = lib::connect(&l.file("library.db")).unwrap();
    db.execute("UPDATE files SET tags=replace(tags,'別の専輯','TVアニメ「海の家 第2期」サントラ')", []).unwrap();
    lib::rebuild(&mut db, &[]).unwrap();
    l.ext.match_songs().unwrap();
    assert!(themes(&l).is_empty(), "{:?}", themes(&l));
}

/// 和別人合唱的不算，不管用哪個符號、是不是兩個值；客串與聲優的寫法照舊。
#[test]
fn a_duet_is_not_the_theme_however_it_is_written() {
    let who = ["歌手乙", "歌手乙 & 合音丙", "歌手乙×合音丙", "歌手乙、合音丙", "歌手乙/合音丙", "歌手乙 / 合音丙", "歌手乙, 合音丙", "歌手乙; 合音丙", "歌手乙 feat. 合音丙", "海野(CV:歌手乙)"];
    let l = singles(&who.map(|w| ("Promise", w, w, 2010)));
    l.get();
    l.ext.match_songs().unwrap();
    let hit = l.db.read(|db| Ok(songs::themes(db, "1", &[])?.into_iter().map(|t| db.query_row("SELECT title FROM albums WHERE id=?", [t.album], |r| r.get::<_, String>(0)).unwrap()).collect::<Vec<_>>())).unwrap();
    assert_eq!(hit, ["歌手乙", "歌手乙 feat. 合音丙", "海野(CV:歌手乙)"]);
}

/// 重製版和原版同名、在同一頁：不是這一頁說的那一部的歌，旁邊寫年份。
#[test]
fn a_remake_shows_the_year_of_the_other_theme() {
    let shows: &[Show] = &[("川の家", 1998, 1, &[]), ("川の家", 2024, 1, &[]), ("川の家 第2期", 2001, 1, &[])];
    let l = singles_of(shows, &[("旧い鍵", "甲", "1998-04-22", "", &["旧い鍵"], &[(1, 3003)]), ("新しい鍵", "乙", "2024-04-24", "", &["新しい鍵"], &[(2, 3004)]), ("続きの鍵", "丙", "2001-04-24", "", &["続きの鍵"], &[(3, 3004)])],
        &[("旧い鍵", "甲", "旧い鍵", 1998), ("新しい鍵", "乙", "新しい鍵", 2024), ("続きの鍵", "丙", "続きの鍵", 2001)]);
    l.get();
    l.ext.match_songs().unwrap();
    let v = l.ext.work_view("川の家").unwrap().unwrap();
    assert_eq!((&v["year"], v["songs"].as_array().unwrap().iter().map(|x| x["year"].clone()).collect::<Vec<_>>()), (&json!(1998), vec![Value::Null, json!(2024), Value::Null]), "{v}");
}

/// 同一部裡名字用的字相同、順序不同的兩個角色（恵理／理恵）是兩個人，不能當成姓名寫反。
#[test]
fn two_characters_with_the_same_letters_stay_apart() {
    let shows: &[Show] = &[("海の家", 2010, 1, &[("山野理恵", "脇役の声優", 0), ("山野恵理", "主役の声優", 0)])];
    let l = Lab::new(&[(&song("海の家"), 2010, "山野恵理")], shows);
    let anime = json!({"title": "海の家", "year": 2010, "format": "TV", "cast": [{"name": "山野恵理", "cv": ["主役の声優"]}]});
    Store::open(&l.file("library.db")).unwrap().put("anime", "海の家", &Item { due: 9e9, ..Item::ok("1", "auto", anime) }).unwrap();
    assert_eq!(l.cv("山野恵理"), ["主役の声優"]);
    l.get();
    assert_eq!(l.cv("山野恵理"), ["主役の声優"]);
}
