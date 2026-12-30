//! 多片套裝排成一張專輯：看得出是同一套的第幾片才排，版本照舊，使用者決定過的不動，隨時換得回來。資料是自製的。
#![allow(dead_code)]
mod common;
#[path = "common/server.rs"]
mod server;
use common::wav;
use rondo_core::sync::{self, Options};
use rondo_core::{browse, discs, edit, editions, index, library as lib, playlist as pl, tidy};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use unicode_normalization::UnicodeNormalization;

const BOX: &str = "TVアニメ/データカードダス『ホシカツ!』COMPLETE CD-BOX";

/// 一片，也就是一個資料夾。
#[derive(Clone, Debug)]
struct Cd {
    dir: String,
    album: String,
    /// 專輯演出者；空的不寫
    by: String,
    artist: String,
    disc: Option<i64>,
    /// 前幾首漏寫碟號
    lost: usize,
    code: Option<String>,
    mb: Option<String>,
    year: i64,
    rate: i64,
    songs: Vec<(String, f64)>,
}

/// 每一片幾首；第三片是很多短曲的那種。
const SIZE: [i64; 12] = [12, 14, 43, 10, 15, 11, 13, 16, 9, 12, 20, 8];
const ALL: i64 = 183;
const HAN: [&str; 12] = ["一", "二", "三", "四", "五", "六", "七", "八", "九", "十", "十一", "十二"];
const WORD: [&str; 12] = ["星", "夜", "朝", "海", "空", "森", "風", "花", "月", "雪", "虹", "光"];

/// 每一片的歌名都不同，拿掉數字也不同。
fn songs(n: i64) -> Vec<(String, f64)> {
    let kana: Vec<char> = ('あ'..='ん').collect();
    (0..SIZE[n as usize - 1]).map(|i| (format!("{}の歌{}", WORD[n as usize - 1], kana[i as usize]), 90.0 + ((n * 37 + i * 13) % 190) as f64)).collect()
}

fn code(n: i64) -> String {
    format!("LACA-{}", 39499 + n)
}

fn cd(n: i64) -> Cd {
    Cd { dir: format!("[{}] {}", code(n), BOX.replace('/', "／")), album: BOX.into(), by: "星空学園".into(), artist: "星空学園".into(), disc: None, lost: 0, code: None, mb: None, year: 2017, rate: 44100, songs: songs(n) }
}

fn roots(tmp: &tempfile::TempDir) -> Vec<String> {
    vec![lib::normpath(tmp.path().join("音樂").to_str().unwrap())]
}

fn library(all: &[Cd]) -> (tempfile::TempDir, Connection) {
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir_all(tmp.path().join("covers")).unwrap();
    let mut db = lib::connect(&tmp.path().join("library.db")).unwrap();
    let root = &roots(&tmp)[0];
    for x in all {
        for (n, (title, dur)) in x.songs.iter().enumerate() {
            let mut t = json!({"ok": true, "title": title, "artist": [x.artist], "track": n + 1, "disc": x.disc.filter(|_| n >= x.lost), "dur": dur, "bits": if x.rate > 48000 { 24 } else { 16 }, "rate": x.rate});
            for (k, v) in [("album", Some(&x.album)), ("catalog", x.code.as_ref()), ("mb_album", x.mb.as_ref())] {
                if let Some(v) = v.filter(|v| !v.is_empty()) {
                    t[k] = json!(v);
                }
            }
            // 沒寫年份的也沒寫廠牌
            if x.year > 0 {
                (t["year"], t["label"]) = (json!(x.year), json!("Lantis"));
            }
            if !x.by.is_empty() {
                t["albumartist"] = json!([x.by]);
            }
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", params![lib::normpath(&format!("{root}/{}/{:02} {title}.wav", x.dir, n + 1)), t.to_string()]).unwrap();
        }
    }
    index::rebuild(&mut db, &roots(&tmp)).unwrap();
    (tmp, db)
}

fn twelve(f: fn(i64) -> Cd) -> Vec<Cd> {
    (1..=12).map(f).collect()
}

fn tagged(n: i64) -> Cd {
    Cd { disc: Some(n), code: Some(code(n)), ..cd(n) }
}

fn albums(db: &Connection) -> Vec<Value> {
    browse::albums(db, &browse::facets(db).unwrap()).unwrap()
}

/// 清單上的專輯：名稱與首數。
fn list(db: &Connection) -> Vec<(String, i64)> {
    let mut v: Vec<_> = albums(db).iter().map(|a| (a["title"].as_str().unwrap().to_string(), a["n"].as_i64().unwrap())).collect();
    v.sort();
    v
}

fn ids(db: &Connection, sql: &str) -> Vec<i64> {
    lib::ids(db, sql, vec![]).unwrap()
}

/// 每一片各自的編號。
fn raw(db: &Connection) -> Vec<i64> {
    ids(db, "SELECT id FROM albums WHERE n>0 ORDER BY id")
}

/// 專輯頁的曲目：第幾片與歌名。
fn page(db: &Connection, id: i64) -> Vec<(i64, String)> {
    lib::album(db, id).unwrap().unwrap()["tracks"].as_array().unwrap().iter().map(|t| (t["disc"].as_i64().unwrap(), t["title"].as_str().unwrap().to_string())).collect()
}

fn whole() -> Vec<(i64, String)> {
    (1..=12).flat_map(|n| songs(n).into_iter().map(move |s| (n, s.0))).collect()
}

/// 專輯、版本與多片，以及使用者決定的。
fn dump(db: &Connection) -> Vec<Value> {
    ["SELECT * FROM albums ORDER BY id", "SELECT * FROM lb_same ORDER BY album_id", "SELECT * FROM lb_disc ORDER BY album_id", "SELECT * FROM lb_edition ORDER BY key", "SELECT * FROM lb_box ORDER BY key"].iter().flat_map(|q| lib::rows(db, q, vec![]).unwrap()).collect()
}

/// 同一套 12 片的各種標籤與資料夾寫法。0.8.0 前面的都是 12 張專輯；自己按了「合併版本」才會變成 12 個分頁，程式不會自動歸成版本。
type Way = (&'static str, fn(i64) -> Cd);
const WAYS: &[Way] = &[
    ("資料夾是品番，有碟號標籤", |n| Cd { disc: Some(n), ..cd(n) }),
    ("第一片沒寫碟號", |n| Cd { disc: Some(n).filter(|n| *n > 1), ..cd(n) }),
    ("資料夾結尾寫 CD1", |n| Cd { dir: format!("套裝 CD{n}"), ..cd(n) }),
    ("資料夾寫 CD1，標籤也有碟號", |n| Cd { dir: format!("套裝 CD{n}"), disc: Some(n), ..cd(n) }),
    ("資料夾寫 [Disc 1]，前後有品番與格式", |n| Cd { dir: format!("[{}] 套裝 [Disc {n}] [WAV 16-44]", code(n)), ..cd(n) }),
    ("專輯名稱寫 Disc 1", |n| Cd { dir: format!("甲{}", code(n)), album: format!("{BOX} [Disc {n}]"), ..cd(n) }),
    ("專輯名稱寫 Disc 1，第三片後面還有字", |n| Cd { dir: format!("甲{}", code(n)), album: format!("{BOX} Disc {n}{}", if n == 3 { " 特典CD" } else { "" }), ..cd(n) }),
    ("資料夾只有品番，沒有括號", |n| Cd { dir: format!("套裝/{}", code(n)), ..cd(n) }),
    ("資料夾只有數字", |n| Cd { dir: format!("套裝/{n:02}"), ..cd(n) }),
    ("品番只寫在資料夾", cd),
    ("資料夾寫 CD1，沒有空格", |n| Cd { dir: format!("{}CD{n}", BOX.replace('/', "／")), ..cd(n) }),
    ("資料夾寫 光碟1", |n| Cd { dir: format!("套裝 光碟{n}"), ..cd(n) }),
    ("資料夾寫 第一片", |n| Cd { dir: format!("套裝 第{}片", HAN[n as usize - 1]), ..cd(n) }),
    ("專輯名稱寫 一枚目", |n| Cd { dir: format!("甲{}", code(n)), album: format!("{BOX} {}枚目", HAN[n as usize - 1]), ..cd(n) }),
    ("每一片有自己的名字，寫的是第幾部", |n| Cd { dir: format!("套裝 CD{n} 第{}部", HAN[n as usize - 1]), album: format!("{BOX} Disc {n} 第{n}章"), ..cd(n) }),
    ("每一片都寫整串品番", |n| Cd { disc: Some(n), code: Some((1..=12).map(code).collect::<Vec<_>>().join(", ")), ..cd(n) }),
    ("MusicBrainz 編號相同，放在不同地方", |n| Cd { dir: format!("{n}/雜"), disc: Some(n), mb: Some("0a1b2c3d-0000-4000-8000-000000000001".into()), ..cd(n) }),
    ("沒寫專輯演出者，每片唱的人不同", |n| Cd { by: String::new(), artist: format!("{}子", WORD[n as usize - 1]), disc: Some(n), ..cd(n) }),
    ("沒有專輯標籤，名稱就是資料夾", |n| Cd { dir: format!("[{}] 套裝 CD{n}", code(n)), album: String::new(), by: String::new(), year: 0, ..cd(n) }),
    // 本來就是一張的
    ("同一個資料夾，有碟號標籤", |n| Cd { dir: "同一個".into(), disc: Some(n), ..cd(n) }),
    ("上層資料夾裡的 Disc 1、Disc 2", |n| Cd { dir: format!("套裝/Disc {n}"), ..cd(n) }),
];

#[test]
fn a_set_is_one_album_from_the_first_disc_to_the_last() {
    for (what, f) in WAYS {
        let (t, mut db) = library(&twelve(*f));
        let one = list(&db);
        assert!(one.len() == 1 && one[0].1 == ALL && (one[0].0 == BOX || one[0].0.ends_with("套裝")), "{what}：{one:?}");
        let dur: f64 = (1..=12).flat_map(songs).map(|s| s.1).sum();
        // 從哪一片進去都是整套，順序就是播放的順序；編號是第一片的
        let first = albums(&db)[0]["id"].clone();
        for id in raw(&db) {
            let a = lib::album(&db, id).unwrap().unwrap();
            assert_eq!((page(&db, id), &a["title"], &a["id"], a["n"].as_i64(), a["dur"].as_f64()), (whole(), &json!(one[0].0), &first, Some(ALL), Some(dur)), "{what}");
            let order: Vec<i64> = a["tracks"].as_array().unwrap().iter().map(|t| t["id"].as_i64().unwrap()).collect();
            assert_eq!(lib::album_ids(&db, id).unwrap(), order, "{what}");
        }
        assert_eq!(db.query_row("SELECT title FROM tracks WHERE album_id=? AND no=1 ORDER BY disc LIMIT 1", [first.as_i64()], |r| r.get::<_, String>(0)).unwrap(), "星の歌あ", "{what}");
        let was = dump(&db);
        index::rebuild(&mut db, &roots(&t)).unwrap();
        assert_eq!(dump(&db), was, "{what}");
        // 有幾片暫時不見，其他的還是同一張；回來之後和原本一樣
        let all: Vec<String> = lib::rows(&db, "SELECT tags,path FROM files", vec![]).unwrap().iter().map(|r| r["path"].as_str().unwrap().to_string()).filter(|p| p.contains("の歌") && ["夜", "風"].iter().any(|w| p.contains(&format!("{w}の歌")))).collect();
        db.execute_batch("CREATE TEMP TABLE away AS SELECT * FROM files WHERE 0").unwrap();
        for p in &all {
            db.execute("INSERT INTO away SELECT * FROM files WHERE path=?", [p]).unwrap();
            db.execute("DELETE FROM files WHERE path=?", [p]).unwrap();
        }
        index::rebuild(&mut db, &roots(&t)).unwrap();
        assert_eq!(list(&db).iter().map(|a| a.1).collect::<Vec<_>>(), [ALL - 14 - 13], "{what}：少了兩片");
        db.execute_batch("INSERT INTO files SELECT * FROM away; DROP TABLE away;").unwrap();
        index::rebuild(&mut db, &roots(&t)).unwrap();
        assert_eq!(dump(&db), was, "{what}：回來了");
        // 只是顯示：使用者的資料一筆都沒有多
        assert!(["lb_edit", "lb_edition", "lb_box"].iter().all(|t| ids(&db, &format!("SELECT COUNT(*) FROM {t}")) == [0]), "{what}");
    }
}

/// 每一片自己的名字接在後面；整套都一樣的字不是名字。
#[test]
fn discs_keep_their_own_names() {
    let names = |all: &[Cd]| -> Vec<Value> {
        let (_t, db) = library(all);
        assert_eq!(list(&db).len(), 1);
        editions::view(&db, raw(&db)[0]).unwrap().unwrap()["discs"].as_array().unwrap().iter().map(|d| d["name"].clone()).collect()
    };
    let three = |f: &dyn Fn(i64) -> Cd| (1..=3).map(f).collect::<Vec<_>>();
    let last = [Value::Null, Value::Null, json!("特典CD")];
    assert_eq!(names(&three(&|n| Cd { album: format!("{BOX} Disc {n}{}", if n == 3 { " 特典CD" } else { "" }), ..cd(n) })), last);
    assert_eq!(names(&three(&|n| Cd { dir: format!("套裝 [CD{n}{}] [WAV]", if n == 3 { " 特典CD" } else { "" }), ..cd(n) })), last);
    assert_eq!(names(&three(&|n| Cd { dir: format!("套裝/{}", if n == 3 { "特典CD".into() } else { format!("CD{n}") }), disc: Some(n), ..cd(n) })), last);
    assert_eq!(names(&three(&|n| Cd { dir: format!("套裝/Disc {n}{}", if n == 3 { " 特典CD" } else { "" }), ..cd(n) })), last);
    let none: [fn(i64) -> Cd; 8] = [|n| Cd { dir: format!("[{}] 套裝 特典CD付 [Disc {n}] [FLAC]", code(n)), ..cd(n) }, |n| Cd { dir: format!("套裝 特典CD/CD{n}"), ..cd(n) }, tagged,
        // 只是第幾片的各種寫法，不是名字
        |n| Cd { album: format!("海 CD {n}/3"), ..cd(n) }, |n| Cd { album: format!("海 ディスク{n}"), ..cd(n) }, |n| Cd { album: format!("海 {n}枚目"), ..cd(n) }, |n| Cd { album: format!("海 ＣＤ{n}"), ..cd(n) }, |n| Cd { album: format!("海 ～Disc {n}～"), ..cd(n) }];
    for f in none {
        assert_eq!(names(&three(&f)), [Value::Null, Value::Null, Value::Null], "{}", f(1).album);
    }
    let long = "オリジナル・サウンドトラック 第一部「星降る夜の物語」 -Extended Edition- ＋ボーナス・トラック";
    assert_eq!(names(&three(&|n| Cd { album: format!("海 Disc {n} {long}{n}"), ..cd(n) }))[1], json!(format!("{long}2").nfkc().collect::<String>()), "很長的名字也看得到");
}

/// 每一片的歌與名字：第幾片、那一片的歌是哪一片的、名字。名字用同一個字開頭，配錯片一看就知道。
fn whose(db: &Connection, id: i64) -> Vec<(i64, String, Option<String>)> {
    let named = editions::view(db, id).unwrap().unwrap()["discs"].as_array().unwrap().iter().map(|d| (d["no"].as_i64().unwrap(), d["name"].as_str().map(str::to_string))).collect::<std::collections::BTreeMap<_, _>>();
    let mut songs: std::collections::BTreeMap<i64, BTreeSet<String>> = Default::default();
    page(db, id).into_iter().for_each(|(no, t)| { songs.entry(no).or_default().insert(t.split("の歌").next().unwrap().to_string()); });
    songs.into_iter().map(|(no, w)| (no, w.into_iter().collect::<Vec<_>>().join("+"), named.get(&no).cloned().flatten())).collect()
}

/// 二十片，每片三首；`word(n)` 是第 n 片的字。
fn word(n: i64) -> String {
    char::from_u32('ア' as u32 + n as u32 * 2).unwrap().to_string()
}

fn part(n: i64, dir: String, album: String, disc: Option<i64>) -> Cd {
    Cd { dir, album, disc, songs: ["甲", "乙", "丙"].iter().enumerate().map(|(i, k)| (format!("{}の歌{k}", word(n)), 100.0 + (n * 17 + i as i64 * 5) as f64)).collect(), ..cd(1) }
}

/// 片名一定跟著那一片的歌：標籤、資料夾、專輯名稱各種寫法，自動排的、自己排的、合成一張的、放在同一個資料夾的、整軌加 CUE 的。
#[test]
fn a_name_stays_with_its_songs() {
    type Way = (&'static str, fn(i64) -> Cd);
    let ways: [Way; 9] = [
        ("碟號與專輯標籤，各一個資料夾", |n| part(n, format!("箱/{}", word(n)), format!("箱庭 Disc {n} {}篇", word(n)), Some(n))),
        ("只有專輯標籤", |n| part(n, format!("箱/{}", word(n)), format!("箱庭 Disc {n} {}篇", word(n)), None)),
        ("子資料夾 Disc n 開頭", |n| part(n, format!("箱/Disc {n} {}篇", word(n)), "箱庭".into(), Some(n))),
        ("子資料夾 Disc n 開頭，沒有碟號", |n| part(n, format!("箱/Disc {n} {}篇", word(n)), "箱庭".into(), None)),
        ("資料夾是專輯名稱加 Disc n", |n| part(n, format!("箱庭 [Disc {n} {}篇]", word(n)), "箱庭".into(), Some(n))),
        ("全在同一個資料夾，專輯標籤各片不同", |n| part(n, "箱".into(), format!("箱庭 Disc {n} {}篇", word(n)), Some(n))),
        ("資料夾與專輯標籤都寫", |n| part(n, format!("箱/Disc {n} {}篇", word(n)), format!("箱庭 Disc {n} {}篇", word(n)), Some(n))),
        ("碟號標籤反了，資料夾與專輯標籤沒反", |n| part(n, format!("箱/{}", word(n)), format!("箱庭 Disc {n} {}篇", word(n)), Some(21 - n))),
        ("子資料夾沒反，碟號標籤反了", |n| part(n, format!("箱/Disc {n} {}篇", word(n)), "箱庭".into(), Some(21 - n))),
    ];
    // 每一片的歌與名字是同一個字；回傳有名字的片數
    let check = |db: &Connection, what: &str| {
        let all: Vec<_> = albums(db).iter().flat_map(|a| whose(db, a["id"].as_i64().unwrap())).filter_map(|(no, songs, name)| Some((no, songs, name?))).collect();
        all.iter().for_each(|(no, songs, name)| assert_eq!(*name, format!("{songs}篇"), "{what}：第 {no} 片"));
        all.len()
    };
    for ((what, f), cue) in ways.into_iter().flat_map(|w| [(w, false), (w, true)]) {
        // 掃描的先後和片號相反
        let all: Vec<Cd> = (1..=20).rev().map(f).collect();
        let (t, mut db) = library(&all);
        if cue && all[0].dir != all[1].dir {
            let files: Vec<(i64, String)> = db.prepare("SELECT id,path FROM files").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap();
            for (id, path) in files {
                let (dir, name) = path.rsplit_once(std::path::MAIN_SEPARATOR).unwrap();
                db.execute("UPDATE files SET path=? WHERE id=?", params![rondo_core::cue::part(&format!("{dir}{}CDImage.wav", std::path::MAIN_SEPARATOR), name[..2].parse().unwrap()), id]).unwrap();
            }
            index::rebuild(&mut db, &roots(&t)).unwrap();
        }
        // 碟號標籤和專輯標籤說的不同的不自動排
        assert_eq!(check(&db, what), if list(&db).len() == 1 { 20 } else { 0 }, "{what}");
        if raw(&db).len() < 2 {
            continue;
        }
        db.execute_batch("INSERT OR REPLACE INTO lb_edition(key,grp) SELECT key,'100.000-1' FROM albums WHERE n>0").unwrap();
        index::rebuild(&mut db, &roots(&t)).unwrap();
        let main = albums(&db)[0]["id"].as_i64().unwrap();
        let back = editions::change(&mut db, "box", &[main]).unwrap();
        assert_eq!(check(&db, &format!("{what}，改成多片")), 20, "{what}");
        editions::undo(&mut db, &back).unwrap();
        let all = raw(&db);
        let hit = tidy::join(&mut db, &all).unwrap();
        index::update(&mut db, &roots(&t), &Default::default(), &hit).unwrap();
        // 整張的名稱就是其中一片的時候，那一片不重複寫
        assert!(check(&db, &format!("{what}，合成一張")) >= 19, "{what}");
    }
}

/// 混進一首別片的歌，或好幾片共用同一段文字時，名字不能給別片；寫的號碼和顯示的不同時，名字還是跟著歌。
#[test]
fn a_name_is_not_borrowed_from_another_disc() {
    let named = |db: &Connection| whose(db, raw(db)[0]).into_iter().map(|x| x.2.unwrap_or_default()).collect::<Vec<_>>().join(",");
    let sub = |n: i64| part(n, format!("箱/Disc {n} {}篇", word(n)), "箱庭".into(), None);
    // 第二片有一首自己改到第一片，而且最早掃描到：第一片的名字看大多數的歌
    let (t, mut db) = library(&[sub(2), sub(1), sub(3)]);
    let first = ids(&db, "SELECT MIN(id) FROM tracks");
    let hit = edit::set(&mut db, "track", &first, json!({"disc": 1}).as_object().unwrap()).unwrap();
    index::update(&mut db, &roots(&t), &Default::default(), &hit).unwrap();
    assert_eq!((page(&db, raw(&db)[0]).iter().filter(|t| t.0 == 1).count(), named(&db)), (4, format!("{}篇,{}篇,{}篇", word(1), word(2), word(3))));
    // 整片改了號碼的，名字跟著歌過去
    let two = ids(&db, "SELECT id FROM tracks WHERE disc=2 OR id=(SELECT MIN(id) FROM tracks)");
    let hit = edit::set(&mut db, "track", &two, json!({"disc": 9}).as_object().unwrap()).unwrap();
    index::update(&mut db, &roots(&t), &Default::default(), &hit).unwrap();
    assert_eq!(whose(&db, raw(&db)[0]).last().unwrap(), &(9, word(2), Some(format!("{}篇", word(2)))));
    // 兩片的專輯標籤都寫成第一片的，和第三片合成一張
    let (t, mut db) = library(&[part(1, "甲".into(), "箱庭 Disc 1 朝篇".into(), Some(1)), part(2, "甲".into(), "箱庭 Disc 1 朝篇".into(), Some(2)), part(3, "乙".into(), "箱庭 Disc 3 夜篇".into(), Some(3))]);
    let all = raw(&db);
    let mut hit = tidy::join(&mut db, &all).unwrap();
    hit.extend(edit::set(&mut db, "album", &all[..1], json!({"title": "箱庭"}).as_object().unwrap()).unwrap());
    index::update(&mut db, &roots(&t), &Default::default(), &hit).unwrap();
    assert_eq!(named(&db), "朝篇,,夜篇");
}

/// 演出者、年份與廠牌：和全部放在同一個資料夾的結果相同，自己排的也是。人物頁列在「專輯」還是「參與」也一樣。
#[test]
fn a_set_says_the_same_as_one_folder() {
    let see = |db: &Connection| {
        let a = albums(db)[0].clone();
        let (page, name) = (lib::album(db, a["id"].as_i64().unwrap()).unwrap().unwrap(), |v: &Value| v.as_array().unwrap().iter().map(|p| p["name"].as_str().unwrap().to_string()).collect::<Vec<_>>());
        assert_eq!((&a["artist"], &a["year"], name(&a["who"])), (&page["artist"], &page["year"], name(&page["artists"])));
        let people: Vec<_> = lib::rows(db, "SELECT id,name FROM people WHERE n>0 ORDER BY name", vec![]).unwrap().iter().map(|p| {
            let v = lib::person(db, p["id"].as_i64().unwrap()).unwrap().unwrap();
            (p["name"].as_str().unwrap().to_string(), v["albums"].as_array().unwrap().len(), v["appears"].as_array().unwrap().len())
        }).collect();
        (a["artist"].as_str().unwrap().to_string(), name(&a["who"]), people, page["year"].clone(), page["label"].clone())
    };
    // 每一片的專輯演出者、唱的人，以及整套算誰的
    let cases: Vec<(&[(&str, &str)], &str)> = vec![
        (&[("", "夜子"), ("", "朝子"), ("", "海子"), ("", "空子")], "Various Artists"),
        (&[("", "海子"), ("", "別人"), ("", "海子"), ("", "海子")], "海子"),
        (&[("", "別人"), ("", "海子"), ("", "海子"), ("", "海子")], "海子"),
        (&[("水瀬", "水瀬"), ("", "水瀬、小川、林")], "水瀬"),
        (&[("", "水瀬、小川、林"), ("水瀬", "水瀬")], "水瀬"),
        (&[("甲", "甲"), ("乙", "乙"), ("乙", "丙")], "乙"),
        (&[("Various Artists", "甲"), ("Various Artists", "乙")], "Various Artists"),
    ];
    for (discs, want) in cases {
        let of = |dir: &dyn Fn(i64) -> String| (1..).zip(discs).map(|(n, (by, artist))| Cd { dir: dir(n), album: "海へ".into(), by: (*by).into(), artist: (*artist).into(), disc: Some(n), year: if n == 1 { 0 } else { 2017 }, ..cd(n) }).collect::<Vec<_>>();
        let (_t, one) = library(&of(&|_| "海へ".into()));
        let (_u, mut db, main) = merged(&of(&|n| format!("海へ CD{n}")));
        editions::change(&mut db, "box", &[main]).unwrap();
        assert_eq!((list(&db).len(), see(&db)), (1, see(&one)), "{discs:?}");
        assert_eq!((see(&db).0, see(&db).3), (want.to_string(), json!(2017)), "{discs:?}");
    }
}

fn song(titles: &[&str]) -> Vec<(String, f64)> {
    titles.iter().enumerate().map(|(i, t)| (t.to_string(), 200.0 + i as f64 * 11.0)).collect()
}

/// 看不出是同一套的，或其實是別的東西：和以前一樣各是一張。
#[test]
fn anything_unclear_stays_as_it_was() {
    let two = |f: &dyn Fn(usize, i64) -> Cd| vec![f(0, 1), f(1, 2)];
    let cases: Vec<(&str, Vec<Cd>)> = vec![
        ("什麼都沒寫", twelve(|n| Cd { dir: format!("套裝 {}", WORD[n as usize - 1]), ..cd(n) })),
        ("同名、演出者不同", two(&|i, n| Cd { by: ["甲", "乙"][i].into(), disc: Some(n), ..cd(n) })),
        ("同名、演出者不同，沒寫專輯演出者", two(&|i, n| Cd { dir: format!("{} - BEST", ["甲", "乙"][i]), album: "BEST".into(), by: String::new(), artist: ["甲", "乙"][i].into(), disc: Some(n), ..cd(n) })),
        ("分開賣的廣播劇，CD 後面是集數", two(&|_, n| Cd { dir: format!("海 ドラマCD {n}"), album: format!("海 ドラマCD {n}"), code: Some(code(n)), ..cd(n) })),
        ("集數寫在資料夾", two(&|_, n| Cd { dir: format!("海 Vol.{n}"), disc: Some(n), ..cd(n) })),
        ("年份不同", two(&|_, n| Cd { dir: format!("海 CD{n}"), year: 2014 + n, ..cd(n) })),
        ("品番差很遠", two(&|_, n| Cd { dir: format!("海 CD{n}"), code: Some(format!("LACA-{}", 15000 + n * 200)), ..cd(n) })),
        ("沒有放在一起", two(&|_, n| Cd { dir: format!("{n}/海/海"), disc: Some(n), ..cd(n) })),
        ("同一片有兩份", vec![Cd { dir: "海 (CD1)".into(), ..cd(1) }, Cd { dir: "海 [CD1]".into(), ..cd(3) }, Cd { dir: "海 CD2".into(), ..cd(2) }]),
        ("資料夾和標籤說的不同", two(&|_, n| Cd { dir: format!("海 CD{n}"), disc: Some(4 - n), ..cd(n) })),
        ("品番相連，有一首歌相同", two(&|i, n| Cd { dir: format!("海 {}", WORD[i]), code: Some(code(n)), songs: song([&["甲", "乙", "丙"], &["丁", "戊", "丙"]][i]), ..cd(n) })),
        ("品番相連，只差在第幾話", two(&|i, n| Cd { dir: format!("海 {}", WORD[i]), code: Some(code(n)), songs: song([&["第1話"], &["第2話"]][i]), ..cd(n) })),
        ("品番相連，歌名的寫法不同、長度一路相同", two(&|i, n| Cd { dir: format!("海 {}", WORD[i]), code: Some(code(n)), songs: song([&["海へ", "空へ", "星へ"], &["Umi e", "Sora e", "Hoshi e"]][i]), ..cd(n) })),
        ("品番沒有相連", two(&|i, n| Cd { dir: format!("海 {}", WORD[i]), code: Some(code(n * 3)), ..cd(n) })),
        ("只有第二片", vec![Cd { disc: Some(2), ..cd(2) }]),
        ("名稱不同", two(&|i, n| Cd { dir: format!("歌集 CD{n}"), album: ["春の歌集", "秋の歌集"][i].into(), ..cd(n) })),
        // 只有品番相連的：常常是分開賣的
        ("沒寫專輯演出者，各是一個人", two(&|i, n| Cd { by: String::new(), artist: ["甲", "乙"][i].into(), ..cd(n) })),
        ("沒寫專輯演出者，同一個人", two(&|_, n| Cd { by: String::new(), ..cd(n) })),
        ("兩部作品", two(&|i, n| Cd { dir: format!("[{}] 作品{} OST", code(n), ["A", "B"][i]), album: "Original Soundtrack".into(), ..cd(n) })),
        ("兩季", two(&|i, n| Cd { dir: format!("[{}] 花 第{}季", code(n), ["一", "二"][i]), ..cd(n) })),
        ("兩種盤，歌完全不同", two(&|i, n| Cd { dir: format!("[{}] 海 {}盤", code(n), ["A", "B"][i]), ..cd(n) })),
        ("兩天", two(&|i, n| Cd { dir: format!("[{}] LIVE Day{}", code(n), i + 1), ..cd(n) })),
        ("每一卷 BD 附的", (1..=4).map(|n| Cd { dir: format!("[{}] 星 BD{n} 特典CD", code(n)), ..cd(n) }).collect()),
        ("只有品番標籤，資料夾名稱不同", two(&|_, n| Cd { dir: format!("套裝 {}", WORD[n as usize]), code: Some(code(n)), ..cd(n) })),
        ("兩種盤，各有一成以上相同", two(&|i, n| Cd { code: Some(code(n)), songs: [["主打", "甲一", "甲二", "甲三", "甲四"], ["主打", "乙一", "乙二", "乙三", "乙四"]][i].iter().enumerate().map(|(k, t)| (t.to_string(), 200.0 + (k * (7 + i * 20)) as f64)).collect(), ..cd(n) })),
        // CD2 是光碟的規格
        ("Blu-spec CD2", vec![Cd { dir: "海 (single)".into(), disc: Some(1), ..cd(1) }, Cd { dir: "海 [Blu-spec CD2]".into(), disc: Some(1), ..cd(2) }]),
        ("SHM-CD 2", vec![Cd { dir: "海 (single)".into(), ..cd(1) }, Cd { dir: "海 [SHM-CD 2]".into(), ..cd(2) }]),
        ("HQ-CD2", vec![Cd { dir: "海 (single)".into(), ..cd(1) }, Cd { dir: "海 [HQ-CD2]".into(), ..cd(2) }]),
        // CD 後面是第幾集
        ("Special CD", two(&|_, n| Cd { dir: format!("海 Special CD {n}"), album: format!("海 Special CD {n}"), ..cd(n) })),
        ("朗読CD，沒有空格", two(&|_, n| Cd { dir: format!("海 朗読CD{n}"), album: format!("海 朗読CD{n}"), ..cd(n) })),
        ("朗読CD，專輯標籤沒寫", two(&|_, n| Cd { dir: format!("海朗読CD{n}"), album: "海朗読".into(), ..cd(n) })),
        ("ラジオCD，專輯標籤沒寫", two(&|_, n| Cd { dir: format!("海ラジオCD{n}"), album: "海ラジオ".into(), ..cd(n) })),
        // 第幾張專輯，不是第幾片
        ("第一張精選輯", two(&|i, n| Cd { dir: format!("甲{n}"), album: format!("我的第{}張精選輯", HAN[i]), ..cd(n) })),
        ("第二張國語專輯", two(&|i, n| Cd { dir: format!("甲{n}"), album: format!("甲 第{}張國語專輯", HAN[i]), ..cd(n) })),
        ("一枚目アルバム", two(&|i, n| Cd { dir: format!("甲{n}"), album: format!("甲の{}枚目アルバム", HAN[i]), ..cd(n) })),
        ("第1枚アルバム，寫在資料夾", two(&|_, n| Cd { dir: format!("海 第{n}枚アルバム"), album: "海".into(), ..cd(n) })),
        ("第一片天空", two(&|i, n| Cd { dir: format!("甲{n}"), album: format!("海的第{}片天空", HAN[i]), ..cd(n) })),
        // 沒寫是誰的，資料夾又是不同的東西
        ("兩部作品的原聲帶，都沒寫演出者", two(&|i, n| Cd { dir: format!("作品{} サントラ", ["A", "B"][i]), album: "サウンドトラック".into(), by: String::new(), artist: String::new(), disc: Some(n), ..cd(n) })),
        ("兩季，有寫碟號", two(&|i, n| Cd { dir: format!("花 第{}季", ["一", "二"][i]), disc: Some(n), ..cd(n) })),
        ("MusicBrainz 說是兩次發行", two(&|i, n| Cd { dir: format!("海 (CD{n})"), mb: Some(format!("0a1b2c3d-0000-4000-8000-00000000000{i}")), ..cd(n) })),
    ];
    for (what, all) in cases {
        let (_t, db) = library(&all);
        assert_eq!((list(&db).len(), ids(&db, "SELECT album_id FROM lb_disc").len()), (all.len(), 0), "{what}：{:?}", list(&db));
    }
}

/// 同一層還放著別的同名專輯，或只有幾片寫了 MusicBrainz 編號：該排的照排，不相干的不碰。
#[test]
fn sets_among_other_albums() {
    let two = |f: &dyn Fn(i64) -> Cd| (1..=2).map(f).collect::<Vec<_>>();
    let id = |n: u8| Some(format!("0a1b2c3d-0000-4000-8000-00000000000{n}"));
    let another = Cd { dir: "丁".into(), by: "別人".into(), artist: "別人".into(), ..cd(4) };
    let cases: Vec<(&str, Vec<Cd>, Vec<i64>)> = vec![
        // 資料夾名稱沒有關係，只有碟號標籤；旁邊有別人的同名專輯
        ("別人的同名專輯", [two(&|n| Cd { dir: ["乙", "丙"][n as usize - 1].into(), disc: Some(n), ..cd(n) }), vec![another.clone()]].concat(), vec![10, 26]),
        ("只有品番，旁邊有別人的", [two(&cd), vec![another.clone()]].concat(), vec![10, 26]),
        ("別人的兩片套裝", [two(&|n| Cd { dir: format!("甲 CD{n}"), ..cd(n) }), two(&|n| Cd { dir: format!("乙 CD{n}"), by: "別人".into(), artist: "別人".into(), ..cd(n + 3) })].concat(), vec![25, 26]),
        ("一片沒寫 MusicBrainz 編號", (1..=3).map(|n| Cd { disc: Some(n), mb: id(1).filter(|_| n < 3), ..cd(n) }).collect(), vec![69]),
        ("編號相同，年份與集數寫得不一樣", two(&|n| Cd { dir: format!("{n}/Vol.{n}"), disc: Some(n), year: 2015 + n, mb: id(1), ..cd(n) }), vec![26]),
        ("兩次發行放在一起", [two(&|n| Cd { dir: format!("舊 CD{n}"), mb: id(1), ..cd(n) }), two(&|n| Cd { dir: format!("新 CD{n}"), mb: id(2), rate: 96000, ..cd(n) })].concat(), vec![26]),
        // 資料夾只有數字、每片唱的人不同
        ("數字資料夾，每片不同人", (1..=3).map(|n| Cd { dir: format!("套裝/{n}"), by: String::new(), artist: format!("{}子", WORD[n as usize]), ..cd(n) }).collect(), vec![69]),
    ];
    for (what, all, want) in cases {
        let (_t, db) = library(&all);
        assert_eq!(list(&db).iter().map(|a| a.1).collect::<Vec<_>>(), want, "{what}");
    }
}

/// CD 版與高解析版都分片放、一片一片成對的：有一邊排不成，或有一片是使用者決定過的，兩邊都照 0.8.0 的樣子。
#[test]
fn pairs_of_editions_are_not_torn_apart() {
    let rip = |n: i64| Cd { dir: format!("CD 版/海へ CD{n}"), album: "海へ".into(), disc: Some(n), ..cd(n) };
    let mora = |n: i64| Cd { dir: format!("mora/海へ CD{n}"), rate: 96000, ..rip(n) };
    let all = |f: &dyn Fn(i64) -> Cd, n: i64| (1..=n).map(rip).chain((1..=n).map(f)).collect::<Vec<_>>();
    let both = |db: &Connection| (list(db), lib::rows(db, "SELECT * FROM lb_same ORDER BY album_id", vec![]).unwrap(), ids(db, "SELECT album_id FROM lb_disc"));
    // 高解析版那邊看不出是同一套
    let cases: Vec<(&str, Vec<Cd>)> = vec![
        ("資料夾是 ①②③、沒寫碟號", all(&|n| Cd { dir: format!("mora/海へ {}", ["①", "②", "③"][n as usize - 1]), disc: None, ..mora(n) }, 3)),
        ("資料夾是別的字", all(&|n| Cd { dir: ["mora/海へ", "mora/海へ 特典"][n as usize - 1].into(), disc: None, ..mora(n) }, 2)),
        ("和 CD 版放在一起", (1..=2).map(|n| Cd { dir: format!("海へ CD{n}"), ..rip(n) }).chain((1..=2).map(|n| Cd { dir: ["海へ [24bit]", "海へ 特典 [24bit]"][n as usize - 1].into(), disc: None, ..mora(n) })).collect()),
        ("第二片的年份不同", all(&|n| Cd { year: 2016 + n, ..mora(n) }, 2)),
        ("三片裡只排得成兩片", all(&|n| Cd { by: if n == 3 { String::new() } else { mora(n).by }, dir: if n == 3 { "mora/丙/丁".into() } else { mora(n).dir }, disc: Some(n).filter(|n| *n < 3), ..mora(n) }, 3)),
    ];
    for (what, all) in cases {
        let ((_t, was), (_u, db)) = (before(&all), library(&all));
        assert_eq!(both(&db), both(&was), "{what}");
        assert_eq!(list(&db).len() * 2, all.len(), "{what}：一片一片成對");
    }
    // 兩邊都看得出來的，照舊各排成一套
    let (_t, db) = library(&all(&mora, 3));
    assert_eq!((list(&db), tabs(&db)), (vec![("海へ".into(), 69)], vec![(69, true), (69, false)]));
    // 使用者決定過其中一片，不管是哪一邊的
    for side in ["CD 版", "mora"] {
        for sql in ["INSERT INTO lb_edition(key,grp) SELECT key,'' FROM albums WHERE folder LIKE ?", "INSERT INTO lb_edition(key,main) SELECT key,5 FROM albums WHERE folder LIKE ?", "INSERT INTO lb_skip(kind,key) SELECT 'split',group_concat(key,char(10)) FROM albums WHERE folder LIKE ?"] {
            for n in [2, 3] {
                let see = |l: (tempfile::TempDir, Connection)| {
                    let (t, mut db) = l;
                    let hit = if sql.contains("lb_skip") { format!("%{side}%") } else { format!("%{side}%CD1") };
                    db.execute(sql, [hit]).unwrap();
                    index::rebuild(&mut db, &roots(&t)).unwrap();
                    both(&db)
                };
                assert_eq!(see(library(&all(&mora, n))), see(before(&all(&mora, n))), "{side} {n} {sql}");
            }
        }
    }
    // 自己按「改成多片」的照使用者的，另一邊看得出來就跟著是它的版本
    let (_t, mut db, main) = merged(&(1..=2).map(rip).collect::<Vec<_>>());
    editions::change(&mut db, "box", &[main]).unwrap();
    assert_eq!(order(&db), [(1, "海へ CD1".to_string()), (2, "海へ CD2".to_string())]);
    let (_t, mut db) = library(&all(&|n| Cd { year: 2016 + n, ..mora(n) }, 2));
    let rips = ids(&db, "SELECT id FROM albums WHERE folder LIKE '%CD 版%'");
    let key = |i: i64| format!("(SELECT key FROM albums WHERE id={i})");
    db.execute_batch(&format!("INSERT INTO lb_box VALUES({},'1-1'),({},'1-1')", key(rips[0]), key(rips[1]))).unwrap();
    editions::group(&mut db).unwrap();
    assert_eq!(ids(&db, "SELECT album_id FROM lb_disc ORDER BY pos"), rips);
}

/// 排好之後，把其中一個版本拆開：留下來的那一套還在，也能復原。
#[test]
fn splitting_an_edition_keeps_the_set() {
    let rip = |n: i64| Cd { dir: format!("海へ CD{n}"), album: "海へ".into(), disc: Some(n), ..cd(n) };
    let hires = |n: i64| Cd { dir: format!("mora/海へ CD{n}"), rate: 96000, ..rip(n) };
    for (all, want) in [(vec![rip(1), rip(2), hires(1)], vec![12, 26]), (vec![rip(1), rip(2), hires(1), hires(2)], vec![26, 26])] {
        let (t, mut db) = library(&all);
        let (was, other) = (dump(&db), ids(&db, "SELECT MIN(album_id) FROM tracks WHERE rate=96000")[0]);
        assert_eq!(list(&db), [("海へ".to_string(), 26)]);
        let back = editions::change(&mut db, "split", &[other]).unwrap();
        index::rebuild(&mut db, &roots(&t)).unwrap();
        assert_eq!(list(&db).iter().map(|a| a.1).collect::<Vec<_>>(), want);
        editions::undo(&mut db, &back).unwrap();
        assert_eq!(dump(&db), was);
        editions::change(&mut db, "split", &[other]).unwrap();
        let every: Vec<i64> = albums(&db).iter().map(|a| a["id"].as_i64().unwrap()).collect();
        editions::change(&mut db, "auto", &every).unwrap();
        assert_eq!(dump(&db), was, "回到自動");
    }
}

/// 分頁：每個版本幾首、是不是主要的。
type Tabs = Vec<(i64, bool)>;

fn tabs(db: &Connection) -> Tabs {
    tabs_of(db, albums(db)[0]["id"].as_i64().unwrap())
}

fn tabs_of(db: &Connection, id: i64) -> Tabs {
    editions::view(db, id).unwrap().unwrap()["list"].as_array().unwrap().iter().map(|x| (x["n"].as_i64().unwrap(), x["main"].as_bool().unwrap())).collect()
}

/// 同名的 CD 與 Hi-Res、初回盤與通常盤是版本；多片套裝和別的版本比的時候算一張。
#[test]
fn editions_are_still_editions() {
    // CD 與 Hi-Res，碟號、品番怎麼寫都一樣
    for (a, b) in [(Some(1), Some(1)), (None, None), (Some(1), Some(2))] {
        let (_t, db) = library(&[Cd { disc: a, code: Some(code(1)), ..cd(1) }, Cd { disc: b, code: Some(code(2)), rate: 96000, dir: "mora".into(), ..cd(1) }]);
        assert_eq!((list(&db), tabs(&db)), (vec![(BOX.into(), 12)], vec![(12, true), (12, false)]));
    }
    // 兩片的 CD 放在兩個資料夾，Hi-Res 放在同一個
    let hires = |d: i64| Cd { dir: "[mora] 套裝".into(), rate: 96000, disc: Some(d), ..cd(d) };
    let (_t, db) = library(&[Cd { dir: "套裝 CD1".into(), ..cd(1) }, Cd { dir: "套裝 CD2".into(), ..cd(2) }, hires(1), hires(2)]);
    assert_eq!((list(&db), tabs(&db)), (vec![(BOX.into(), 26)], vec![(26, true), (26, false)]));
    // 兩套都分成兩個資料夾、放在一起
    let rip = |n: i64, form: &str, rate| Cd { dir: format!("套裝 CD{n} [{form}]"), rate, ..cd(n) };
    let (_t, db) = library(&[rip(1, "WAV", 44100), rip(2, "WAV", 44100), rip(1, "Hi-Res", 96000), rip(2, "Hi-Res", 96000)]);
    assert_eq!((list(&db), tabs(&db)), (vec![(BOX.into(), 26)], vec![(26, true), (26, false)]));
    // 初回盤多一片特典，通常盤只有本編
    let sea = |dir: &str, album: &str, n| Cd { dir: dir.into(), album: album.into(), ..cd(n) };
    let (_t, db) = library(&[sea("海 初回盤 CD1", "海 (初回限定盤)", 1), sea("海 初回盤 CD2", "海 (初回限定盤)", 2), sea("海 通常盤", "海 (通常盤)", 1)]);
    assert_eq!((list(&db).len(), tabs(&db)), (1, vec![(26, true), (12, false)]));
    // 副歌曲不同的兩種盤，品番相連
    let single = |i: usize| Cd { dir: format!("海へ {}", ["初回", "通常"][i]), album: "海へ".into(), code: Some(code(i as i64)), songs: song([&["海へ", "甲", "海へ (off vocal)"], &["海へ", "乙", "海へ (off vocal)"]][i]), ..cd(1) };
    let (_t, db) = library(&[single(0), single(1)]);
    assert_eq!((list(&db).len(), ids(&db, "SELECT album_id FROM lb_disc").len()), (1, 0));
}

/// 同樣的檔案在 0.8.0 裡的樣子：不排多片，只歸版本。
fn before(all: &[Cd]) -> (tempfile::TempDir, Connection) {
    let (t, mut db) = library(all);
    db.execute_batch("INSERT INTO lb_box SELECT key,'-' FROM albums WHERE n>0").unwrap();
    index::rebuild(&mut db, &roots(&t)).unwrap();
    assert!(ids(&db, "SELECT album_id FROM lb_disc").is_empty());
    (t, db)
}

/// 清單上一張一張打開，不換分頁就看得到的歌。
fn visible(db: &Connection) -> BTreeSet<String> {
    albums(db).iter().flat_map(|a| page(db, a["id"].as_i64().unwrap())).map(|t| t.1).collect()
}

/// 只有其中一片有高解析版，或高解析版多了幾首：內容完整的當主要版本，沒有完整的就不歸在一起。0.8.0 看得到的歌都還看得到。
#[test]
fn every_song_is_as_easy_to_find_as_before() {
    let sea = |dir: &str, rate, songs: Vec<(String, f64)>| Cd { dir: dir.into(), album: "海へ".into(), rate, songs, ..cd(1) };
    let (one, two) = (|| sea("海へ 初回限定盤 CD1", 44100, songs(1)), || sea("海へ 初回限定盤 CD2", 44100, songs(2)));
    let hires = |l: &[&[(String, f64)]]| sea("海へ [mora 24bit]", 96000, l.concat());
    let more = song(&["配信限定"]);
    let cases: Vec<(&str, Vec<Cd>, Vec<Tabs>)> = vec![
        ("只有第一片", vec![one(), two(), hires(&[&songs(1)])], vec![vec![(26, true), (12, false)]]),
        ("只有第二片", vec![one(), two(), hires(&[&songs(2)])], vec![vec![(26, true), (14, false)]]),
        ("兩片都有，放在一起", vec![one(), two(), hires(&[&songs(1), &songs(2)])], vec![vec![(26, true), (26, false)]]),
        ("兩片都有，還多一首", vec![one(), two(), hires(&[&songs(1), &songs(2), &more])], vec![vec![(27, true), (26, false)]]),
        ("只有第一片，但是多一首", vec![one(), two(), hires(&[&songs(1), &more])], vec![vec![(13, true)], vec![(26, true)]]),
        ("第一片少了兩首", vec![one(), two(), hires(&[&songs(1)[..10]])], vec![vec![(26, true), (10, false)]]),
        ("第二片放了兩份", vec![one(), two(), sea("海へ 初回限定盤 CD2 (備份)", 44100, songs(2))], vec![vec![(26, true), (14, false)]]),
        ("同名單曲，歌在套裝裡也有", vec![one(), two(), sea("海へ", 44100, songs(1)[..2].to_vec())], vec![vec![(2, true)], vec![(26, true)]]),
    ];
    for (what, all, want) in cases {
        let ((_t, was), (_u, db)) = (before(&all), library(&all));
        let mut got: Vec<_> = albums(&db).iter().map(|a| tabs_of(&db, a["id"].as_i64().unwrap())).collect();
        got.sort();
        assert_eq!(got, want, "{what}");
        assert!(visible(&was).is_subset(&visible(&db)), "{what}：{:?}", visible(&was).difference(&visible(&db)));
    }
    // 自己把 mora 和特典合成一張的：CD 那兩片照舊，不會排成一套之後整個躲到那張後面
    let bonus = Cd { dir: "特典".into(), album: "別的名稱".into(), ..cd(5) };
    let all = [one(), two(), hires(&[&songs(1)]), bonus];
    let own = |db: &mut Connection, t: &tempfile::TempDir| {
        db.execute_batch("INSERT INTO lb_edition(key,grp) SELECT key,'100.000-1' FROM albums WHERE title='別的名稱' OR id IN (SELECT album_id FROM tracks WHERE rate=96000)").unwrap();
        index::rebuild(db, &roots(t)).unwrap();
        (list(db), visible(db), lib::rows(db, "SELECT * FROM lb_same ORDER BY album_id", vec![]).unwrap())
    };
    let ((t, mut was), (u, mut db)) = (before(&all), library(&all));
    assert_eq!(own(&mut db, &u), own(&mut was, &t));
    // 四片的，一片一片看都不像 mora 的版本：排成一套，但是不會自己加進使用者合成的那一組
    let four = [1, 2, 4, 5];
    let all: Vec<Cd> = four.iter().zip(1..).map(|(n, k)| sea(&format!("海へ CD{k}"), 44100, songs(*n))).chain([hires(&four.map(songs).iter().map(|l| &l[..]).collect::<Vec<_>>()), Cd { dir: "特典".into(), album: "別的名稱".into(), ..cd(6) }]).collect();
    let (u, mut db) = library(&all);
    assert_eq!((own(&mut db, &u).0, ids(&db, "SELECT COUNT(*) FROM lb_same")), (vec![("海へ".into(), 51), ("海へ".into(), 51)], vec![2]));
}

/// 智慧清單、標籤、作品都是一首一首算的：升級前後同樣那些歌。整套的名稱也算符合；「不包含」「不是」剛好相反。
#[test]
fn lists_of_songs_stay_the_same() {
    let sea = |n: i64, album: &str| Cd { dir: format!("海 {n}"), album: album.into(), disc: Some(n), ..cd(n) };
    let work = |n: i64, name: &str| Cd { dir: format!("大全集 {n}"), album: format!("アニメ大全集 Disc {n} TVアニメ「{name}」編"), disc: Some(n), year: 2012, ..cd(n + 3) };
    let ost = Cd { dir: "別".into(), album: "TVアニメ「うみかぜ日和」オリジナルサウンドトラック".into(), ..cd(6) };
    let plain = |n: i64| Cd { dir: format!("空/CD{n}"), album: "空".into(), ..cd(n + 6) };
    let folder = |n: i64| Cd { dir: format!("星 CD{n}"), album: "星".into(), ..cd(n + 8) };
    let all = [sea(1, "海 Disc 1 本編"), sea(2, "海 Disc 2 特典CD"), work(1, "ほしぞら学園"), work(2, "うみかぜ日和"), ost, plain(1), plain(2), folder(1), folder(2)];
    let ((_t, was), (_u, db)) = (before(&all), library(&all));
    assert_eq!((list(&was).len(), list(&db).len()), (8, 5));
    let run = |db: &Connection, v: Value| rondo_core::rule::run(db, &rondo_core::rule::Rule::parse(&v).unwrap(), 1).unwrap();
    let both = |v: Value| {
        let (mut a, mut b) = (run(&was, v.clone()), run(&db, v.clone()));
        a.sort_unstable();
        b.sort_unstable();
        assert_eq!(a, b, "{v}");
        b.len()
    };
    let n = |f: &str, op: &str, v: &str| json!({"rules": [{"f": f, "op": op, "v": v}], "sort": "album"});
    let total = ids(&db, "SELECT COUNT(*) FROM tracks")[0] as usize;
    for (v, hit) in [("特典", 14), ("本編", 12), ("海 Disc 2 特典CD", 14)] {
        assert_eq!((both(n("album", "has", v)), both(n("album", "hasnt", v))), (hit, total - hit), "{v}");
    }
    assert_eq!((both(n("album", "is", "海 Disc 1 本編")), both(n("album", "not", "海 Disc 2 特典CD"))), (12, total - 14));
    assert_eq!((both(n("work", "is", "うみかぜ日和")), both(n("work", "not", "うみかぜ日和"))), (15 + 11, total - 26));
    // 整套的名稱：0.8.0 沒有這個名稱，現在是整套
    assert_eq!((run(&db, n("album", "is", "海")).len(), run(&db, n("album", "not", "海")).len()), (26, total - 26));
    // 另外有一張專輯剛好叫這個名稱：「是」「不是」說的是那一張，和 0.8.0 相同
    {
        let all = [sea(1, "海 Disc 1 本編"), sea(2, "海 Disc 2 特典CD"), Cd { dir: "單曲".into(), album: "海".into(), ..cd(3) }];
        let ((_t, was), (_u, db)) = (before(&all), library(&all));
        assert_eq!(list(&db).iter().map(|a| a.1).collect::<Vec<_>>(), [26, 43]);
        for (op, v, hit) in [("is", "海", 43), ("not", "海", 26), ("has", "海", 69), ("hasnt", "海", 0), ("is", "海 Disc 1 本編", 12), ("not", "海 Disc 1 本編", 57)] {
            let (mut a, mut b) = (run(&was, n("album", op, v)), run(&db, n("album", op, v)));
            a.sort_unstable();
            b.sort_unstable();
            assert_eq!((b.len(), a), (hit, b), "{op} {v}");
        }
        let l = rondo_core::rule::options(&db, "album", "海").unwrap();
        assert!(l.iter().any(|x| x["v"] == "海" && x["n"] == 43), "選單上的首數也是那一張的：{l:?}");
    }
    let options = |db: &Connection, q: &str| rondo_core::rule::options(db, "album", q).unwrap().iter().map(|x| (x["v"].as_str().unwrap().to_string(), x["n"].as_i64().unwrap())).collect::<BTreeSet<_>>();
    assert_eq!(options(&db, "特典"), [("海 Disc 2 特典CD".to_string(), 14)].into());
    for q in ["海", "大全集", "空", "星"] {
        assert!(options(&was, q).is_subset(&options(&db, q)), "{q}：{:?}", options(&db, q));
        assert!(options(&db, q).iter().all(|(v, k)| run(&db, n("album", "is", v)).len() as i64 == *k), "{q}");
    }
    // 只取前幾首的：取到的歌一樣，排的順序照整套
    for (sort, limit) in [("album", 5), ("album", 30), ("year", 40), ("plays", 17), ("dur", 9), ("random", 8)] {
        both(json!({"rules": [{"f": "album", "op": "hasnt", "v": "海"}], "sort": sort, "limit": limit}));
    }
    assert_eq!(run(&db, n("album", "is", "星")), lib::album_ids(&db, ids(&db, "SELECT main FROM lb_disc WHERE title='星'")[0]).unwrap());
    // 作品：首數與播出來的歌
    let works = |db: &Connection| {
        let all = rondo_core::works::all(db).unwrap();
        let list = rondo_core::works::list(db, &all.iter().collect::<Vec<_>>()).unwrap();
        all.iter().zip(list).map(|(w, x)| (w.name.clone(), x["n"].as_i64().unwrap(), rondo_core::works::tracks(db, w).unwrap().into_iter().collect::<BTreeSet<_>>())).collect::<Vec<_>>()
    };
    assert_eq!(works(&was), works(&db));
    assert_eq!(works(&db).iter().map(|w| (w.0.as_str(), w.1, w.2.len())).collect::<BTreeSet<_>>(), [("ほしぞら学園", 10, 10), ("うみかぜ日和", 26, 26)].into());
}

/// 搜尋：只打其中一片的名稱、片名加歌名，和 0.8.0 一樣找得到；整套只列一次。
#[test]
fn a_disc_is_found_by_its_own_name() {
    let sea = |n: i64, album: &str| Cd { dir: format!("海 {n}"), album: album.into(), disc: Some(n), ..cd(n) };
    let all = [sea(1, "海 Disc 1 本編"), Cd { songs: song(&["座談会", "海の歌"]), ..sea(2, "海 Disc 2 特典CD") }, Cd { dir: "別".into(), album: "別的".into(), ..cd(3) }];
    let ((_t, was), (_u, db)) = (before(&all), library(&all));
    let find = |db: &Connection, q: &str, kind: &str| rondo_core::search::Index::build(db).unwrap().find(db, q).unwrap()[kind].as_array().unwrap().iter().map(|a| a["title"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    for q in ["特典CD", "本編", "海 本編", "海 Disc 2 特典CD", "特典CD 座談会", "本編 星の歌あ", "海 座談会", "海"] {
        assert_eq!(find(&db, q, "albums").len(), usize::from(!find(&was, q, "albums").is_empty()), "{q}");
        let (a, b) = (find(&was, q, "tracks"), find(&db, q, "tracks"));
        assert!(a.iter().all(|t| b.contains(t)), "{q}：{a:?} {b:?}");
    }
    assert_eq!((find(&db, "特典CD", "albums"), find(&db, "特典CD 座談会", "tracks")), (vec!["海".to_string()], vec!["座談会".to_string()]));
    // 每一片名稱都不同的一大套，不會把別的專輯擠出結果
    let night = |n: i64| Cd { dir: format!("海 {n}"), album: format!("海 Disc {n} 歌の{n}夜"), disc: Some(n), songs: song(&["波", "砂"]).into_iter().map(|s| (format!("{}{n}", s.0), s.1 + n as f64 * 9.0)).collect(), ..cd(1) };
    let (_t, db) = library(&[(1..=30).map(night).collect(), vec![Cd { dir: "別".into(), album: "遠い海のそばで".into(), ..cd(3) }]].concat());
    assert_eq!(find(&db, "海", "albums"), ["海", "遠い海のそばで"]);
}

fn see(db: &Connection, id: i64) -> (usize, bool, String, usize) {
    let v = editions::view(db, id).unwrap().unwrap();
    (v["list"].as_array().unwrap().len(), v["box"].as_bool().unwrap(), v["by"].as_str().unwrap().into(), page(db, id).len())
}

/// 0.8.0 自己按「合併版本」合成的 12 片：升級後照舊是 12 個分頁，自己按了才排成多片；換得回來，也能復原。
#[test]
fn twelve_tabs_wait_for_the_user() {
    let (t, mut db) = library(&twelve(|n| Cd { dir: format!("套裝 {}", WORD[n as usize - 1]), disc: Some(n), lost: usize::from(n == 7), ..cd(n) }));
    // 做成 0.8.0 的樣子
    db.execute_batch("INSERT INTO lb_edition(key,grp) SELECT key,'100.000-1' FROM albums WHERE n>0").unwrap();
    index::rebuild(&mut db, &roots(&t)).unwrap();
    let main = albums(&db)[0]["id"].as_i64().unwrap();
    assert_eq!((list(&db), see(&db, main)), (vec![(BOX.into(), 43)], (12, false, "user".into(), 43)), "主要版本是最多首的那片，和 0.8.0 一樣");
    // 分頁上看得出是第幾片；第七片有一首漏寫也一樣
    let v = editions::view(&db, main).unwrap().unwrap();
    assert_eq!(v["list"].as_array().unwrap().iter().map(|x| x["no"].as_i64().unwrap()).collect::<BTreeSet<_>>(), (1..=12).collect());
    let was = dump(&db);
    let old = editions::change(&mut db, "box", &[main]).unwrap();
    assert_eq!((list(&db), see(&db, main), page(&db, main)), (vec![(BOX.into(), ALL)], (1, true, "user".into(), ALL as usize), whole()));
    let boxed = dump(&db);
    index::rebuild(&mut db, &roots(&t)).unwrap();
    assert_eq!(dump(&db), boxed);
    let saved = |db: &Connection| match discs::export(db).unwrap() { rondo_core::export::Exported::Json(v) => v.as_array().unwrap().clone(), _ => panic!() };
    assert_eq!((saved(&db).len(), &saved(&db)[0]["choice"], saved(&db)[0]["discs"].as_array().unwrap().len()), (1, &json!("one"), 12), "匯出看得到");
    editions::change(&mut db, "tabs", &[main]).unwrap();
    assert!(saved(&db).is_empty());
    assert_eq!(dump(&db), was, "換回來和原本一模一樣");
    assert!(editions::undo(&mut db, &old).is_err(), "之後又改過，不能復原舊的");
    let last = editions::change(&mut db, "box", &[main]).unwrap();
    editions::undo(&mut db, &last).unwrap();
    assert_eq!(dump(&db), was);
    // 回到自動：看得出是同一套，就自動排
    editions::change(&mut db, "auto", &[main]).unwrap();
    assert_eq!((list(&db), see(&db, main)), (vec![(BOX.into(), ALL)], (1, true, "auto".into(), ALL as usize)));
}

// ---------- 自己排的順序 ----------

/// 0.8.0 裡自己按「合併版本」的：每個資料夾一個分頁。回傳清單上的那一張。
fn merged(all: &[Cd]) -> (tempfile::TempDir, Connection, i64) {
    let (t, mut db) = library(all);
    db.execute_batch("INSERT INTO lb_edition(key,grp) SELECT key,'100.000-1' FROM albums WHERE n>0").unwrap();
    index::rebuild(&mut db, &roots(&t)).unwrap();
    let main = albums(&db)[0]["id"].as_i64().unwrap();
    (t, db, main)
}

/// 照播放的順序：第幾片、資料夾。
fn order(db: &Connection) -> Vec<(i64, String)> {
    let rows = lib::rows(db, "SELECT s.no,a.folder FROM lb_disc s JOIN albums a ON a.id=s.album_id ORDER BY s.main,s.pos", vec![]).unwrap();
    rows.iter().map(|r| (r["no"].as_i64().unwrap_or(0), r["folder"].as_str().unwrap().rsplit(std::path::MAIN_SEPARATOR).next().unwrap().to_string())).collect()
}

/// 使用者真的遇到的：12 個資料夾只有品番、沒寫第幾片，在 0.8.0 自己合成 12 個分頁，主要版本是最多首的第三片。
/// 「改成多片」與「版本自動歸類」都要從第一片排到第十二片，兩片有同一首歌也一樣。
#[test]
fn twelve_catalogue_numbers_are_disc_1_to_12() {
    for shared in [false, true] {
        let all: Vec<Cd> = (1..=12).map(|n| {
            let mut x = Cd { dir: format!("COMPLETE CD-BOX/{}", code(n)), ..cd(n) };
            if shared && (n == 2 || n == 8) {
                x.songs[2] = ("カレンダーガール".into(), 245.0);
            }
            x
        }).collect();
        let (_t, mut db, main) = merged(&all);
        assert_eq!((list(&db), tabs(&db).len(), page(&db, main).len()), (vec![(BOX.into(), 43)], 12, 43));
        // 還是分頁的時候，用資料夾上的品番分得出來
        let tab = editions::view(&db, main).unwrap().unwrap()["list"].clone();
        assert_eq!(tab.as_array().unwrap().iter().map(|x| x["code"].as_str().unwrap_or_default().to_string()).collect::<BTreeSet<_>>(), (1..=12).map(code).collect());
        let (was, want): (_, Vec<_>) = (dump(&db), (1..=12).map(|n| (n, code(n))).collect());
        let back = editions::change(&mut db, "box", &[main]).unwrap();
        assert_eq!((order(&db), list(&db)), (want.clone(), vec![(BOX.into(), ALL)]), "改成多片，{shared}");
        editions::undo(&mut db, &back).unwrap();
        assert_eq!(dump(&db), was);
        editions::change(&mut db, "auto", &[main]).unwrap();
        assert_eq!((order(&db), list(&db)), (want, vec![(BOX.into(), ALL)]), "版本自動歸類，{shared}");
    }
}

/// 自己排的：有寫第幾片的照寫的，其他的照品番，沒有品番照資料夾名稱；沒寫的本編補在前面，特典接在最後。
#[test]
fn a_set_made_by_hand_is_in_order() {
    let put = |dirs: &[&str], f: &dyn Fn(Cd, usize) -> Cd| dirs.iter().enumerate().map(|(i, d)| f(Cd { dir: (*d).into(), album: "海へ".into(), ..cd([5, 9, 3, 1, 4, 6][i]) }, i)).collect::<Vec<_>>();
    let plain = |x: Cd, _: usize| x;
    type Order<'a> = Vec<(i64, &'a str)>;
    let cases: Vec<(Vec<Cd>, Order)> = vec![
        // 第三個是最多首的，也就是原本的主要版本
        (put(&["1. 昼", "2. 夜", "10. 夢"], &plain), vec![(1, "1. 昼"), (2, "2. 夜"), (3, "10. 夢")]),
        (put(&["(2)", "(3)", "(1)"], &plain), vec![(1, "(1)"), (2, "(2)"), (3, "(3)")]),
        (put(&["DISC-A", "DISC-B", "DISC-C"], &plain), vec![(1, "DISC-A"), (2, "DISC-B"), (3, "DISC-C")]),
        (put(&["四季 第三片", "四季 第二片", "四季 第一片"], &|x, i| Cd { songs: song(&[["甲", "乙", "丙"][i], "同一首"]), ..x }), vec![(1, "四季 第一片"), (2, "四季 第二片"), (3, "四季 第三片")]),
        // 本編沒寫第幾片，兩張特典只有一張寫了
        (put(&["海へ 特典CD アニメイト", "海へ 初回限定盤 特典CD", "海へ [mora]"], &|x, i| Cd { disc: (i == 1).then_some(2), ..x }), vec![(1, "海へ [mora]"), (2, "海へ 初回限定盤 特典CD"), (3, "海へ 特典CD アニメイト")]),
        (put(&["海へ 店舗特典CD", "海へ 本編", "海へ 初回特典CD"], &|x, i| Cd { disc: (i == 2).then_some(2), ..x }), vec![(1, "海へ 本編"), (2, "海へ 初回特典CD"), (3, "海へ 店舗特典CD")]),
        (put(&["海へ Disc 3", "海へ [mora]", "海へ CD 版"], &|x, i| Cd { disc: (i == 0).then_some(3), ..x }), vec![(1, "海へ [mora]"), (2, "海へ CD 版"), (3, "海へ Disc 3")]),
        // 品番不是連號、只有中間一片寫了碟號
        (put(&["甲 [LACA-39500]", "丁 [LACA-39507]", "乙 [LACA-39503]", "丙 [LACA-39511]"], &plain), vec![(1, "甲 [LACA-39500]"), (2, "乙 [LACA-39503]"), (3, "丁 [LACA-39507]"), (4, "丙 [LACA-39511]")]),
        (put(&["丁 [LACA-1]", "丙 [LACA-2]", "乙 [LACA-3]", "甲 [LACA-4]"], &|x, i| Cd { disc: (i == 2).then_some(3), code: Some(code(i as i64 + 1)), ..x }), vec![(1, "丁 [LACA-1]"), (2, "丙 [LACA-2]"), (3, "乙 [LACA-3]"), (4, "甲 [LACA-4]")]),
        // 兩場演唱會，曲目相同：不是同一片放了兩份，都留著
        (put(&["LIVE 初日", "LIVE 千秋楽", "LIVE 特典CD"], &|x, i| Cd { songs: if i < 2 { songs(1) } else { songs(2) }, ..x }), vec![(1, "LIVE 初日"), (2, "LIVE 千秋楽"), (3, "LIVE 特典CD")]),
        // 品番一號接一號：照品番，寫著特典的也不移到最後；缺了號碼的，特典還是在最後
        (put(&["[LACA-39500] 海へ", "[LACA-39501] 海へ 特典CD", "[LACA-39502] 海へ"], &plain), vec![(1, "[LACA-39500] 海へ"), (2, "[LACA-39501] 海へ 特典CD"), (3, "[LACA-39502] 海へ")]),
        (put(&["[LACA-39500] 海へ", "[LACA-39501] 海へ 特典CD", "[LACA-39503] 海へ"], &plain), vec![(1, "[LACA-39500] 海へ"), (2, "[LACA-39503] 海へ"), (3, "[LACA-39501] 海へ 特典CD")]),
        // 兩張都說自己是第一片
        (put(&["海へ CD1", "海へ 別 CD1", "海へ CD2"], &plain), vec![(1, "海へ CD1"), (2, "海へ CD2"), (3, "海へ 別 CD1")]),
    ];
    for (all, want) in cases {
        let (_t, mut db, main) = merged(&all);
        editions::change(&mut db, "box", &[main]).unwrap();
        assert_eq!(order(&db).iter().map(|x| (x.0, x.1.as_str())).collect::<Vec<_>>(), want);
    }
}

/// 一片裡少數幾首漏寫碟號，照多數的；真的有兩片的資料夾照舊。
#[test]
fn a_few_songs_without_a_disc_number() {
    let (_t, db) = library(&twelve(|n| Cd { dir: format!("片{}", WORD[n as usize - 1]), disc: Some(n), lost: if n == 7 { 2 } else { 0 }, ..cd(n) }));
    assert_eq!((list(&db), page(&db, raw(&db)[0])), (vec![(BOX.into(), ALL)], whole()));
    let (_t, db) = library(&[Cd { dir: "上".into(), disc: Some(2), lost: 6, ..cd(1) }, Cd { dir: "下".into(), disc: Some(3), ..cd(2) }]);
    assert_eq!(page(&db, raw(&db)[0]).iter().map(|t| t.0).collect::<BTreeSet<_>>(), (1..=3).collect());
    // 標籤寫了 1 的就是第一片，再少也是；第三片放在旁邊
    let two = || {
        let mut x = Cd { dir: "海".into(), album: "海".into(), disc: Some(2), lost: 2, ..cd(1) };
        x.songs[1].0 = "同一首".into();
        [x, Cd { dir: "海 特典".into(), album: "海".into(), disc: Some(3), ..cd(2) }]
    };
    let see = |db: &Connection| (list(db), page(db, raw(db)[0]).iter().map(|t| t.0).collect::<BTreeSet<_>>(), editions::view(db, raw(db)[0]).unwrap().unwrap()["discs"].as_array().unwrap().len());
    let (t, mut db) = library(&two());
    assert_eq!(see(&db), (vec![("海".into(), 26)], [2, 3].into(), 2), "沒寫的照多數");
    db.execute_batch("UPDATE files SET tags=json_set(tags,'$.disc',1) WHERE json_extract(tags,'$.disc') IS NULL").unwrap();
    index::rebuild(&mut db, &roots(&t)).unwrap();
    assert_eq!(see(&db), (vec![("海".into(), 26)], [1, 2, 3].into(), 3), "寫了 1");
    // 碟號是自己更正的，或寫在資料夾上
    let (t, mut db) = library(&two());
    db.execute_batch("INSERT INTO lb_edit(kind,key,field,value,at) SELECT 'track',path,'disc','1',1 FROM files WHERE json_extract(tags,'$.disc') IS NULL").unwrap();
    index::rebuild(&mut db, &roots(&t)).unwrap();
    assert_eq!(see(&db).1, [1, 2, 3].into(), "更正成 1");
    let part = |dir: &str, k: std::ops::Range<usize>| Cd { dir: dir.into(), album: "海".into(), songs: songs(1)[k].to_vec(), ..cd(1) };
    let (_t, db) = library(&[part("海/Disc 1", 0..2), part("海/Disc 2", 2..12), Cd { dir: "海 特典".into(), album: "海".into(), disc: Some(3), ..cd(2) }]);
    assert_eq!(see(&db).1, [1, 2, 3].into(), "資料夾寫 Disc 1");
}

/// mora 下載版加上特典 CD，自己合成版本的：維持版本，分頁上認得出特典。
#[test]
fn a_download_with_its_bonus_disc_stays_two_tabs() {
    let bonus = Cd { dir: "海へ 特典CD".into(), album: "海へ".into(), songs: song(&["海へ (Acoustic)", "座談会"]), ..cd(2) };
    let (t, mut db) = library(&[Cd { dir: "海へ [mora]".into(), album: "海へ".into(), rate: 96000, ..cd(1) }, bonus]);
    let two = raw(&db);
    assert_eq!(list(&db).len(), 2, "沒有合過的時候是兩張，看不出是第幾片");
    editions::change(&mut db, "merge", &two).unwrap();
    index::rebuild(&mut db, &roots(&t)).unwrap();
    assert_eq!((list(&db), see(&db, two[0]), page(&db, two[0]).len()), (vec![("海へ".into(), 12)], (2, false, "user".into(), 12), 12));
    let v = editions::view(&db, two[0]).unwrap().unwrap();
    assert_eq!((&v["list"][0]["extra"], &v["list"][1]["extra"], &v["list"][1]["same"]), (&Value::Null, &json!("特典CD"), &json!(true)));
    // 同時有 CD 版：排成多片時留音質好的那份，本編不會出現兩次；CD 版還是一個分頁
    let (_u, mut three, main) = merged(&[Cd { dir: "海へ [CD]".into(), album: "海へ".into(), ..cd(1) }, Cd { dir: "海へ [mora]".into(), album: "海へ".into(), rate: 96000, ..cd(1) }, Cd { dir: "海へ 特典CD".into(), album: "海へ".into(), ..cd(2) }]);
    let was = dump(&three);
    let back = editions::change(&mut three, "box", &[main]).unwrap();
    assert_eq!((order(&three), tabs(&three)), (vec![(1, "海へ [mora]".into()), (2, "海へ 特典CD".into())], vec![(26, true), (12, false)]));
    editions::undo(&mut three, &back).unwrap();
    assert_eq!(dump(&three), was);
    // 想排成多片也可以：特典在最後
    editions::change(&mut db, "box", &[two[1]]).unwrap();
    assert_eq!((list(&db), page(&db, two[1]).last().unwrap()), (vec![("海へ".into(), 14)], &(2, "座談会".to_string())));
    assert_eq!(editions::view(&db, two[0]).unwrap().unwrap()["discs"], json!([{"no": 1, "name": null}, {"no": 2, "name": "特典CD"}]));
    editions::change(&mut db, "tabs", &two).unwrap();
    assert_eq!(see(&db, two[0]), (2, false, "user".into(), 12));
}

/// 判斷錯的：自動排好的可以改成版本、拆回各片，記得住，也都能復原。
#[test]
fn a_wrong_guess_can_be_turned_around() {
    let (t, mut db) = library(&twelve(tagged));
    let main = albums(&db)[0]["id"].as_i64().unwrap();
    let was = dump(&db);
    assert_eq!(see(&db, main), (1, true, "auto".into(), ALL as usize));
    for (what, want) in [("tabs", vec![(BOX.to_string(), 43)]), ("apart", SIZE.iter().map(|n| (BOX.to_string(), *n)).collect::<BTreeSet<_>>().into_iter().chain([(BOX.to_string(), 12)]).collect())] {
        let back = editions::change(&mut db, what, &[main]).unwrap();
        let mut want = want;
        want.sort();
        index::rebuild(&mut db, &roots(&t)).unwrap();
        assert_eq!(list(&db), want, "{what}");
        assert_eq!(see(&db, main).2, "user", "{what}：重新整理不會又自動排");
        editions::undo(&mut db, &back).unwrap();
        assert_eq!(dump(&db), was, "{what}");
    }
    // 拆開之後從任何一片都回得到自動
    editions::change(&mut db, "apart", &[main]).unwrap();
    let other = raw(&db)[7];
    editions::change(&mut db, "auto", &[other]).unwrap();
    assert_eq!(dump(&db), was);
    // 拆開過、選過版本的 0.8.0 資料：整套不動
    for sql in ["INSERT INTO lb_edition(key,grp) SELECT key,'' FROM albums WHERE id=?", "INSERT INTO lb_edition(key,main) SELECT key,5 FROM albums WHERE id=?"] {
        db.execute(sql, [other]).unwrap();
        index::rebuild(&mut db, &roots(&t)).unwrap();
        assert_eq!((list(&db).len(), ids(&db, "SELECT album_id FROM lb_disc").len()), (12, 0));
        db.execute("DELETE FROM lb_edition", []).unwrap();
    }
}

/// 在整理頁按過「忽略」、合成一張又拆回去的，都是使用者決定過的：不自動排。
#[test]
fn ignored_and_joined_sets_are_left_alone() {
    let two = |n: i64| Cd { dir: format!("海 CD{n}"), album: "海".into(), ..cd(n) };
    let all = [two(1), two(2)];
    // 0.8.0 的整理頁列出來，使用者按了忽略
    let (t, mut db) = library(&all);
    let key = tidy::report(&db, false).unwrap()["split"][0]["key"].as_str().unwrap().to_string();
    assert_eq!(list(&db), [("海".to_string(), 26)]);
    tidy::skip(&db, "split", &key, true).unwrap();
    index::rebuild(&mut db, &roots(&t)).unwrap();
    assert_eq!(list(&db), [("海".to_string(), 12), ("海".to_string(), 14)]);
    tidy::skip(&db, "split", &key, false).unwrap();
    index::rebuild(&mut db, &roots(&t)).unwrap();
    assert_eq!(list(&db), [("海".to_string(), 26)]);
    // 前兩片合成一張的，第三片不會自己併進來
    let (t, mut db) = library(&(1..=3).map(|n| Cd { dir: format!("海 {}", WORD[n as usize]), disc: Some(n), ..two(n) }).collect::<Vec<_>>());
    db.execute_batch("INSERT INTO lb_box SELECT key,'-' FROM albums WHERE n>0").unwrap();
    index::rebuild(&mut db, &roots(&t)).unwrap();
    let three = raw(&db);
    let hit = tidy::join(&mut db, &three[..2]).unwrap();
    db.execute_batch("DELETE FROM lb_box").unwrap();
    index::update(&mut db, &roots(&t), &Default::default(), &hit).unwrap();
    assert_eq!((list(&db), ids(&db, "SELECT album_id FROM lb_disc").len()), (vec![("海".to_string(), 26), ("海".to_string(), 43)], 0));
}

/// 更新索引的同時就歸好類：中間沒有「索引換了、歸類還是舊的」的時候，那時關掉程式，第一片不見的整套都會看不到。
#[test]
fn the_index_and_the_groups_change_together() {
    let plain = |n: i64| Cd { dir: format!("海 {}", WORD[n as usize]), album: "空".into(), ..cd(n) };
    let (t, mut db) = library(&[(1..=3).map(|n| Cd { dir: format!("海 CD{n}"), ..cd(n) }).collect(), vec![plain(4), plain(5), plain(6)]].concat());
    let two = ids(&db, "SELECT id FROM albums WHERE title='空' ORDER BY id");
    editions::change(&mut db, "merge", &two).unwrap();
    assert_eq!(list(&db), [(BOX.to_string(), 69), ("空".into(), 15)]);
    // 套裝的第一片、版本的主要那張，檔案都不見了
    let gone: Vec<i64> = ids(&db, "SELECT DISTINCT main FROM lb_disc UNION SELECT DISTINCT main FROM lb_same");
    let files = lib::ids(&db, "SELECT id FROM tracks WHERE album_id IN (SELECT value FROM json_each(?))", vec![json!(gone).to_string().into()]).unwrap();
    db.execute("DELETE FROM files WHERE id IN (SELECT value FROM json_each(?))", [json!(files).to_string()]).unwrap();
    index::update(&mut db, &roots(&t), &files.into_iter().collect(), &Default::default()).unwrap();
    assert_eq!(list(&db), [(BOX.to_string(), 57), ("空".into(), 11)]);
}

/// 萬一歸類指到的那張已經沒有歌，開啟時的掃描會自己修好，不必等到有檔案變動。
#[test]
fn a_stale_group_is_put_right_by_the_next_scan() {
    let p = Place::new();
    let (db, all) = (p.db(), p.see());
    for t in ["lb_disc", "lb_same"] {
        db.execute_batch(&format!("INSERT OR IGNORE INTO albums(id,key,title,n) VALUES(99,'沒有了','沒有了',0); DELETE FROM lb_same; UPDATE {t} SET main=99; INSERT INTO lb_same SELECT id,99 FROM albums WHERE '{t}'='lb_same' AND n>0")).unwrap();
        assert!(p.see().is_empty(), "{t}");
        p.scan(false);
        assert_eq!(p.see(), all, "{t}");
    }
}

/// 排好的一套，後來多了一張同名單曲、改過年份、又買到下一片：不會因此散掉。
#[test]
fn a_set_does_not_fall_apart_later() {
    let two = |n: i64| Cd { dir: format!("[LACA-{n}] 海"), album: "海".into(), disc: Some(n), ..cd(n) };
    let single = Cd { dir: "[LACM-3] 海".into(), album: "海".into(), disc: Some(1), songs: song(&["單曲", "單曲的歌"]), ..cd(3) };
    let (_t, db) = library(&[two(1), two(2), single]);
    assert_eq!(list(&db), [("海".to_string(), 2), ("海".to_string(), 26)]);
    let (_t, db) = library(&[Cd { dir: "海 CD1".into(), ..two(1) }, Cd { dir: "海 CD2".into(), ..two(2) }, Cd { dir: "海".into(), album: "海".into(), disc: Some(1), year: 2016, songs: song(&["單曲", "單曲的歌"]), ..cd(3) }]);
    assert_eq!(list(&db), [("海".to_string(), 2), ("海".to_string(), 26)]);
    // 年份改了整套，之後那一片的標籤還是原本的年份
    let (t, mut db) = library(&[two(1), two(2), two(3)]);
    let change = |db: &mut Connection, id: i64, year: i64| {
        let hit = edit::change(db, "album", &discs::every(db, &[id]).unwrap(), json!({"year": year}).as_object().unwrap()).unwrap().0;
        index::update(db, &roots(&t), &Default::default(), &hit).unwrap();
    };
    let main = albums(&db)[0]["id"].as_i64().unwrap();
    change(&mut db, main, 2018);
    let root = &roots(&t)[0];
    db.execute("INSERT INTO files(path,mtime,size,tags,added) SELECT replace(path,'[LACA-3]','[LACA-4]'),1,1,json_set(replace(tags,'朝の歌','空の歌'),'$.disc',4),2 FROM files WHERE path LIKE ?", [format!("{root}%[LACA-3]%")]).unwrap();
    index::rebuild(&mut db, &roots(&t)).unwrap();
    assert_eq!(albums(&db).iter().map(|a| (a["n"].as_i64(), a["year"].as_i64())).collect::<Vec<_>>(), [(Some(12 + 14 + 43 * 2), Some(2018))]);
    // 標籤的年份不同，改成一樣之後就算
    let (t, mut db) = library(&[two(1), Cd { year: 2016, ..two(2) }]);
    assert_eq!(list(&db).len(), 2);
    let second = raw(&db)[1];
    let hit = edit::change(&mut db, "album", &[second], json!({"year": 2017}).as_object().unwrap()).unwrap().0;
    index::update(&mut db, &roots(&t), &Default::default(), &hit).unwrap();
    assert_eq!(list(&db), [("海".to_string(), 26)]);
}

/// 自動排好的一套再和別張合併版本：仍然是一套，算一個版本。
#[test]
fn a_set_can_be_one_of_the_editions() {
    let other = Cd { dir: "下載版".into(), album: "ホシカツ! ベスト".into(), rate: 96000, songs: song(&["甲", "乙"]), ..cd(1) };
    let (t, mut db) = library(&[twelve(tagged), vec![other]].concat());
    let one = |db: &Connection, title: &str| albums(db).iter().find(|a| a["title"] == title).unwrap()["id"].as_i64().unwrap();
    let (a, b) = (one(&db, BOX), one(&db, "ホシカツ! ベスト"));
    let back = editions::change(&mut db, "merge", &[a, b]).unwrap();
    index::rebuild(&mut db, &roots(&t)).unwrap();
    // 沒有選過的，內容完整的當主要版本；選過的照選的
    assert_eq!((list(&db), tabs(&db)), (vec![(BOX.into(), ALL)], vec![(ALL, true), (2, false)]));
    editions::change(&mut db, "main", &[b]).unwrap();
    assert_eq!((list(&db).len(), tabs(&db)), (1, vec![(2, true), (ALL, false)]));
    editions::change(&mut db, "main", &[a]).unwrap();
    assert_eq!((list(&db), tabs(&db)), (vec![(BOX.into(), ALL)], vec![(ALL, true), (2, false)]));
    // 拆開這個版本：兩張都還在，那一套沒有散掉
    editions::change(&mut db, "split", &[a]).unwrap();
    assert_eq!((list(&db).len(), page(&db, a)), (2, whole()));
    editions::change(&mut db, "auto", &[a, b]).unwrap();
    assert_eq!(list(&db), [(BOX.to_string(), ALL), ("ホシカツ! ベスト".into(), 2)]);
    assert!(editions::undo(&mut db, &back).is_err());
}

// ---------- 真的檔案 ----------

struct Place {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    data: PathBuf,
}

impl Place {
    fn new() -> Self {
        let tmp = tempfile::Builder::new().prefix("多 片").tempdir().unwrap();
        let p = Self { root: tmp.path().join("音樂"), data: tmp.path().join("資料"), _tmp: tmp };
        fs::create_dir_all(p.data.join("covers")).unwrap();
        for n in 1..=4 {
            p.disc(&format!("套裝/[LACA-{n:03}] 海"), n);
        }
        p.scan(true);
        p
    }

    /// 一片三首。
    fn put(&self, dir: &str, album: &str, n: i64, disc: &str) {
        for i in 1..=3 {
            let title = format!("{}の歌{}", WORD[n as usize - 1], ["甲", "乙", "丙"][i as usize - 1]);
            wav(&common::at(&self.root, &format!("{dir}/{i:02}.wav")), 0.2 + n as f64 / 50.0 + i as f64 / 500.0, (n * 10 + i) as u8,
                &[("title", &title), ("album", album), ("artist", "歌手"), ("albumartist", "歌手"), ("disc", disc), ("track", &i.to_string())]);
        }
    }

    fn disc(&self, dir: &str, n: i64) {
        self.put(dir, "海", n, &n.to_string());
    }

    /// 沒寫第幾片的。
    fn plain(&self, dir: &str, album: &str, n: i64) {
        self.put(dir, album, n, "");
    }

    fn roots(&self) -> Vec<String> {
        vec![self.root.to_str().unwrap().into()]
    }

    fn scan(&self, all: bool) -> lib::Summary {
        let s = sync::scan(&self.data.join("library.db"), &self.data.join("covers"), &self.roots(), &Options { rebuild: all, confirm: true, ..Default::default() }).unwrap();
        pl::relink(&self.db()).unwrap();
        s
    }

    fn redo(&self, hit: std::collections::HashSet<i64>) {
        sync::redo(&self.data.join("library.db"), &self.data.join("covers"), &self.roots(), &hit, &Options::default()).unwrap();
        pl::relink(&self.db()).unwrap();
    }

    fn db(&self) -> Connection {
        lib::connect(&self.data.join("library.db")).unwrap()
    }

    /// 清單：名稱、首數，以及有哪幾片。
    fn see(&self) -> Vec<(String, i64, Vec<i64>)> {
        let db = self.db();
        let all = albums(&db);
        all.iter().map(|a| (a["title"].as_str().unwrap().into(), a["n"].as_i64().unwrap(), page(&db, a["id"].as_i64().unwrap()).into_iter().map(|t| t.0).collect::<BTreeSet<_>>().into_iter().collect())).collect()
    }
}

/// 一片不見、再回來、改名、整套搬家、換了碟號，都自己跟上；只看有變動的檔案，結果和整個重建相同。
#[test]
fn it_keeps_up_with_the_disk() {
    let p = Place::new();
    let all = vec![("海".to_string(), 12, vec![1, 2, 3, 4])];
    assert_eq!(p.see(), all);
    let id = albums(&p.db())[0]["id"].clone();
    let same = |what: &str| {
        let mut db = p.db();
        let (a, _) = (dump(&db), index::rebuild(&mut db, &p.roots()).unwrap());
        assert_eq!(a, dump(&db), "{what}");
    };
    let (two, away) = (p.root.join("套裝/[LACA-002] 海"), p.data.join("拿走"));
    common::mv(&two, &away);
    p.scan(false);
    assert_eq!(p.see(), [("海".to_string(), 9, vec![1, 3, 4])], "少一片還是同一張");
    same("少一片");
    common::mv(&away, &two);
    p.scan(false);
    assert_eq!((p.see(), albums(&p.db())[0]["id"].clone()), (all.clone(), id.clone()));
    same("回來");
    // 第一片不見：剩下的還是一張；回來之後編號和原本一樣
    let one = p.root.join("套裝/[LACA-001] 海");
    common::mv(&one, &away);
    p.scan(false);
    assert_eq!(p.see(), [("海".to_string(), 9, vec![2, 3, 4])]);
    common::mv(&away, &one);
    p.scan(false);
    assert_eq!((p.see(), albums(&p.db())[0]["id"].clone()), (all.clone(), id.clone()));
    // 改一片的資料夾、整套換位置
    common::mv(&two, &p.root.join("套裝/海 第二片"));
    p.scan(false);
    assert_eq!((p.see(), albums(&p.db())[0]["id"].clone()), (all.clone(), id.clone()));
    common::mv(&p.root.join("套裝"), &p.root.join("別的地方"));
    p.scan(false);
    assert_eq!((p.see(), albums(&p.db())[0]["id"].clone()), (all.clone(), id.clone()));
    same("搬家");
    // 後來才買到第五片；多一份第一片就分不出來
    p.disc("別的地方/[LACA-005] 海", 5);
    p.scan(false);
    assert_eq!(p.see(), [("海".to_string(), 15, vec![1, 2, 3, 4, 5])]);
    same("多一片");
    // 只剩一片就是一張普通的專輯
    for d in ["[LACA-001] 海", "海 第二片", "[LACA-003] 海", "[LACA-004] 海"] {
        fs::remove_dir_all(p.root.join("別的地方").join(d)).unwrap();
    }
    p.scan(false);
    assert_eq!((p.see(), ids(&p.db(), "SELECT album_id FROM lb_disc").len()), (vec![("海".to_string(), 3, vec![5])], 0));
}

/// 使用者的決定跟著檔案走：改資料夾、改標籤、整個重建之後都一樣。
#[test]
fn the_choice_follows_the_files() {
    // 自動排好的拆開了：搬家之後不會又排起來
    let p = Place::new();
    let id = albums(&p.db())[0]["id"].as_i64().unwrap();
    editions::change(&mut p.db(), "apart", &[id]).unwrap();
    common::mv(&p.root.join("套裝"), &p.root.join("別的地方"));
    common::mv(&p.root.join("別的地方/[LACA-002] 海"), &p.root.join("別的地方/海 二"));
    for all in [false, true] {
        p.scan(all);
        assert_eq!(p.see().len(), 4);
    }
    // 看不出第幾片的，自己排成多片
    for (dir, n) in [("上", 6), ("下", 7)] {
        p.plain(&format!("島/{dir}"), "島", n);
    }
    p.scan(false);
    let two = ids(&p.db(), "SELECT id FROM albums WHERE title='島' AND n>0 ORDER BY id");
    assert_eq!((two.len(), p.see().len()), (2, 6));
    editions::change(&mut p.db(), "merge", &two).unwrap();
    editions::change(&mut p.db(), "box", &two).unwrap();
    let one = |what: &str, title: &str| {
        let all: Vec<_> = p.see().into_iter().filter(|a| a.0 == title).collect();
        assert_eq!(all, [(title.to_string(), 6, vec![1, 2])], "{what}");
        assert_eq!(ids(&p.db(), "SELECT COUNT(*) FROM lb_box WHERE box NOT LIKE '-%'"), [2], "{what}");
    };
    one("排好", "島");
    common::mv(&p.root.join("島/上"), &p.root.join("島/第一部"));
    p.scan(false);
    one("改一個資料夾", "島");
    common::mv(&p.root.join("島"), &p.root.join("別的島"));
    p.scan(false);
    one("整套搬家", "島");
    for (dir, n) in [("第一部", 6), ("下", 7)] {
        p.plain(&format!("別的島/{dir}"), "離島", n);
    }
    p.scan(false);
    one("改了標籤裡的專輯名稱", "離島");
    p.scan(true);
    one("整個重建", "離島");
}

/// 最愛、播放紀錄、清單、標籤、更正、手動配對都留在各片自己的地方；看的時候是一張，拆開也都還在。
#[test]
fn everything_the_user_added_stays() {
    let p = Place::new();
    let mut db = p.db();
    let all = raw(&db);
    let main = albums(&db)[0]["id"].as_i64().unwrap();
    // 0.8.0 時對其中一片做的：標籤、更正、手動配對
    let tag = pl::make_tag(&db, "舊的").unwrap();
    db.execute("INSERT INTO pl_tagged SELECT ?,'album',key,title,1 FROM albums WHERE id=?", [tag, all[2]]).unwrap();
    db.execute("INSERT INTO x_item(kind,key,state,ref,by) SELECT 'album',key,'ok','甲','user' FROM albums WHERE id=?", [all[2]]).unwrap();
    p.redo(edit::set(&mut db, "album", &[all[2]], json!({"label": "第三片的廠牌"}).as_object().unwrap()).unwrap());
    db.execute("INSERT INTO likes SELECT path,1 FROM tracks WHERE title='海の歌甲'", []).unwrap();
    db.execute("INSERT INTO plays SELECT path,9 FROM tracks WHERE title IN ('海の歌甲','星の歌乙')", []).unwrap();
    let kept = |db: &Connection| ["SELECT * FROM lb_edit WHERE kind='album' ORDER BY key", "SELECT * FROM pl_tagged ORDER BY key", "SELECT * FROM likes", "SELECT * FROM plays ORDER BY path", "SELECT key,ref,by FROM x_item WHERE kind='album'"].iter().flat_map(|q| lib::rows(db, q, vec![]).unwrap()).collect::<Vec<_>>();
    let before = kept(&db);
    // 標籤在其中一片：歌和 0.8.0 一樣是那一片的，專輯列的是整套
    assert_eq!(pl::tag_tracks(&db, tag).unwrap().unwrap(), lib::ids(&db, "SELECT id FROM tracks WHERE album_id=? ORDER BY no", vec![all[2].into()]).unwrap());
    let v = pl::tag_view(&db, tag).unwrap().unwrap();
    assert_eq!((v["albums"].as_array().unwrap().len(), &v["albums"][0]["id"], &v["albums"][0]["n"], &v["n"]), (1, &json!(main), &json!(12), &json!(3)));
    assert!(pl::tags(&db, Some(("album", main))).unwrap()[0]["on"] == true && pl::tags(&db, None).unwrap()[0]["albums"] == 1);
    assert_eq!(albums(&db)[0]["plays"], 2);
    // 新貼的每一片都有，撕掉也是
    let new = pl::make_tag(&db, "新的").unwrap();
    pl::set_tag(&db, new, "album", &[main], true).unwrap();
    assert_eq!((ids(&db, &format!("SELECT COUNT(*) FROM pl_tagged WHERE tag={new}")), pl::tag_tracks(&db, new).unwrap().unwrap().len()), (vec![4], 12));
    pl::set_tag(&db, new, "album", &[main], false).unwrap();
    // 換來換去、整個重建、合成一張再拆開，一筆都不變
    for what in ["tabs", "box", "apart", "auto"] {
        editions::change(&mut db, what, &[main]).unwrap();
        p.scan(true);
        assert_eq!(kept(&db), before, "{what}");
    }
    assert_eq!(p.see(), [("海".to_string(), 12, vec![1, 2, 3, 4])]);
    p.redo(tidy::join(&mut db, &all).unwrap());
    assert_eq!((p.see().len(), tidy::joined(&db, main).unwrap(), ids(&db, "SELECT album_id FROM lb_disc").len()), (1, true, 0));
    p.redo(tidy::part(&mut db, main).unwrap());
    assert_eq!(p.see().len(), 4, "拆回各片是使用者的決定，不會馬上又排起來");
    assert_eq!(ids(&db, "SELECT COUNT(DISTINCT box) FROM lb_box"), [1], "一起拆開的記成同一套，才能一起回到自動");
    editions::change(&mut db, "auto", &[main]).unwrap();
    assert_eq!((p.see(), albums(&db)[0]["id"].as_i64()), (vec![("海".to_string(), 12, vec![1, 2, 3, 4])], Some(main)));
    let label: String = db.query_row("SELECT label FROM albums WHERE id=?", [all[2]], |r| r.get(0)).unwrap();
    assert_eq!(label, "第三片的廠牌");
    // 整套再和別張合成一張：各片還是分開，別張接在後面
    p.plain("別的", "別的", 6);
    p.scan(false);
    let other = ids(&db, "SELECT id FROM albums WHERE title='別的'")[0];
    p.redo(tidy::join(&mut db, &[main, other]).unwrap());
    assert_eq!(p.see(), [("海".to_string(), 15, vec![1, 2, 3, 4, 5])]);
    assert_eq!(page(&db, main).last().unwrap(), &(5, "森の歌丙".to_string()));
}

/// 後來才買到的一片，讓整套出現在「最近加入」的最前面。
#[test]
fn a_disc_bought_later_brings_the_set_forward() {
    let p = Place::new();
    p.plain("別的", "別的", 6);
    p.scan(false);
    assert_eq!(p.see().iter().map(|a| a.0.as_str()).collect::<Vec<_>>(), ["別的", "海"]);
    p.disc("套裝/[LACA-005] 海", 5);
    p.scan(false);
    let home = browse::home(&p.db()).unwrap()["added"].clone();
    assert_eq!((p.see(), &home[0]["title"], &home[0]["n"]), (vec![("海".to_string(), 15, vec![1, 2, 3, 4, 5]), ("別的".into(), 3, vec![1])], &json!("海"), &json!(15)));
}

/// 0.8.0 時在整理頁忽略過的曲號問題，排成一張之後不會又出現；沒忽略的說得出是第幾片。
#[test]
fn ignored_gaps_stay_ignored() {
    let p = Place::new();
    for n in [2, 3] {
        fs::remove_file(p.root.join(format!("套裝/[LACA-{n:03}] 海/02.wav"))).unwrap();
    }
    p.scan(true);
    let mut db = p.db();
    let gaps = |db: &Connection, skipped: bool| {
        let mut v: Vec<_> = tidy::report(db, skipped).unwrap()["gaps"].as_array().unwrap().iter().map(|g| (g["key"].as_str().unwrap().to_string(), g["album"]["n"].clone(), g["discs"][0]["disc"].clone())).collect();
        v.sort_by_key(|x| x.0.clone());
        v
    };
    // 拆開來就是 0.8.0 看到的：第二片與第三片各一項
    let main = albums(&db)[0]["id"].as_i64().unwrap();
    let back = editions::change(&mut db, "apart", &[main]).unwrap();
    let was = gaps(&db, false);
    assert_eq!(was.iter().map(|g| (&g.1, &g.2)).collect::<Vec<_>>(), [(&json!(2), &json!(2)), (&json!(2), &json!(3))]);
    tidy::skip(&db, "gaps", &was[0].0, true).unwrap();
    editions::undo(&mut db, &back).unwrap();
    assert_eq!((gaps(&db, false), gaps(&db, true)), (vec![(was[1].0.clone(), json!(10), json!(3))], vec![(was[0].0.clone(), json!(10), json!(2))]));
}

/// 先複製再刪掉原本的：後來那一份自己拆開的還是拆開，原本那一份的更正跟過去。
#[test]
fn a_copy_keeps_its_own_choice() {
    let p = Place::new();
    for n in 1..=4 {
        for i in 1..=3 {
            let (from, to) = (p.root.join(format!("套裝/[LACA-{n:03}] 海/{i:02}.wav")), p.root.join(format!("別處/[LACA-{n:03}] 海/{i:02}.wav")));
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            fs::copy(from, to).unwrap();
        }
    }
    p.scan(false);
    let mut db = p.db();
    let new = ids(&db, "SELECT album_id FROM lb_disc d JOIN albums a ON a.id=d.album_id WHERE a.folder LIKE '%別處%' ORDER BY 1");
    assert_eq!((p.see().len(), new.len(), tabs(&db).len()), (1, 4, 2), "兩套一樣的是兩個版本");
    editions::change(&mut db, "apart", &new[..1]).unwrap();
    assert_eq!(ids(&db, "SELECT COUNT(*) FROM lb_disc"), [4]);
    let old = ids(&db, "SELECT album_id FROM lb_disc");
    p.redo(edit::set(&mut db, "album", &old, json!({"label": "只改原本那一份"}).as_object().unwrap()).unwrap());
    fs::remove_dir_all(p.root.join("套裝")).unwrap();
    p.scan(false);
    // 拆開的還是拆開；它沒有自己的更正，刪掉的那一份改過的廠牌跟過來，不會遺失
    assert_eq!((p.see().iter().map(|a| a.1).collect::<Vec<_>>(), ids(&db, "SELECT id FROM albums WHERE n>0 ORDER BY id")), (vec![3, 3, 3, 3], new));
    assert_eq!(ids(&db, "SELECT COUNT(*) FROM albums WHERE n>0 AND label='只改原本那一份'"), [4]);
}

/// 電台從整套出發，也包括只唱其中一片的人；把同名的人分開時，選整套就是每一片。
#[test]
fn radio_and_people_see_every_disc() {
    let by = |dir: &str, album: &str, who: &str, disc: Option<i64>, n: i64| Cd { dir: dir.into(), album: album.into(), by: String::new(), artist: who.into(), disc, ..cd(n) };
    let (_t, mut db) = library(&[by("海 CD1", "海", "甲子", Some(1), 1), by("海 CD2", "海", "乙子", Some(2), 2), by("乙", "乙的歌", "乙子", None, 4), by("丙", "丙的歌", "丙子", None, 5), by("丁", "丁的歌", "丁子", None, 6)]);
    let main = ids(&db, "SELECT DISTINCT main FROM lb_disc")[0];
    let x = rondo_core::radio::Index::build(&db, &Default::default()).unwrap();
    let p = rondo_core::radio::Profile::new(&db, &x, rondo_core::radio::Seed::Album(main)).unwrap();
    let queue = lib::album_ids(&db, main).unwrap();
    let got = rondo_core::radio::pick(&x, &p, &rondo_core::radio::Taste::load(&db).unwrap(), &queue, &[], 3, &mut fastrand::Rng::with_seed(1));
    let who = |id: i64| db.query_row("SELECT artist FROM tracks WHERE id=?", [id], |r| r.get::<_, String>(0)).unwrap();
    assert_eq!(got.iter().filter(|g| g.1.is_some()).map(|g| who(g.0)).collect::<BTreeSet<_>>(), ["乙子".to_string()].into(), "和出發點有關的是唱第二片的人");
    // 三個人都改成同一個人唱的
    db.execute("UPDATE files SET tags=json_set(tags,'$.artist',json('[\"海子\"]'))", []).unwrap();
    index::rebuild(&mut db, &[]).unwrap();
    let (main, sea) = (ids(&db, "SELECT DISTINCT main FROM lb_disc")[0], ids(&db, "SELECT id FROM people WHERE name='海子'")[0]);
    let hit = edit::set(&mut db, "person", &[sea], json!({"apart": {"name": "另一位", "albums": [main]}}).as_object().unwrap()).unwrap();
    index::update(&mut db, &[], &Default::default(), &hit).unwrap();
    assert_eq!(ids(&db, "SELECT n FROM people WHERE name='另一位'"), [26]);
}

/// 封面從第一片開始找，沒有就用後面的；整理頁也只算一張。
#[test]
fn one_cover_and_one_line_in_the_tidy_page() {
    let p = Place::new();
    let db = p.db();
    let report = |k: &str| tidy::report(&p.db(), false).unwrap()[k].as_array().unwrap().clone();
    assert_eq!((report("cover").len(), report("gaps").len(), report("names").len()), (1, 0, 0));
    image::RgbImage::from_pixel(300, 300, image::Rgb([200, 30, 30])).save(p.root.join("套裝/[LACA-003] 海/cover.png")).unwrap();
    p.scan(true);
    let a = albums(&db)[0].clone();
    assert!(a["cover"].is_string() && report("cover").is_empty());
    let t = lib::album(&db, a["id"].as_i64().unwrap()).unwrap().unwrap()["tracks"].clone();
    assert!(t.as_array().unwrap().iter().all(|t| t["cover"] == a["cover"]));
    // 資料上仍是分開的，所以還查得到；已經排成一張的會註明，畫面就不用再列
    for (dir, more, one) in [("甲套", 5, false), ("乙套", 0, true)] {
        for n in 1..=2 {
            p.disc(&format!("{dir}/{dir} CD{n}"), n + more);
        }
        p.scan(true);
        let split: Vec<Value> = report("split").into_iter().filter(|g| g["albums"][0]["folder"].as_str().unwrap().contains(dir)).collect();
        assert_eq!((split.len(), &split[0]["one"]), (1, &json!(one)), "{dir}：碟號標籤和資料夾說的不同時不猜");
    }
}

#[test]
fn whole_and_every() {
    let (_t, db) = library(&[twelve(tagged), vec![Cd { dir: "別的".into(), album: "別的".into(), ..cd(1) }]].concat());
    let all = ids(&db, "SELECT album_id FROM lb_disc ORDER BY pos");
    let other = ids(&db, "SELECT id FROM albums WHERE title='別的'")[0];
    assert_eq!((discs::whole(&db, all[5]).unwrap(), discs::whole(&db, other).unwrap()), (all.clone(), vec![other]));
    assert_eq!(discs::every(&db, &[other, all[3], all[0], other]).unwrap(), [vec![other], all].concat());
}

// ---------- 每一頁看到的都一樣 ----------

/// 專輯與歌的那一列裡，寫的是哪一張專輯。`album_id` 是歌的，其他有名稱、首數或年份的是專輯。
fn shown(v: &Value, out: &mut BTreeSet<i64>) {
    match v {
        Value::Array(l) => l.iter().for_each(|x| shown(x, out)),
        Value::Object(m) => {
            if let Some(i) = m.get("album_id") {
                out.extend(i.as_i64());
            } else if m.contains_key("title") && (m.contains_key("n") || m.contains_key("year")) {
                out.extend(m.get("id").and_then(Value::as_i64));
            }
            m.values().for_each(|x| shown(x, out));
        }
        _ => {}
    }
}

#[tokio::test]
async fn every_page_shows_the_same_one_album() {
    // 看得出是哪部作品的名稱，作品頁才有
    const BOX: &str = "TVアニメ『ホシカツ!』COMPLETE CD-BOX";
    let other = Cd { dir: "別的".into(), album: "別的專輯".into(), songs: song(&["別一", "別二"]), year: 2020, ..cd(1) };
    let (t, db) = library(&[twelve(|n| Cd { album: BOX.into(), ..tagged(n) }), vec![other]].concat());
    let main = albums(&db).iter().find(|a| a["title"] == BOX).unwrap()["id"].as_i64().unwrap();
    let parts: BTreeSet<i64> = ids(&db, "SELECT album_id FROM lb_disc").into_iter().filter(|i| *i != main).collect();
    let (member, who) = (*parts.first().unwrap(), ids(&db, "SELECT id FROM people WHERE name='星空学園'")[0]);
    let list = lib::album_ids(&db, main).unwrap();
    // 每一片都聽過、都有最愛；標籤只貼在其中一片（0.8.0 時貼的）
    db.execute("INSERT INTO plays SELECT path,CAST(strftime('%s','now') AS REAL)-id FROM tracks WHERE no<=2", []).unwrap();
    db.execute("INSERT INTO likes SELECT path,1 FROM tracks WHERE no=1", []).unwrap();
    let tag = pl::make_tag(&db, "標籤").unwrap();
    db.execute("INSERT INTO pl_tagged SELECT ?,'album',key,title,1 FROM albums WHERE id=?", [tag, member]).unwrap();
    let staff = "0a1b2c3d-0000-4000-8000-000000000009";
    db.execute("INSERT INTO x_item(kind,key,state,ref,by,data) SELECT 'album',key,'ok','r','auto',? FROM albums", [json!({"staff": [{"role": "mix", "ref": staff, "name": "混音的人"}]}).to_string()]).unwrap();
    let Some(r) = server::Rig::new(t.path(), None).await else { return };
    let enc = |s: &str| s.bytes().map(|b| format!("%{b:02X}")).collect::<String>();
    let (row, work) = (list.iter().take(60).map(i64::to_string).collect::<Vec<_>>().join(","), enc(r.json("/api/browse/works").await[0]["key"].as_str().unwrap()));
    let pages = [
        "/api/albums".into(), format!("/api/albums/{main}"), format!("/api/albums/{member}"), format!("/api/editions/{main}"), format!("/api/editions/{member}"), format!("/api/people/{who}"), format!("/api/people/{who}/tracks?limit=400"),
        "/api/tracks?limit=400".into(), "/api/tracks?kind=liked".into(), "/api/tracks?kind=recent".into(), format!("/api/search?q={}", enc("COMPLETE CD-BOX")), format!("/api/search?q={work}"),
        "/api/home".into(), "/api/stats".into(), "/api/daily".into(), "/api/browse/albums".into(), "/api/browse/works".into(), format!("/api/rows?ids={row}"), format!("/api/ext/work/{work}"), format!("/api/ext/person/{who}"), format!("/api/ext/crew/{staff}"),
        format!("/api/tags/{tag}"), "/api/tidy".into(),
    ];
    for p in &pages {
        let v = r.json(p).await;
        let mut seen = BTreeSet::new();
        shown(&v, &mut seen);
        let bad: Vec<_> = seen.intersection(&parts).collect();
        assert!(bad.is_empty(), "{p} 還看得到其中一片：{bad:?}");
        let none = ["/api/browse/works", "/api/daily", "/api/tidy"];
        assert!(seen.contains(&main) || none.contains(&p.as_str()) || p.starts_with("/api/ext/person"), "{p} 沒有這一套：{seen:?}");
        // 列專輯的地方只有一列，首數是整套的
        let rows: Vec<&Value> = ["albums", "added", "resume", "appears"].iter().flat_map(|k| v[k].as_array()).chain(v.as_array()).flatten().filter(|x| x["id"] == main && x.get("album_id").is_none()).collect();
        assert!(rows.iter().all(|x| x["n"] == ALL && x["title"] == BOX), "{p}：{rows:?}");
        assert!(p.starts_with("/api/home") || rows.len() <= 1, "{p}：{rows:?}");
    }
    let works = r.json("/api/browse/works").await;
    assert_eq!((works.as_array().unwrap().len(), &works[0]["n"]), (1, &json!(ALL)));
    let top = r.json("/api/stats").await;
    assert_eq!((&top["albums"][0]["id"], &top["albums"][0]["hits"], top["albums"].as_array().unwrap().len()), (&json!(main), &json!(24), 2));
    let home = r.json("/api/home").await;
    assert_eq!(home["resume"].as_array().unwrap().iter().filter(|a| a["id"] == main).count(), 1);
    assert_eq!(r.json("/api/settings").await["albums"], 2);
    assert_eq!(r.json("/api/tidy").await["cover"].as_array().unwrap().len(), 2);

    // 播放、加到佇列、選好幾張：從第一片到最後一片
    let play = async |b: Value| { assert_eq!(r.post("/api/do/play", &b.to_string()).await.0, 200, "{b}"); r.app.player.queue().0 };
    for id in [main, member] {
        assert_eq!(play(json!({"album": id})).await, list);
        assert_eq!(r.json(&format!("/api/ids?album={id}")).await, json!(list));
    }
    let more = lib::album_ids(&db, ids(&db, "SELECT id FROM albums WHERE title='別的專輯'")[0]).unwrap();
    let both = ids(&db, "SELECT id FROM albums WHERE title='別的專輯'")[0];
    assert_eq!(play(json!({"albums": [both, main]})).await, [more.clone(), list.clone()].concat());
    let one = lib::ids(&db, "SELECT id FROM tracks WHERE album_id=? ORDER BY disc,no", vec![member.into()]).unwrap();
    for (src, want) in [(format!("/api/ids?work={work}"), &list), (format!("/api/ids?tag={tag}"), &one), (format!("/api/ids?person={who}"), &[more, list.clone()].concat())] {
        assert_eq!(&serde_json::from_value::<Vec<i64>>(r.json(&src).await).unwrap(), want, "{src}");
    }
    assert_eq!(r.post("/api/do/radio", &json!({"album": main}).to_string()).await.0, 200);

    // 手機：下載帶走的資料也是同一張
    assert_eq!(r.post("/api/remote", r#"{"on":true}"#).await.0, 200);
    let port = r.json("/api/remote").await["port"].clone();
    let code = r.post("/api/remote/invite", "{}").await.1["code"].clone();
    let paired = ask(&port, "POST", "/pair", "", &json!({"code": code}).to_string()).await;
    let cookie = paired.lines().find_map(|l| l.to_lowercase().starts_with("set-cookie: ").then(|| l[12..].split(';').next().unwrap().to_string())).unwrap();
    let phone = r.json("/api/remote").await["phones"][0]["id"].clone();
    assert_eq!(r.post("/api/remote/allow", &json!({"id": phone, "play": true, "download": true}).to_string()).await.0, 200);
    let body = async |path: &str, b: Value| -> Value { let s = ask(&port, "POST", path, &format!("Cookie: {cookie}\r\n"), &b.to_string()).await; assert!(s.starts_with("HTTP/1.1 200"), "{s}"); serde_json::from_str(s.split("\r\n\r\n").nth(1).unwrap()).unwrap() };
    let last = *list.last().unwrap();
    let keys = body("/api/keys", json!({"ids": [last]})).await;
    let took = body("/api/offline", json!({"songs": [[keys[last.to_string()], ""]]})).await;
    let took = took.as_object().unwrap().values().next().unwrap();
    assert_eq!((&took["track"]["album_id"], &took["track"]["disc"], &took["track"]["album"], &took["album"]["id"], &took["album"]["n"]), (&json!(main), &json!(12), &json!(BOX), &json!(main), &json!(ALL)));

    // 更正整套：每一片一起改，只算一項，一次復原
    let edited = async |set: Value| { let (code, v) = r.post("/api/edit", &json!({"kind": "album", "ids": [main], "set": set}).to_string()).await; assert_eq!(code, 200, "{v}"); v["batch"].clone() };
    let batch = edited(json!({"title": "改過的名稱", "year": 2018})).await;
    let one = async || r.json("/api/browse/albums").await.as_array().unwrap().iter().filter(|a| a["n"] == ALL).map(|a| (a["id"].as_i64().unwrap(), a["title"].as_str().unwrap().to_string(), a["year"].as_i64().unwrap())).collect::<Vec<_>>();
    assert_eq!(one().await, [(main, "改過的名稱".to_string(), 2018)]);
    assert_eq!(r.json("/api/edit").await.as_array().unwrap().len(), 2);
    let undo = r.json("/api/edit/undo").await;
    assert_eq!((&undo[0]["n"], &undo[0]["name"]), (&json!(1), &json!("改過的名稱")));
    let (code, v) = r.post("/api/edit/undo", &json!({"batch": batch}).to_string()).await;
    assert_eq!((code, &v["done"], &v["skipped"]), (200, &json!(1), &json!(0)));
    assert_eq!(one().await, [(main, BOX.to_string(), 2017)]);

    // 換成版本，按復原就回來；手機不能改
    let (code, v) = r.post("/api/editions", &json!({"do": "tabs", "ids": [main]}).to_string()).await;
    assert!(code == 200 && one().await.is_empty(), "{v}");
    let back = json!({"do": "back", "ids": [v["back"]]}).to_string();
    assert_eq!(r.post("/api/editions", &back).await.0, 200);
    assert_eq!(one().await, [(main, BOX.to_string(), 2017)]);
    assert_eq!(r.post("/api/editions", &back).await.0, 400, "只能復原一次");
    assert!(ask(&port, "POST", "/api/editions", &format!("Cookie: {cookie}\r\n"), &back).await.starts_with("HTTP/1.1 40"));
    r.stop().await;
}

/// 假的檔案總管。
struct Shown;

impl rondo_core::shell::Shell for Shown {
    fn pick_folder(&self) -> Option<PathBuf> {
        None
    }
    fn save_as(&self, _: &str) -> Option<PathBuf> {
        None
    }
    fn reveal(&self, _: &std::path::Path) {}
}

/// 只差一點的地方也看整套：電台的第一首、製作人員、開啟檔案位置、「播完這張」；專輯數每個地方都一樣。
#[tokio::test]
async fn small_places_see_every_disc() {
    let p = Place::new();
    p.plain("別的", "別的", 6);
    for n in 1..=2 {
        p.plain(&format!("空/空 CD{n}"), "空", n + 7);
    }
    // 第一片的最後一首長一點，才來得及在它播完之前設好睡眠定時
    wav(&common::at(&p.root, "套裝/[LACA-001] 海/03.wav"), 4.0, 13, &[("title", "星の歌丙"), ("album", "海"), ("artist", "歌手"), ("albumartist", "歌手"), ("disc", "1"), ("track", "3")]);
    p.scan(true);
    let db = p.db();
    let main = albums(&db).iter().find(|a| a["title"] == "海").unwrap()["id"].as_i64().unwrap();
    let discs = discs::whole(&db, main).unwrap();
    let skip = tidy::report(&db, false).unwrap()["split"].as_array().unwrap().iter().find(|g| g["albums"][0]["title"] == "空").unwrap()["key"].clone();
    // 先做完開啟時的整理，下面改的才不會被重建蓋掉
    lib::refresh(&mut p.db(), &p.roots()).unwrap();
    // 第一片都很短，作曲的人只寫在第二片
    db.execute("UPDATE tracks SET dur=100 WHERE album_id<>?", [main]).unwrap();
    db.execute("INSERT INTO credits SELECT t.id,(SELECT MIN(id) FROM people),'composer',NULL,1 FROM tracks t WHERE t.album_id=?", [discs[1]]).unwrap();
    db.execute("INSERT INTO x_item(kind,key,state,ref,by,data,due) SELECT 'album',key,'ok','r','auto',?,9e18 FROM albums WHERE id=?", params![json!({"staff": [{"role": "composer", "name": "別的寫法"}, {"role": "mix", "name": "混音的人"}]}).to_string(), main]).unwrap();
    let Some(r) = server::Rig::new(&p.data, None).await else { return };
    let of = |id: i64| db.query_row("SELECT album_id FROM tracks WHERE id=?", [id], |r| r.get::<_, i64>(0)).unwrap();

    assert_eq!(r.post("/api/do/radio", &json!({"album": main}).to_string()).await.0, 200);
    assert!(discs[1..].contains(&of(r.app.player.queue().0[0])), "電台的第一首從整套裡選");
    assert_eq!(r.json(&format!("/api/ext/album/{main}")).await["staff"].as_array().unwrap().iter().map(|g| g["role"].as_str().unwrap().to_string()).collect::<Vec<_>>(), ["mix"], "有一片寫了作曲，就以音樂庫的為準");

    // 專輯數：設定頁、問題報告、備份
    let out = p.data.join("備份在這");
    fs::create_dir_all(&out).unwrap();
    let file = r.post("/api/backup", &json!({"dir": out}).to_string()).await.1["path"].clone();
    let count = r.json("/api/settings").await["albums"].clone();
    assert_eq!((&count, &r.post("/api/backup/check", &json!({"path": file}).to_string()).await.1["detail"]["albums"]), (&json!(3), &json!(3)));
    assert!(r.json("/api/report").await["text"].as_str().unwrap().contains("專輯：3\n"));

    // 忽略之後不自動排，放回來馬上又排好
    let two = async || r.json("/api/browse/albums").await.as_array().unwrap().iter().filter(|a| a["title"] == "空").count();
    for (on, want) in [(true, 2), (false, 1)] {
        assert_eq!(r.post("/api/tidy", &json!({"do": "skip", "kind": "split", "key": skip, "on": on}).to_string()).await.0, 200);
        assert_eq!(two().await, want, "{on}");
    }

    // 播完這張：第一片的最後一首播完，接著播第二片
    let last = lib::album_ids(&db, main).unwrap()[2];
    assert_eq!(r.post("/api/do/play", &json!({"album": main, "start": last}).to_string()).await.0, 200);
    assert_eq!(r.post("/api/do/sleep", r#"{"mode":"album"}"#).await.0, 200);
    assert_eq!(r.app.player.queue().1, 2);
    server::until("接著播第二片", async || r.app.player.queue().1 > 2).await;

    // 開啟檔案位置：每一片各在哪裡都列出來
    assert!(r.app.shell.set(Box::new(Shown)).is_ok());
    assert_eq!(r.post("/api/reveal", &json!({"album": main}).to_string()).await.1["choose"].as_array().unwrap().len(), 4);
    r.stop().await;
}

/// 自己取的片名：只改那一片，搬家、改名、重掃、換成版本再換回來都還在，復原與清空就回到檔案寫的。
#[tokio::test]
async fn a_disc_can_be_given_a_name() {
    let p = Place::new();
    // 沒寫碟號，每一片在自己的專輯裡都是第 1 片：改一片不能連別片一起改；另一張全在同一個資料夾
    for n in 1..=3 {
        p.plain(&format!("空/空 CD{n} {}編", ["甲", "乙", "丙"][n as usize - 1]), "空", n + 4);
        p.put(&format!("森/Disc {n} {}篇", ["子", "丑", "寅"][n as usize - 1]), "森", n + 7, &n.to_string());
    }
    p.scan(true);
    lib::refresh(&mut p.db(), &p.roots()).unwrap();
    let Some(r) = server::Rig::new(&p.data, None).await else { return };
    let (sky, wood) = { let all = albums(&p.db()); let id = |t: &str| all.iter().find(|a| a["title"] == t).unwrap()["id"].as_i64().unwrap(); (id("空"), id("森")) };
    let names = async |id: i64| r.json(&format!("/api/editions/{id}")).await["discs"].as_array().unwrap().iter().map(|d| d["name"].as_str().unwrap_or("-").to_string()).collect::<Vec<_>>().join(",");
    let rename = async |id: i64, no: usize, to: Value| {
        let x = r.json(&format!("/api/editions/{id}")).await["parts"][no - 1].clone();
        assert_eq!(x["no"], no);
        r.post("/api/edit", &json!({"kind": "album", "ids": [x["id"]], "set": {x["field"].as_str().unwrap(): to}}).to_string()).await
    };
    for (id, was, want) in [(sky, "甲編,乙編,丙編", "甲編,自己取的,丙編"), (wood, "子篇,丑篇,寅篇", "子篇,自己取的,寅篇")] {
        assert_eq!(names(id).await, was);
        let (code, v) = rename(id, 2, json!("  自己取的 ")).await;
        assert_eq!((code, names(id).await.as_str()), (200, want));
        assert_eq!(r.json(&format!("/api/editions/{id}")).await["parts"][1]["original"], was.split(',').nth(1).unwrap());
        // 復原，再改一次，清空
        assert_eq!(r.post("/api/edit/undo", &json!({"batch": v["batch"]}).to_string()).await.1["done"], 1);
        assert_eq!(names(id).await, was);
        assert_eq!((rename(id, 2, json!("自己取的")).await.0, names(id).await.as_str()), (200, want));
        assert_eq!((rename(id, 2, Value::Null).await.0, names(id).await.as_str()), (200, was));
        assert_eq!((rename(id, 2, json!("自己取的")).await.0, names(id).await.as_str()), (200, want));
    }
    // 兩片取一樣的名字，更正過的資料裡各列一次；不是片名的欄位照舊擋住
    assert_eq!(rename(sky, 3, json!("自己取的")).await.0, 200);
    let edits = r.json("/api/edit").await.as_array().unwrap().iter().filter(|e| e["value"] == "自己取的").map(|e| e["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(edits.iter().filter(|n| *n == "空").count(), 2, "{edits:?}");
    for bad in ["part:", "part:00", "part:01", "part:+1", "part:99999", "part:a", "part"] {
        assert_eq!(r.post("/api/edit", &json!({"kind": "album", "ids": [sky], "set": {bad: "x"}}).to_string()).await.0, 400, "{bad}");
    }
    // 碟號可以更正成 0，那一片也取得了名字
    assert_eq!(r.post("/api/edit", &json!({"kind": "album", "ids": [sky], "set": {"part:0": "零"}}).to_string()).await.0, 200);
    assert_eq!(r.post("/api/edit", &json!({"kind": "album", "ids": [sky], "set": {"part:0": null}}).to_string()).await.0, 200);
    assert_ne!(rename(sky, 1, json!("")).await.0, 200);
    assert_ne!(rename(sky, 1, json!("長".repeat(501))).await.0, 200);
    r.stop().await;

    // 歌與檔案都沒動；改資料夾名稱、整套搬走、整個重建、改成版本再改回來，都還在
    let (mut db, see) = (p.db(), |db: &Connection, t: &str| whose(db, albums(db).iter().find(|a| a["title"] == t).unwrap()["id"].as_i64().unwrap()).into_iter().map(|x| x.2.unwrap_or_default()).collect::<Vec<_>>().join(","));
    let both = |db: &Connection| (see(db, "空"), see(db, "森"));
    let want = ("甲編,自己取的,自己取的".to_string(), "子篇,自己取的,寅篇".to_string());
    assert_eq!(both(&db), want);
    common::mv(&p.root.join("空/空 CD2 乙編"), &p.root.join("空/空 CD2 改過"));
    p.scan(false);
    assert_eq!(both(&db), want, "改一片的資料夾");
    common::mv(&p.root.join("空"), &p.root.join("換個地方"));
    common::mv(&p.root.join("森"), &p.root.join("森林"));
    p.scan(false);
    assert_eq!(both(&db), want, "整套搬走");
    p.scan(true);
    assert_eq!(both(&db), want, "重建");
    let main = albums(&db).iter().find(|a| a["title"] == "空").unwrap()["id"].as_i64().unwrap();
    for what in ["tabs", "box", "apart", "auto"] {
        editions::change(&mut db, what, &[main]).unwrap();
    }
    assert_eq!(both(&db), want, "換來換去");
    let every = discs::whole(&db, main).unwrap();
    p.redo(tidy::join(&mut db, &every).unwrap());
    p.redo(tidy::part(&mut db, main).unwrap());
    editions::change(&mut db, "auto", &[main]).unwrap();
    assert_eq!(both(&db), want, "合成一張再拆開");
    // 匯出帶得走
    let out = p.data.join("匯出");
    fs::create_dir_all(&out).unwrap();
    let file = rondo_core::export::export(&p.data, &out).unwrap();
    let all = walk(&file).into_iter().filter_map(|f| fs::read_to_string(f).ok()).collect::<String>();
    assert!(all.matches("part:").count() >= 3 && all.contains("自己取的"));
}

/// 人物頁的「飾演」列的專輯，名稱與年份和別的地方一樣是整套的，不是第一片自己的。
#[test]
fn roles_name_the_whole_set() {
    let p = Place::new();
    for (n, more, year) in [(1, " 本編", ""), (2, " 特典CD", "2017")] {
        wav(&common::at(&p.root, &format!("空/{n}/01.wav")), 0.5 + n as f64 / 10.0, n, &[("title", WORD[n as usize]), ("album", &format!("空 Disc {n}{more}")), ("artist", "星野そら (CV.甲野一)"), ("albumartist", "歌手"), ("disc", &n.to_string()), ("date", year)]);
    }
    p.scan(true);
    let (path, db) = (p.data.join("library.db"), p.db());
    let all = albums(&db);
    let whole = all.iter().find(|a| a["title"] == "空" && a["n"] == 2).unwrap();
    let ext = rondo_core::ext::Ext::open(&path, &p.data.join("covers"), std::sync::Arc::new(rondo_core::db::Db::open(path.clone()).unwrap()), std::sync::Arc::new(rondo_core::ext::net::Nowhere), 0.0, false).unwrap();
    let v = ext.person_view(ids(&db, "SELECT id FROM people WHERE name='甲野一'")[0]).unwrap().unwrap();
    assert_eq!(v["roles"][0]["albums"], json!([{"id": whole["id"], "title": "空", "year": 2017}]));
}

/// 自己取的片名跟著歌：合成一張、拆回各片都不會跑到別片，也不會不見。
#[test]
fn a_given_name_follows_when_joined_and_split() {
    let p = Place::new();
    for n in 1..=3 {
        p.plain(&format!("空/空 CD{n}"), "空", n + 4);
    }
    // 第三片最多首：改成版本時是主要版本，合成一張時排在最前面選
    wav(&common::at(&p.root, "空/空 CD3/04.wav"), 0.5, 99, &[("title", "風の歌丁"), ("album", "空"), ("artist", "歌手"), ("albumartist", "歌手"), ("track", "4")]);
    p.scan(true);
    let mut db = p.db();
    let sky = |db: &Connection| albums(db).iter().find(|a| a["title"] == "空").unwrap()["id"].as_i64().unwrap();
    // 每一片：第幾片、那一片的歌、片名
    let see = |db: &Connection| {
        let (id, songs) = (sky(db), page(db, sky(db)));
        whose(db, id).into_iter().map(|x| (songs.iter().find(|s| s.0 == x.0).unwrap().1.chars().next().unwrap(), x.2.unwrap_or_default())).collect::<Vec<_>>()
    };
    let name = |db: &mut Connection, no: i64, to: Value| {
        let part = editions::view(db, sky(db)).unwrap().unwrap()["parts"].as_array().unwrap().iter().find(|x| x["no"] == no).unwrap().clone();
        p.redo(edit::set(db, "album", &[part["id"].as_i64().unwrap()], json!({part["field"].as_str().unwrap(): to}).as_object().unwrap()).unwrap());
    };
    let songs: Vec<char> = (5..=7).map(|n| WORD[n - 1].chars().next().unwrap()).collect();
    let want = |names: [&str; 3]| songs.iter().copied().zip(names.map(String::from)).collect::<Vec<_>>();
    let every = discs::whole(&db, sky(&db)).unwrap();
    name(&mut db, 3, json!("丙"));
    assert_eq!(see(&db), want(["", "", "丙"]));
    editions::change(&mut db, "tabs", &every).unwrap();
    let tabs: Vec<i64> = editions::view(&db, sky(&db)).unwrap().unwrap()["list"].as_array().unwrap().iter().map(|x| x["id"].as_i64().unwrap()).collect();
    assert_eq!(tabs[0], every[2], "最多首的在前");
    p.redo(tidy::join(&mut db, &tabs).unwrap());
    assert_eq!(see(&db), want(["", "", "丙"]), "合成一張");
    // 合成一張之後才取的、才改的
    name(&mut db, 1, json!("甲"));
    name(&mut db, 3, json!("丁"));
    assert_eq!(see(&db), want(["甲", "", "丁"]));
    p.scan(true);
    let one = sky(&db);
    p.redo(tidy::part(&mut db, one).unwrap());
    editions::change(&mut db, "auto", &every).unwrap();
    assert_eq!(see(&db), want(["甲", "", "丁"]), "拆回各片，再排成多片");
    // 排成多片時直接合成一張，再拆一次
    p.redo(tidy::join(&mut db, &every).unwrap());
    assert_eq!(see(&db), want(["甲", "", "丁"]));
    let one = sky(&db);
    p.redo(tidy::part(&mut db, one).unwrap());
    editions::change(&mut db, "auto", &every).unwrap();
    assert_eq!(see(&db), want(["甲", "", "丁"]));
}

/// 資料夾裡的每個檔案。
fn walk(at: &std::path::Path) -> Vec<PathBuf> {
    if at.is_file() {
        return vec![at.into()];
    }
    fs::read_dir(at).unwrap().flat_map(|e| walk(&e.unwrap().path())).collect()
}

async fn ask(port: &Value, method: &str, path: &str, extra: &str, body: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::TcpStream::connect(format!("127.0.0.1:{port}")).await.unwrap();
    s.write_all(format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
    let mut out = Vec::new();
    s.read_to_end(&mut out).await.unwrap();
    String::from_utf8_lossy(&out).into_owned()
}

/// 自己排的一套，各片名稱不同：搜尋、智慧清單、排序、睡眠定時都算同一張。
#[test]
fn a_set_with_different_names_is_still_one() {
    let sea = |n: i64| Cd { dir: format!("海 {n}"), album: ["海", "海 特典CD", "海 おまけ"][n as usize - 1].into(), ..cd(n) };
    let (_t, mut db) = library(&[sea(1), sea(2), sea(3), Cd { dir: "海辺".into(), album: "海".into(), by: "別人".into(), artist: "別人".into(), songs: song(&["波", "砂"]), ..cd(1) }]);
    let all = ids(&db, "SELECT id FROM albums WHERE artist<>'別人' ORDER BY id");
    editions::change(&mut db, "merge", &all).unwrap();
    editions::change(&mut db, "box", &all[..1]).unwrap();
    let whole = lib::album_ids(&db, all[0]).unwrap();
    assert_eq!((list(&db), whole.len()), (vec![("海".into(), 2), ("海".into(), 69)], 69));
    let rule = |f: &str, op: &str, v: &str| rondo_core::rule::run(&db, &rondo_core::rule::Rule::parse(&json!({"rules": [{"f": f, "op": op, "v": v}, {"f": "person", "op": "is", "v": "星空学園", "role": "any"}], "sort": "album"})).unwrap(), 1).unwrap();
    assert_eq!((rule("album", "has", "海"), rule("album", "is", "海").len(), rule("album", "is", "海 特典CD").len()), (whole.clone(), 12, 14), "有專輯自己就叫這個名稱的，是那幾張，和 0.8.0 相同");
    assert_eq!(rondo_core::rule::options(&db, "album", "海").unwrap(), [json!({"v": "海 おまけ", "name": "海 おまけ", "n": 43}), json!({"v": "海", "name": "海", "n": 14}), json!({"v": "海 特典CD", "name": "海 特典CD", "n": 14})]);
    let x = rondo_core::search::Index::build(&db).unwrap();
    let find = |q: &str| x.find(&db, q).unwrap()["albums"].as_array().unwrap().iter().map(|a| (a["id"].as_i64().unwrap(), a["title"].as_str().unwrap().to_string(), a["n"].as_i64().unwrap())).collect::<Vec<_>>();
    assert_eq!(find("おまけ"), [(all[0], "海".to_string(), 69)], "其中一片的名稱也找得到");
    assert_eq!(find("海").iter().filter(|a| a.0 == all[0]).count(), 1);
    let rest: f64 = (2..=3).flat_map(songs).chain(songs(1).into_iter().skip(1)).map(|s| s.1).sum();
    assert!((lib::album_rest(&db, &whole).unwrap() - rest).abs() < 0.01, "「播完這張」是整套");
}

/// 隨便組合、隨便按：不管排成什麼樣子，每一首歌都剛好在一個地方看得到，重建後相同，每一步都能復原。
#[test]
fn no_song_is_ever_lost() {
    let rounds: u64 = std::env::var("ROUNDS").ok().and_then(|r| r.parse().ok()).unwrap_or(25);
    let first: u64 = std::env::var("FIRST").ok().and_then(|r| r.parse().ok()).unwrap_or(0);
    for seed in first..first + rounds {
        let mut r = fastrand::Rng::with_seed(seed);
        let mut dirs = BTreeSet::new();
        let all: Vec<Cd> = (0..r.i64(4..14)).filter_map(|i| {
            let (n, group) = (r.i64(1..=5), ["海", "海 (初回限定盤)", "海 Disc 2 特典CD", "空"][r.usize(0..4)]);
            let dir = match r.u8(0..6) { 0 => format!("{group} CD{n}"), 1 => format!("{group}/{n}"), 2 => format!("[LACA-{}] {group}", 39500 + n), 3 => format!("{i}/{group}"), 4 => format!("{group} {i}"), _ => group.into() };
            let who = ["甲", "甲", "甲", "乙"][r.usize(0..4)];
            dirs.insert(dir.clone()).then(|| Cd { dir, album: group.into(), by: if r.bool() { who.into() } else { String::new() }, artist: who.into(), disc: r.bool().then_some(n), lost: r.usize(0..12) / 11, code: r.bool().then(|| code(n)), mb: (r.u8(0..5) == 0).then(|| "0a1b2c3d-0000-4000-8000-000000000001".into()),
                year: [2017, 2017, 2017, 2018, 0][r.usize(0..5)], rate: [44100, 96000][r.usize(0..2)], songs: songs(r.i64(1..=5)).into_iter().take(r.usize(1..5)).collect() })
        }).collect();
        let (t, mut db) = library(&all);
        let total: Vec<i64> = ids(&db, "SELECT id FROM tracks ORDER BY id");
        let check = |db: &Connection, what: &str| {
            let mut seen = Vec::new();
            for a in albums(db) {
                let v = editions::view(db, a["id"].as_i64().unwrap()).unwrap().unwrap();
                for x in v["list"].as_array().unwrap() {
                    let page = lib::album(db, x["id"].as_i64().unwrap()).unwrap().unwrap();
                    let mine: Vec<i64> = page["tracks"].as_array().unwrap().iter().map(|t| t["id"].as_i64().unwrap()).collect();
                    assert_eq!((page["n"].as_i64(), x["n"].as_i64(), lib::album_ids(db, x["id"].as_i64().unwrap()).unwrap()), (Some(mine.len() as i64), Some(mine.len() as i64), mine.clone()), "{seed} {what}");
                    // 每一首都說得出自己在這一張、第幾片，照順序
                    assert!(page["tracks"].as_array().unwrap().iter().all(|t| t["album_id"] == page["id"] && t["album"] == page["title"]), "{seed} {what}");
                    assert!(page["tracks"].as_array().unwrap().windows(2).all(|w| w[0]["disc"].as_i64() <= w[1]["disc"].as_i64()), "{seed} {what}");
                    seen.extend(mine);
                }
            }
            seen.sort_unstable();
            assert_eq!(seen, total, "{seed} {what}");
        };
        check(&db, "一開始");
        // 和多片套裝歸成版本的，每一首在清單上的那一張裡都有
        for (id, main) in editions::hidden(&db).unwrap() {
            let names = |id| page(&db, id).into_iter().map(|t| t.1).collect::<BTreeSet<_>>();
            let set = [id, main].iter().any(|i| discs::whole(&db, *i).unwrap().len() > 1);
            assert!(!set || names(id).is_subset(&names(main)), "{seed}：{:?} 比 0.8.0 難找\n{all:?}", names(id).difference(&names(main)).collect::<Vec<_>>());
        }
        let mut steps = Vec::new();
        for _ in 0..12 {
            let every = raw(&db);
            let what = ["merge", "split", "main", "auto", "box", "tabs", "apart"][r.usize(0..7)];
            let some: Vec<i64> = (0..if what == "merge" { r.usize(2..5) } else { 1 }).map(|_| every[r.usize(0..every.len())]).collect::<BTreeSet<_>>().into_iter().collect();
            let was = dump(&db);
            let Ok(back) = editions::change(&mut db, what, &some) else { continue };
            check(&db, what);
            let now = dump(&db);
            index::rebuild(&mut db, &roots(&t)).unwrap();
            assert_eq!(dump(&db), now, "{seed} {what} 重建");
            steps.push((was, back));
            if r.u8(0..3) == 0 {
                let (was, back) = steps.pop().unwrap();
                editions::undo(&mut db, &back).unwrap();
                assert_eq!(dump(&db), was, "{seed} {what} 復原");
                check(&db, "復原");
            }
        }
        // 一步一步退回最開始
        for (was, back) in steps.iter().rev() {
            editions::undo(&mut db, back).unwrap();
            assert_eq!(&dump(&db), was, "{seed} 全部復原");
        }
    }
}
