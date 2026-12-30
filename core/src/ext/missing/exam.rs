//! 考題：`core/tests/missing/*.json`。最重要的一條是音樂庫其實有的，一首都不能說缺。
use super::*;
use crate::db::Db;
use crate::ext::store::Store;
use crate::library as lib;
use crate::works;
use rusqlite::params;
use std::path::Path;
use std::sync::Arc;

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

fn key(title: &str) -> String {
    let k = songs::key_of(title);
    if k.is_empty() { tkey(title) } else { k }
}

/// 題目裡的作品與歌做成 `songs.db`，音樂庫照標籤建起來，回答每一首是什麼。
fn build(exam: &Value, labels: bool) -> (tempfile::TempDir, std::path::PathBuf, Arc<Db>) {
    let dir = tempfile::tempdir().unwrap();
    let (path, book) = (dir.path().join("library.db"), dir.path().join("songs.db"));
    let mut db = lib::connect(&path).unwrap();
    for t in exam["library"].as_array().unwrap() {
        let tags = json!({"ok": true, "title": t["title"], "artist": [t["artist"]], "album": t["album"], "year": t["year"], "track": 1, "disc": 1, "dur": t["dur"], "rate": 44100, "bits": 16});
        db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", params![s(t, "path"), tags.to_string()]).unwrap();
    }
    lib::rebuild(&mut db, &[]).unwrap();
    let to = songs::blank(&book).unwrap();
    for w in exam["works"].as_array().unwrap() {
        to.execute("INSERT INTO work VALUES(?,?,?)", params![w["id"].as_i64(), s(w, "title"), w["year"].as_i64()]).unwrap();
        for k in w["songs"].as_array().unwrap() {
            let (id, [out, inner]) = (k["id"].as_i64(), who(s(k, "artist")));
            let year: i64 = s(k, "date").get(..4).and_then(|y| y.parse().ok()).unwrap_or(0);
            to.execute("INSERT INTO single VALUES(?,?,?)", params![id, year, json!([out, inner, []]).to_string()]).unwrap();
            let u = ["op", "ed", "in"].iter().position(|x| *x == s(k, "use")).unwrap() as i64;
            to.execute("INSERT INTO song VALUES(?,?,?,?)", params![key(s(k, "title")), w["id"].as_i64(), u, id]).unwrap();
            to.execute("INSERT INTO label VALUES(?,?,?,?,?)", params![id, key(s(k, "title")), s(k, "title"), s(k, "artist"), s(k, "disc")]).unwrap();
        }
    }
    if !labels { to.execute_batch("DROP TABLE label").unwrap() }
    drop(to);
    songs::seal(&book, "考題").unwrap();
    let (store, db) = (Store::open(&path).unwrap(), Arc::new(Db::open(path.clone()).unwrap()));
    songs::refresh(&book, true, &db, &store).unwrap();
    (dir, book, db)
}

fn answer(exam: &Value, labels: bool) -> HashMap<i64, (String, String)> {
    let (_dir, book, db) = build(exam, labels);
    db.read(|db| {
        // 音樂庫沒有的作品平常不會列；考題要每一首都問
        let mut all = works::all(db)?;
        for w in exam["works"].as_array().unwrap() {
            for key in [tkey(s(w, "title")), tkey(&songs::series(s(w, "title")))] {
                if all.iter().all(|x| x.key != key) { all.push(Work { key, name: s(w, "title").into(), albums: vec![], songs: vec![], anime: None }) }
            }
        }
        let known = songs::known(&book)?;
        let out = look(db, &known, &all, &|| false)?;
        let mut say = HashMap::new();
        let ids: HashMap<(String, String), i64> = exam["works"].as_array().unwrap().iter().flat_map(|w| w["songs"].as_array().unwrap().iter().map(|k| ((s(w, "title").to_string(), key(s(k, "title"))), k["id"].as_i64().unwrap()))).collect();
        for w in out.as_array().unwrap() {
            for k in w["songs"].as_array().unwrap() {
                let key = key(s(k, "title"));
                if let Some(id) = ids.get(&(s(w, "title").to_string(), key.clone())).or_else(|| ids.iter().find(|x| x.0.0 == s(w, "title") && x.0.1 == key).map(|x| x.1)) {
                    say.insert(*id, (s(k, "state").to_string(), s(&k["near"], "title").to_string()));
                }
            }
        }
        Ok(say)
    }).unwrap()
}

/// 每一種答案的：題數、答對、說有、說不確定、說缺；錯的列出來。
fn mark(file: &Path, labels: bool) -> (HashMap<String, [usize; 5]>, Vec<String>) {
    let exam: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let say = answer(&exam, labels);
    let names: HashMap<i64, String> = exam["works"].as_array().unwrap().iter().flat_map(|w| w["songs"].as_array().unwrap()).map(|k| (k["id"].as_i64().unwrap(), format!("{}／{}", s(k, "title"), s(k, "artist")))).collect();
    let (mut sum, mut bad): (HashMap<String, [usize; 5]>, Vec<String>) = Default::default();
    for w in exam["want"].as_array().unwrap() {
        let id = w["song"].as_i64().unwrap();
        let (got, near) = say.get(&id).cloned().unwrap_or(("沒有列".into(), String::new()));
        let want = s(w, "say");
        let ok = match want { "have" => got == "have", "held" => got == "have" || got == "maybe", "lack" => got == "none", "maybe" => got == "none" || got == "maybe", _ => panic!("{want}") };
        let n = sum.entry(want.into()).or_default();
        n[0] += 1;
        n[1] += usize::from(ok);
        match got.as_str() { "have" => n[2] += 1, "maybe" => n[3] += 1, "none" => n[4] += 1, _ => {} }
        if !ok { bad.push(format!("{want}→{got}　{}　[{}]　{near}", names[&id], s(w, "why"))) }
    }
    (sum, bad)
}

/// 0.10 整理的檔案沒有標點、空格與收錄的單曲，這幾首看不出來；再下載一次就好。
const OLD: &[&str] = &["猿蟹M&A", "雪の歌の朝", "逆光のフリューゲル", "Magic∞world", "FLY HIGH"];

#[test]
fn what_the_library_has_is_never_called_missing() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/missing");
    let mut files: Vec<_> = std::fs::read_dir(dir).unwrap().map(|f| f.unwrap().path()).filter(|f| f.extension().is_some_and(|e| e == "json")).collect();
    files.sort();
    assert!(!files.is_empty());
    let mut wrong = Vec::new();
    for f in &files {
        for labels in [true, false] {
            let (sum, bad) = mark(f, labels);
            println!("{} {}：{sum:?}", f.file_name().unwrap().to_string_lossy(), if labels { "有原本的寫法" } else { "0.10 的檔案" });
            bad.iter().for_each(|b| println!("  {b}"));
            // 其實有卻說缺、其實沒有卻說有：一首都不行。說不確定的不算錯，只是沒幫上忙
            wrong.extend(bad.into_iter().filter(|b| labels || !OLD.iter().any(|x| b.contains(x))).filter(|b| b.contains("→none") || b.contains("→沒有列") || b.starts_with("lack→have") || b.starts_with("maybe→have")));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
#[ignore = "量速度：GAP=資料夾"]
fn how_long() {
    let dir = std::path::PathBuf::from(std::env::var("GAP").unwrap());
    let db = Db::open(dir.join("library.db")).unwrap();
    db.read(|db| {
        let t = std::time::Instant::now();
        let shelf = Shelf::read(db)?;
        println!("讀音樂庫 {:?}，{} 首", t.elapsed(), shelf.tracks.len());
        let (known, t) = (songs::known(&dir.join("songs.db"))?, std::time::Instant::now());
        let n = known.iter().step_by(7).map(|k| shelf.like(k).0.len()).collect::<Vec<_>>();
        println!("{} 首比對 {:?}，平均 {} 個像的", n.len(), t.elapsed(), n.iter().sum::<usize>() / n.len());
        Ok(())
    }).unwrap();
}

#[test]
#[ignore = "看真的缺的那些，是哪一條說不確定：EXAM=檔名"]
fn zz_why() {
    let exam: Value = serde_json::from_str(&std::fs::read_to_string(std::env::var("EXAM").unwrap()).unwrap()).unwrap();
    let (dir, book, db) = build(&exam, true);
    let want: HashMap<i64, &str> = exam["want"].as_array().unwrap().iter().map(|w| (w["song"].as_i64().unwrap(), s(w, "say"))).collect();
    let ids: HashMap<(String, String), i64> = exam["works"].as_array().unwrap().iter().flat_map(|w| w["songs"].as_array().unwrap()).map(|k| ((s(k, "title").to_string(), s(k, "artist").to_string()), k["id"].as_i64().unwrap())).collect();
    db.read(|db| {
        let shelf = Shelf::read(db)?;
        for k in songs::known(&book)? {
            if want[&ids[&(k.title.clone().unwrap(), k.artist.clone())]] != "lack" { continue }
            let mut h: Vec<(u32, u32, bool)> = shelf.like(&k).0.iter().map(|h| (h.rank, h.at, h.free)).collect();
            h.sort_unstable();
            h.dedup();
            for (r, at, free) in h.iter().take(4) { let t = &shelf.tracks[*at as usize]; println!("首 {r}{} {}／{} {} ← {}／{} {}", if *free { "!" } else { "" }, k.title.as_deref().unwrap(), k.artist, k.year, t.title, t.artist, t.year) }
        }
        Ok(())
    }).unwrap();
    drop(dir);
}
