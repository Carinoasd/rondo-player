//! 作品總覽：從專輯與曲名認作品、搜尋、照年份播放。題目在 `coverage/overview.json`，寫程式之前就定好，不照結果改。
#[path = "common/mod.rs"]
mod common;
#[path = "common/server.rs"]
mod server;
use rondo_core::ext::judge::tkey;
use rondo_core::library as lib;
use rondo_core::radio::Seed;
use rondo_core::rule::Rule;
use rondo_core::search::Index;
use rondo_core::{playlist, works};
use rusqlite::Connection;
use serde_json::{json, Value};
use server::{until, Rig};
use std::path::Path;

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

fn add(db: &Connection, path: &str, t: &Value) {
    let mut all = json!({"ok": true, "artist": ["歌手"], "track": 1, "disc": 1, "dur": 200, "rate": 44100, "bits": 16});
    all.as_object_mut().unwrap().extend(t.as_object().unwrap().clone());
    db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (path, all.to_string())).unwrap();
}

/// 題目裡的專輯各兩首，歌各自是一張單曲。
fn library() -> (Connection, Value) {
    let v: Value = serde_json::from_str(include_str!("coverage/overview.json")).unwrap();
    let mut db = lib::connect(&tempfile::tempdir().unwrap().keep().join("library.db")).unwrap();
    for (i, a) in v["albums"].as_array().unwrap().iter().enumerate() {
        for n in 1..=2 {
            add(&db, &format!("/專輯/{i}/{n}.flac"), &json!({"title": format!("第 {n} 首"), "album": a["title"], "albumartist": [a["artist"]], "artist": [a["artist"]], "year": a["year"], "track": n}));
        }
    }
    for (i, t) in v["songs"].as_array().unwrap().iter().enumerate() {
        add(&db, &format!("/歌/{i}/1.flac"), &json!({"title": t["title"], "album": format!("單曲 {i}"), "artist": [t["artist"]]}));
    }
    lib::rebuild(&mut db, &[]).unwrap();
    (db, v)
}

#[test]
fn only_what_the_titles_say() {
    let (db, v) = library();
    let all = works::all(&db).unwrap();
    let (mut wrong, mut missed) = (Vec::new(), Vec::new());
    for (kind, table) in [("albums", "albums"), ("songs", "tracks")] {
        for x in v[kind].as_array().unwrap() {
            let ids = lib::ids(&db, &format!("SELECT id FROM {table} WHERE title=?"), vec![s(x, "title").to_string().into()]).unwrap();
            assert!(!ids.is_empty(), "{x}");
            let got: Vec<&str> = all.iter().filter(|w| ids.iter().any(|i| if kind == "albums" { &w.albums } else { &w.songs }.contains(i))).map(|w| w.name.as_str()).collect();
            let want = tkey(s(x, "work"));
            wrong.extend(got.iter().filter(|g| tkey(g) != want).map(|g| format!("{} → {g}", s(x, "title"))));
            if !want.is_empty() && got.is_empty() {
                missed.push(s(x, "title"));
            }
        }
    }
    println!("認出 {} 部，沒認出：{missed:#?}", all.len());
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn finds_works_by_what_people_type() {
    let (db, v) = library();
    let x = Index::build(&db).unwrap();
    let find = |q: &str| -> Vec<String> { x.find(&db, q).unwrap()["works"].as_array().unwrap().iter().take(5).map(|w| s(w, "title").to_string()).collect() };
    let asked = v["find"].as_array().unwrap();
    let miss: Vec<String> = asked.iter().filter(|q| !find(s(q, "q")).iter().any(|g| tkey(g) == tkey(s(q, "want")))).map(|q| format!("{}：{:?}", s(q, "q"), find(s(q, "q")))).collect();
    println!("前五名 {} / {}，沒找到：{miss:#?}", asked.len() - miss.len(), asked.len());
    let wrong: Vec<String> = v["none"].as_array().unwrap().iter().map(|q| q.as_str().unwrap()).filter(|q| !find(q).is_empty()).map(|q| format!("{q}：{:?}", find(q))).collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert!(miss.len() * 20 <= asked.len(), "{miss:#?}");
}

/// 同一部作品：兩張不同年份的專輯、一張沒寫年份的、另一個版本，以及收在別張專輯的主題歌。
fn story(dir: &Path) {
    std::fs::create_dir_all(dir.join("covers")).unwrap();
    let mut db = lib::connect(&dir.join("library.db")).unwrap();
    for (folder, album, year, tracks) in [("新", "TVアニメ「星の庭」オリジナルサウンドトラック2", 2021, 2), ("舊", "TVアニメ「星の庭」オリジナルサウンドトラック", 2019, 3), ("無", "TVアニメ「星の庭」キャラクターソング", 0, 1), ("別", "TVアニメ「星の庭」オリジナルサウンドトラック2 (重製)", 2024, 2)] {
        for n in 1..=tracks {
            add(&db, &format!("/無/{folder}/{n}.flac"), &json!({"title": format!("{folder}{n}"), "album": album, "year": if year > 0 { json!(year) } else { Value::Null }, "track": n}));
        }
    }
    add(&db, "/無/單曲/1.flac", &json!({"title": "主題歌 (TVアニメ「星の庭」オープニングテーマ)", "album": "單曲", "year": 2020}));
    add(&db, "/無/單曲/2.flac", &json!({"title": "B面", "album": "單曲", "year": 2020, "track": 2}));
    add(&db, "/無/單曲/3.flac", &json!({"title": "片尾 (映画「月の海」主題歌)", "album": "單曲", "year": 2020, "track": 3}));
    lib::rebuild(&mut db, &[]).unwrap();
}

/// 0.8.0 以前把「PSYCHO-PASS」切成「YCHO-PASS」。那時存下的清單條件與電台，名稱改對以後都要接得上。
#[test]
fn what_was_saved_under_a_cut_name_still_works() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("library.db");
    let mut db = lib::connect(&path).unwrap();
    for (i, (album, n)) in [("PSYCHO-PASS Complete Original Soundtrack", 2), ("THE 有頂天ホテル オリジナル・サウンドトラック", 1), ("Interstellar (Original Motion Picture Soundtrack)", 1), ("TVアニメ「星の庭」オリジナルサウンドトラック", 1), ("映画「THE 有頂天ホテル」オリジナル・サウンドトラック", 1)].iter().enumerate() {
        (1..=*n).for_each(|k| add(&db, &format!("/無/{i}/{k}.flac"), &json!({"title": format!("{i}-{k}"), "album": album, "year": 2015, "track": k})));
    }
    lib::rebuild(&mut db, &[]).unwrap();
    let titles = |ids: Vec<i64>| -> Vec<String> { let mut t: Vec<String> = lib::tracks_by_id(&db, &ids).unwrap().iter().map(|t| s(t, "title").to_string()).collect(); t.sort(); t };

    // 清單的條件：存著的一個字都不改，歌和以前一樣，顯示現在的名稱
    for (op, v, want, name) in [
        ("is", "YCHO-PASS", vec!["0-1", "0-2"], "PSYCHO-PASS"), ("is", "PSYCHO-PASS", vec!["0-1", "0-2"], "PSYCHO-PASS"), ("has", "ycho", vec!["0-1", "0-2"], ""),
        ("is", "Interstellar (Original Motion Picture", vec!["2-1"], "Interstellar"), ("has", "Interstellar (Original", vec!["2-1"], ""),
        ("is", "有頂天ホテル", vec!["1-1"], "THE 有頂天ホテル"), ("is", "THE 有頂天ホテル", vec!["1-1", "4-1"], "THE 有頂天ホテル"),
        ("not", "YCHO-PASS", vec!["1-1", "2-1", "3-1", "4-1"], "PSYCHO-PASS"), ("is", "星の庭", vec!["3-1"], "星の庭"), ("is", "YCHO", vec![], "YCHO"),
    ] {
        let rule = json!({"all": true, "rules": [{"f": "work", "op": op, "v": v}], "sort": "album", "desc": false, "limit": null});
        let id = playlist::create(&db, &format!("{op} {v}"), Some(&Rule::parse(&rule).unwrap()), None).unwrap();
        let page = playlist::view(&db, id).unwrap().unwrap();
        assert_eq!(titles(serde_json::from_value(page["ids"].clone()).unwrap()), want, "{op} {v}");
        assert_eq!((&page["rule"]["rules"][0]["v"], page["rule"]["rules"][0]["name"].as_str().unwrap_or_default()), (&json!(v), name));
    }

    // 電台存的是由名稱算出來的編號
    let seed = |name: &str| Seed::load(&json!({"work": works::number(&tkey(name))})).unwrap();
    for (was, now, want) in [("YCHO-PASS", "PSYCHO-PASS", vec!["0-1", "0-2"]), ("星の庭", "星の庭", vec!["3-1"])] {
        assert_eq!((seed(was).title(&db).unwrap().as_deref(), titles(seed(was).members(&db).unwrap())), (Some(now), want.into_iter().map(String::from).collect()));
    }
    assert!(seed("沒有").title(&db).unwrap().is_none());
}

#[tokio::test]
async fn a_work_plays_what_its_page_lists() {
    let tmp = tempfile::tempdir().unwrap();
    story(tmp.path());
    let Some(r) = Rig::new(tmp.path(), None).await else { return };
    let made = r.json("/api/albums").await;
    let id = |t: &str| made.as_array().unwrap().iter().find(|a| s(a, "title").ends_with(t)).unwrap()["id"].clone();
    let (main, again) = (id("トラック2"), id("(重製)"));
    for what in ["merge", "main"] {
        assert_eq!(r.post("/api/editions", &json!({"do": what, "ids": [main, again]}).to_string()).await.0, 200);
    }
    until("歸成同一張", async || r.json("/api/browse/albums").await.as_array().unwrap().iter().all(|a| a["id"] != again)).await;
    let all = r.json("/api/browse/works").await;
    let star = all.as_array().unwrap().iter().find(|w| w["title"] == "星の庭").unwrap().clone();
    assert_eq!((all.as_array().unwrap().len(), &star["kind"], &star["year"], &star["n"]), (2, &json!("anime"), &json!(2019), &json!(7)), "{all}");
    let key = "%E6%98%9F%E3%81%AE%E5%BA%AD";
    let ids = r.json(&format!("/api/ids?work={key}")).await;
    let list: Vec<String> = ids.as_array().unwrap().iter().map(Value::to_string).collect();
    let rows = r.json(&format!("/api/rows?ids={}", list.join(","))).await;
    let names: Vec<&str> = rows.as_array().unwrap().iter().map(|t| s(t, "title").split(' ').next().unwrap()).collect();
    assert_eq!(names, ["舊1", "舊2", "舊3", "主題歌", "新1", "新2", "無1"], "照年份，另一個版本不重複");
    // 作品頁列的專輯照同樣的順序，另一個版本註明主要的是哪一張
    let page = r.json(&format!("/api/ext/work/{key}")).await;
    let albums: Vec<(&str, bool)> = page["albums"].as_array().unwrap().iter().map(|a| (s(a, "title"), a["main"].is_i64())).collect();
    assert!(albums.len() == 4 && albums.iter().all(|a| a.1 == a.0.ends_with("(重製)")), "{albums:?}");
    // 只有歌的作品也打得開
    let moon = r.json("/api/ext/work/%E6%9C%88%E3%81%AE%E6%B5%B7").await;
    assert!(moon["title"] == "月の海" && moon["albums"] == json!([]) && moon["busy"] == false, "{moon}");
    assert_eq!(r.get("/api/ext/work/%E6%B2%92%E6%9C%89").await.0, 404);
    assert_eq!(r.json("/api/ids?work=x").await, json!([]));

    // 播放、加到佇列：和頁面列的相同
    let body = json!({"work": "星の庭"}).to_string();
    assert_eq!(r.post("/api/do/play", &body).await.0, 200);
    let want: Vec<i64> = serde_json::from_value(ids).unwrap();
    assert_eq!(r.app.player.queue().0, want);
    assert_eq!(r.post("/api/do/add", &body).await.0, 200);
    assert_eq!(r.app.player.queue().0, [&want[..], &want[..]].concat());
    // 電台從這部作品的歌開始，重開後還認得
    assert_eq!(r.post("/api/do/radio", &body).await.0, 200);
    until("電台", async || r.json("/api/queue").await["tracks"].as_array().is_some_and(|t| t.len() > 1)).await;
    let q = r.app.player.queue().0;
    assert!(want.contains(&q[0]) || q.iter().any(|i| want.contains(i)), "{q:?}");
    let seed = rondo_core::radio::Seed::load(&json!({"work": "星の庭"})).unwrap();
    assert_eq!(rondo_core::radio::Seed::load(&seed.json()), Some(seed));
    assert_eq!(r.post("/api/do/radio", r#"{"work":"沒有"}"#).await.0, 404);
    // 使用者說不要配對的作品不列，搜尋也找不到
    assert_eq!(r.json("/api/search?q=%E6%98%9F%E3%81%AE%E5%BA%AD").await["works"][0]["key"], "星の庭");
    assert_eq!(r.post(&format!("/api/ext/work/{key}/options"), r#"{"ref":"none"}"#).await.0, 200);
    assert_eq!(r.json("/api/browse/works").await.as_array().unwrap().len(), 1);
    assert_eq!(r.json("/api/search?q=%E6%98%9F%E3%81%AE%E5%BA%AD").await["works"], json!([]));
    r.stop().await;
}
