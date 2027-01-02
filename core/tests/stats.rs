//! 聽歌統計與讀音：用自製的音檔與資料。
mod common;
use common::{has_ffmpeg, make};
use rondo_core::{library as lib, romaji, stats};
use serde_json::{json, Value};
use std::path::Path;

fn library(dir: &Path, files: &[(&str, Value)]) -> rusqlite::Connection {
    let path = dir.join("library.db");
    let mut db = lib::connect(&path).unwrap();
    for (p, t) in files {
        db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", [*p, &t.to_string()]).unwrap();
    }
    lib::rebuild(&mut db, &[]).unwrap();
    db
}

fn song(title: &str, artist: &[&str], composer: &str, album: &str) -> Value {
    json!({"ok": true, "dur": 100.0, "title": title, "artist": artist, "composer": [composer], "album": album, "albumartist": [artist[0]]})
}

fn play(db: &rusqlite::Connection, path: &str, at: &[f64]) {
    for a in at {
        db.execute("INSERT INTO plays VALUES(?,?)", rusqlite::params![path, a]).unwrap();
    }
}

fn names(v: &Value, k: &str) -> Vec<String> {
    v.as_array().unwrap().iter().map(|x| format!("{} {}", x[k].as_str().unwrap(), x["hits"])).collect()
}

#[test]
fn counts_only_what_was_heard_in_the_span() {
    let tmp = tempfile::tempdir().unwrap();
    let db = library(tmp.path(), &[("/甲/1.flac", song("一", &["甲野", "乙川"], "丙山", "專輯甲")), ("/甲/2.flac", song("二", &["甲野"], "甲野", "專輯甲")), ("/乙/1.flac", song("一", &["丁田"], "丙山", "專輯乙"))]);
    play(&db, "/甲/1.flac", &[99.9, 100.0, 150.0, 200.0]);
    play(&db, "/甲/2.flac", &[120.0]);
    play(&db, "/乙/1.flac", &[130.0, 140.0, 141.0]);
    play(&db, "/已經刪掉.flac", &[110.0; 9]);
    let v = stats::stats(&db, 100.0, 200.0).unwrap();
    // 開始的那一刻算，結束的那一刻不算；不在音樂庫裡的不算
    assert_eq!((v["n"].clone(), v["songs"].clone(), v["dur"].clone()), (json!(6), json!(3), json!(600.0)));
    assert_eq!((v["first"].clone(), v["last"].clone()), (json!(99.9), json!(200.0)));
    assert_eq!(names(&v["tracks"], "title"), ["一 3", "一 2", "二 1"]);
    // 次數相同時，最近聽的在前；同名的歌分開算
    assert_eq!(names(&v["albums"], "title"), ["專輯甲 3", "專輯乙 3"]);
    assert_eq!(names(&v["people"], "name"), ["甲野 3", "丁田 3", "乙川 2"]);
    assert_eq!(names(&v["composers"], "name"), ["丙山 5", "甲野 1"]);
    let v = stats::stats(&db, 300.0, 400.0).unwrap();
    assert_eq!((v["n"].clone(), v["tracks"].clone(), v["last"].clone()), (json!(0), json!([]), json!(200.0)));
    assert_eq!(stats::stats(&db, f64::MIN, f64::MAX).unwrap()["n"], 8);
}

/// 最常聽的作品、第一次聽到的人，和前一段的比較。沒有更早的紀錄時不說誰是第一次、也不比。
#[test]
fn works_new_people_and_the_time_before() {
    let tmp = tempfile::tempdir().unwrap();
    let anime = |t: &str, who: &str, album: &str| song(t, &[who], "丙山", album);
    let db = library(tmp.path(), &[
        ("/1.flac", anime("一", "甲野", "TVアニメ「星の庭」オープニングテーマ")), ("/2.flac", anime("TVアニメ「星の庭」より 二", "乙川", "TVアニメ「星の庭」サウンドトラック")),
        ("/3.flac", anime("三", "丁田", "TVアニメ「海の家」主題歌")), ("/4.flac", anime("四", "戊井", "ただのアルバム")), ("/5.flac", anime("五", "己田", "ただのアルバム2"))]);
    db.execute_batch(rondo_core::playlist::SCHEMA).unwrap();
    db.execute_batch(rondo_core::brought::SCHEMA).unwrap();
    db.execute("INSERT INTO pl_heard(batch,path,n) VALUES(1,'/5.flac',9)", []).unwrap();
    play(&db, "/1.flac", &[50.0, 110.0, 120.0]);
    play(&db, "/2.flac", &[130.0]);
    play(&db, "/3.flac", &[60.0, 70.0, 140.0]);
    play(&db, "/4.flac", &[150.0, 160.0]);
    play(&db, "/5.flac", &[170.0]);
    let all = rondo_core::works::all(&db).unwrap();
    let v = stats::full(&db, 100.0, 200.0, Some((0.0, 65.0)), &all).unwrap();
    assert_eq!(names(&v["works"], "title"), ["星の庭 3", "海の家 1"], "{}", v["works"]);
    assert_eq!(names(&v["fresh"], "name"), ["戊井 2", "乙川 1"], "以前聽過的、搬來的次數裡有的都不算");
    assert_eq!((v["before"].clone(), v["n"].clone()), (json!(2), json!(7)));
    let v = stats::full(&db, 0.0, 200.0, Some((-100.0, 0.0)), &all).unwrap();
    assert_eq!((v["fresh"].clone(), v["before"].clone()), (json!([]), Value::Null));
}

#[test]
fn an_empty_history_is_fine() {
    let tmp = tempfile::tempdir().unwrap();
    let v = stats::stats(&library(tmp.path(), &[]), f64::MIN, f64::MAX).unwrap();
    assert_eq!((v["n"].clone(), v["dur"].clone(), v["first"].clone(), v["people"].clone()), (json!(0), json!(0.0), Value::Null, json!([])));
}

/// 真的音檔：排序欄位讀得到，檔案內容不變；沒有讀音的留空；改過的檔案會重讀。
#[test]
fn readings_come_from_tags_and_known_names_only() {
    if !has_ffmpeg() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("音樂");
    let base = [("artist", "梶浦由記"), ("album", "歴史")];
    let tags = |more: &[(&'static str, &'static str)]| [&base[..], more].concat();
    make(&root.join("a/1.flac"), 0.3, 300, &tags(&[("title", "紅蓮"), ("TITLESORT", "ぐれん"), ("ARTISTSORT", "Kajiura, Yuki"), ("ALBUMSORT", "れきし")]));
    make(&root.join("a/2.mp3"), 0.3, 400, &tags(&[("title", "蒼穹"), ("title-sort", "そうきゅう"), ("artist-sort", "カジウラ ユキ")]));
    make(&root.join("a/3.m4a"), 0.3, 500, &tags(&[("title", "漢字"), ("composer", "かんじ")]));
    // ffmpeg 不會寫 m4a 的排序欄位：把作曲那一格改名成曲名的排序
    let m4a = root.join("a/3.m4a");
    let mut b = std::fs::read(&m4a).unwrap();
    let at = b.windows(4).position(|w| w == b"\xa9wrt").unwrap();
    b[at..at + 4].copy_from_slice(b"sonm");
    std::fs::write(&m4a, b).unwrap();
    make(&root.join("a/4.ogg"), 0.3, 500, &tags(&[("title", "読めない")]));
    make(&root.join("a/5.flac"), 0.3, 500, &tags(&[("title", "ひかり")]));
    let bytes = || ["1.flac", "2.mp3", "3.m4a", "4.ogg", "5.flac"].map(|n| std::fs::read(root.join("a").join(n)).unwrap());
    let before = bytes();
    let db_path = tmp.path().join("library.db");
    lib::scan(&db_path, tmp.path(), &[root.to_string_lossy().into_owned()], &|_, _, _| {}, None).unwrap();
    assert_eq!(romaji::fill(&db_path, &|| true).unwrap(), 0, "要停就停");
    assert_eq!(romaji::fill(&db_path, &|| false).unwrap(), 5);
    assert_eq!(romaji::fill(&db_path, &|| false).unwrap(), 0, "讀過的不再讀");
    assert_eq!(bytes(), before, "音檔不能變");
    let db = lib::connect(&db_path).unwrap();
    let id = |sql: &str| db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    let r = romaji::readings(&db).unwrap();
    let track = |t: &str| r.tracks.get(&id(&format!("SELECT id FROM tracks WHERE title='{t}'"))).cloned().unwrap_or_default();
    assert_eq!(track("紅蓮"), [romaji::key("guren")]);
    assert_eq!(track("蒼穹"), [romaji::key("soukyuu")]);
    assert_eq!(track("漢字"), [romaji::key("kanji")]);
    assert_eq!(track("ひかり"), ["hikari"]);
    assert!(track("読めない").is_empty(), "漢字不猜");
    assert_eq!(r.albums[&id("SELECT id FROM albums")], [romaji::key("rekishi")]);
    let who = &r.people[&id("SELECT id FROM people WHERE name='梶浦由記'")];
    for q in ["kajiura", "yuki kajiura", "Kaziura Yuuki", "かじうら"] {
        assert!(who.iter().any(|k| k.starts_with(&romaji::key(q))), "{q} {who:?}");
    }
    // 線上資料已有的寫法
    db.execute("DELETE FROM yomi", []).unwrap();
    assert!(!romaji::readings(&db).unwrap().people.contains_key(&id("SELECT id FROM people WHERE name='梶浦由記'")));
    db.execute("INSERT INTO x_item(kind,key,state,data) SELECT 'person',key,'ok',? FROM people WHERE name='梶浦由記'", [json!({"name": "梶浦由記", "sort": "Kajiura, Yuki", "aliases": ["FictionJunction"]}).to_string()]).unwrap();
    let r = romaji::readings(&db).unwrap();
    assert_eq!(r.people[&id("SELECT id FROM people WHERE name='梶浦由記'")], ["kaziurayuki".to_string(), "yukikaziura".into(), romaji::key("FictionJunction")]);
}
