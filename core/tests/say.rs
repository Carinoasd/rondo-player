//! 「打一句話就放歌」：題目在 `fixtures/say/ask-*.json`，由沒寫程式的人照 `docs/SAY-AND-PLAY.md` 出，寫法見同資料夾的 README。
//! 應該放哪些歌由這裡另外算一次，不用 `say.rs` 的程式。放錯人、放錯作品要是 0。
use rondo_core::ext::judge;
use rondo_core::library as lib;
use rondo_core::say::{explain, say, Names};
use rondo_core::search::Index;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashSet};

/// 2026-12-28
const NOW: f64 = 1_798_416_000.0;
const DAY: f64 = 86400.0;

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

fn list<'a>(v: &'a Value, k: &str) -> Vec<&'a Value> {
    v[k].as_array().into_iter().flatten().collect()
}

struct Lab {
    db: Connection,
    x: Index,
    names: Names,
    songs: Vec<Value>,
    ids: Vec<i64>,
}

fn lab() -> Lab {
    let v: Value = serde_json::from_str(include_str!("fixtures/say/library.json")).unwrap();
    let mut db = lib::connect(&tempfile::tempdir().unwrap().keep().join("library.db")).unwrap();
    let songs = v["songs"].as_array().unwrap().clone();
    let split = |t: &str| t.split(['、', '×']).filter(|x| !x.is_empty()).map(str::to_string).collect::<Vec<_>>();
    let path = |i: usize| format!("/歌/{}/{i}.flac", s(&songs[i], "album").replace('/', "_"));
    for (i, t) in songs.iter().enumerate() {
        let tags = json!({"ok": true, "title": t["title"], "artist": split(s(t, "artist")), "composer": split(s(t, "composer")), "lyricist": split(s(t, "lyricist")), "arranger": split(s(t, "arranger")),
            "album": t["album"], "albumartist": [s(t, "artist").split('、').next().unwrap_or_default()], "year": t["year"], "track": i + 1, "disc": 1, "dur": t["dur"], "rate": 44100, "bits": 16});
        let added = if t["new"] == true { NOW - 5.0 * DAY } else { NOW - 400.0 * DAY };
        db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,?,?,?)", params![path(i), i as i64 + 1000, tags.to_string(), added]).unwrap();
    }
    lib::rebuild(&mut db, &[]).unwrap();
    for (i, t) in songs.iter().enumerate() {
        for n in 0..t["plays"].as_i64().unwrap() {
            let at = NOW - if t["old"] == true { 300.0 } else { 20.0 } * DAY - n as f64 * 3600.0;
            db.execute("INSERT INTO plays VALUES(?,?)", params![path(i), at]).unwrap();
        }
        if t["liked"] == true {
            db.execute("INSERT INTO likes VALUES(?,1)", [path(i)]).unwrap();
        }
        let code = match s(t, "use") { "op" => 3003, "ed" => 3004, "in" => 3005, _ => continue };
        let w = s(t, "work");
        db.execute("INSERT INTO x_song(path,title,artist,key,name,year,use,whole) SELECT path,title,COALESCE(artist,''),?2,?3,?4,?5,?3 FROM tracks WHERE path=?1", params![path(i), judge::tkey(w), w, t["year"].as_i64(), code]).unwrap();
    }
    for (name, all) in v["aliases"].as_object().unwrap() {
        db.execute("INSERT INTO x_item(kind,key,state,data) VALUES('person',?,'ok',?)", params![rondo_core::names::key(name), json!({"name": name, "aliases": all}).to_string()]).unwrap();
    }
    for (name, also) in v["works"].as_object().unwrap() {
        db.execute("INSERT INTO x_item(kind,key,state,data) VALUES('work',?,'ok',?)", params![judge::tkey(name), json!({"title": also}).to_string()]).unwrap();
    }
    let ids = (0..songs.len()).map(|i| db.query_row("SELECT id FROM tracks WHERE path=?", [path(i)], |r| r.get(0)).unwrap()).collect();
    let (x, names) = (Index::build(&db).unwrap(), Names::build(&db).unwrap());
    Lab { db, x, names, songs, ids }
}

/// 一首歌裡誰做了什麼：名字 → 身分。
fn people(t: &Value) -> HashSet<(String, &'static str)> {
    let mut out = HashSet::new();
    for r in ["artist", "composer", "lyricist", "arranger"] {
        for n in s(t, r).split(['、', '×']).filter(|n| !n.is_empty()) {
            if let Some((c, v)) = n.strip_suffix(')').and_then(|n| n.split_once("(CV:")) {
                out.extend([(c.to_string(), r), (c.to_string(), "char"), (v.to_string(), r), (v.to_string(), "voice")]);
            } else {
                out.insert((n.to_string(), r));
            }
        }
    }
    out
}

/// 這首歌符合嗎：題目的條件，不看首數與長度。
fn fits(t: &Value, a: &Value) -> bool {
    let p = people(t);
    let who = |w: &Value| {
        let (n, r) = (w[0].as_str().unwrap(), w[1].as_str().unwrap());
        p.iter().any(|x| x.0 == n && (r == "any" || x.1 == r))
    };
    let own: HashSet<String> = judge::works(s(t, "album")).iter().map(|w| judge::tkey(w)).collect();
    let work = |w: &&Value| { let k = judge::tkey(w.as_str().unwrap()); judge::tkey(s(t, "work")) == k || own.contains(&k) };
    let year = |y: &&Value| y[0].as_i64().is_none_or(|a| t["year"].as_i64().unwrap() >= a) && y[1].as_i64().is_none_or(|b| t["year"].as_i64().unwrap() <= b);
    let kind = |k: &str| { let n = s(t, "title").to_lowercase(); match k { "inst" => n.contains("off vocal"), "live" => n.contains("(live)"), "piano" => n.contains("piano"), "remix" => n.contains("remix"), _ => false } };
    let old = |v: &Value| v == true && (t["old"] == true && t["plays"].as_i64() > Some(0));
    let ost = { let n = s(t, "album").to_lowercase(); n.contains("サウンドトラック") || n.contains("soundtrack") || n.contains("o.s.t") };
    let (w, not) = (list(a, "who"), &a["not"]);
    (w.is_empty() || if a["who_or"] == true { w.iter().any(|w| who(w)) } else { w.iter().all(|w| who(w)) })
        && (a["work"].is_null() || list(a, "work").iter().any(work))
        && (a["theme"].is_null() || (list(a, "theme").contains(&&t["use"]) && (a["work"].is_null() || list(a, "work").iter().any(|w| judge::tkey(w.as_str().unwrap()) == judge::tkey(s(t, "work"))))))
        && (a["years"].is_null() || list(a, "years").iter().any(year))
        && a["heard"].as_bool().is_none_or(|h| h == (t["plays"].as_i64() > Some(0)))
        && (a["old"].is_null() || old(&a["old"])) && (a["liked"].is_null() || t["liked"] == true) && (a["new"].is_null() || t["new"] == true) && (a["ost"].is_null() || ost)
        && ["inst", "live", "piano", "remix"].iter().all(|k| (a[*k] != true || kind(k)) && (not[*k] != true || !kind(k)))
        && (a["each"].is_null() || { let d = t["dur"].as_i64().unwrap(); a["each"][0].as_i64().is_none_or(|x| d >= x) && a["each"][1].as_i64().is_none_or(|x| d <= x) })
        && !list(not, "who").iter().any(|w| who(w)) && !list(not, "work").iter().any(work) && !list(not, "theme").contains(&&t["use"]) && !list(not, "years").iter().any(year)
        && not["heard"].as_bool().is_none_or(|h| h != (t["plays"].as_i64() > Some(0))) && !old(&not["old"]) && !(not["liked"] == true && t["liked"] == true) && !(not["new"] == true && t["new"] == true) && !(not["ost"] == true && ost)
}

impl Lab {
    fn want(&self, a: &Value) -> BTreeSet<i64> {
        self.songs.iter().zip(&self.ids).filter(|x| fits(x.0, a)).map(|x| *x.1).collect()
    }

    fn ask(&self, q: &str) -> Value {
        say(&self.db, &self.names, q, NOW, || self.x.found(q), &mut fastrand::Rng::with_seed(1)).unwrap()
    }
}

/// 只看條件，順序不同也算一樣。
fn same(want: &Value, got: &Value) -> bool {
    let tidy = |v: &Value| {
        let mut m = v.as_object().unwrap().clone();
        for k in ["q", "kind", "names", "bad", "note", "why"] {
            m.remove(k);
        }
        fn sort(v: &mut Value) {
            match v {
                Value::Array(l) if l.iter().any(|x| x.is_array() || x.is_string()) => { l.iter_mut().for_each(|x| if !x.is_array() { sort(x) }); l.sort_by_key(|x| x.to_string()) }
                Value::Object(m) => m.values_mut().for_each(sort),
                _ => {}
            }
        }
        let mut v = Value::Object(m);
        sort(&mut v);
        v
    };
    tidy(want) == tidy(got)
}

enum Mark {
    Right,
    /// 會放出不該放的歌
    Wrong(String),
    /// 沒看懂、多問了一次，或條件寫得不同但放的歌一樣
    Off(String),
}

fn mark(l: &Lab, x: &Value) -> Mark {
    let (q, kind) = (s(x, "q"), s(x, "kind"));
    let got = l.ask(q);
    let was = got["kind"].as_str().unwrap_or("none");
    let ids: BTreeSet<i64> = list(&got, "ids").iter().filter_map(|i| i.as_i64()).collect();
    let show = || format!("{q}\n    要 {}\n    得 {}\n    {}", x, json!({"kind": was, "ask": got["ask"], "n": got["n"], "bad": got["bad"], "list": list(&got, "list").iter().map(|o| &o["is"]).collect::<Vec<_>>()}), explain(&l.names, q, NOW));
    if was == "play" {
        let want = l.want(x);
        if kind != "play" || !ids.is_subset(&want) {
            return Mark::Wrong(show());
        }
        let limited = !x["n"].is_null() || !x["total"].is_null() || x["order"] == "plays";
        let n = want.len().min(x["n"].as_u64().unwrap_or(u64::MAX) as usize);
        let fits = limited && (x["total"].is_null() && x["order"] != "plays").then_some(n).is_none_or(|n| ids.len() == n) || ids == want;
        return if fits && same(x, &got["ask"]) { Mark::Right } else { Mark::Off(show()) };
    }
    let names: HashSet<String> = list(&got, "list").iter().flat_map(|o| list(o, "is")).map(|e| format!("{}:{}", if e[0] == "person" { "人" } else { "作品" }, e[1].as_str().unwrap())).collect();
    let ok = was == kind && match kind {
        "pick" => list(x, "names").iter().all(|n| names.contains(n.as_str().unwrap())),
        "empty" => same(x, &got["ask"]),
        _ => true,
    };
    if ok { Mark::Right } else { Mark::Off(show()) }
}

fn exam(l: &Lab, files: &[(&str, &str)]) -> (usize, Vec<String>, Vec<String>) {
    let (mut right, mut wrong, mut off) = (0, Vec::new(), Vec::new());
    for (name, text) in files {
        for x in serde_json::from_str::<Vec<Value>>(text).unwrap() {
            match mark(l, &x) {
                Mark::Right => right += 1,
                Mark::Wrong(e) => wrong.push(format!("{name} {e}")),
                Mark::Off(e) => off.push(format!("{name} {e}")),
            }
        }
    }
    (right, wrong, off)
}

const ASKS: &[(&str, &str)] = &[("a", include_str!("fixtures/say/ask-a.json")), ("b", include_str!("fixtures/say/ask-b.json")), ("c", include_str!("fixtures/say/ask-c.json"))];

/// 做完之後才請別人出的考題，出題的人沒看過上面的題目。
const EXAMS: &[(&str, &str)] = &[("一", include_str!("fixtures/say/exam-1.json")), ("二", include_str!("fixtures/say/exam-2.json")), ("三", include_str!("fixtures/say/exam-3.json")), ("四", include_str!("fixtures/say/exam-4.json")), ("五", include_str!("fixtures/say/exam-5.json")), ("六", include_str!("fixtures/say/exam-6.json")), ("七", include_str!("fixtures/say/exam-7.json"))];

fn pass(files: &[(&str, &str)]) {
    let (right, wrong, off) = exam(&lab(), files);
    println!("對 {right}，放錯 {}，沒看懂或不同 {}", wrong.len(), off.len());
    off.iter().for_each(|e| println!("不同 {e}"));
    assert!(wrong.is_empty(), "放錯：\n{}", wrong.join("\n"));
    assert!(off.is_empty());
}

#[test]
fn plays_only_what_was_asked() {
    pass(ASKS);
}

#[test]
fn unseen_sentences() {
    pass(EXAMS);
}

/// 二十位數的年號不能讓伺服器出錯。
#[test]
fn a_huge_year_is_not_an_error() {
    let l = lab();
    l.ask("最近99999999999999999999年"); // 等於全部
    for q in ["平成99999999999999999999年", "昭和99999999999999999999年", "99999999999999999999年以後"] {
        assert_ne!(l.ask(q)["kind"], "play", "{q}");
    }
}
