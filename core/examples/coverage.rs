//! 線上資料的涵蓋率與配錯率：用固定的名單跑真正的比對程式，看配到誰。
//!
//! `cargo run --release -p rondo-core --example coverage -- <名單.json> <暫存資料夾> <錄音資料夾>`
//! 回應會錄在錄音資料夾，第二次起不用再問對方，改規則前後才比得出來。對方一直擋住時，可以用環境變數 `SKIP=www.wikidata.org` 先略過它。
//! 題目：`works.json`、`gaps-works.json` 看作品，`gaps-people.json` 看人物，其他的看專輯與裡面的人。答案和結果用 `tests/gaps.py` 對。
//! 名單是 `[{"title","artist","year","catalog","tracks":[{"title","artist","composer","lyricist","dur","disc","no"}]}]`；沒有 `tracks` 時只看作品名稱。
use rondo_core::db::Db;
use rondo_core::ext::net::{Fail, Https, Net, Reply, Request, Web};
use rondo_core::ext::store::Item;
use rondo_core::ext::{bangumi, fetch, judge, which, zh, Ext};
use rondo_core::library as lib;
use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Tape {
    sites: &'static [&'static str],
    dir: PathBuf,
    web: Https,
    /// 每個網站上次問的時間；一個網站在等的時候不擋別的
    last: Mutex<HashMap<String, Arc<Mutex<Instant>>>>,
    asked: AtomicUsize,
    all: AtomicUsize,
}

impl Tape {
    fn new(sites: &'static [&'static str], dir: &Path) -> Arc<Self> {
        Arc::new(Self { sites, dir: dir.into(), web: Https::new(), last: Mutex::default(), asked: AtomicUsize::new(0), all: AtomicUsize::new(0) })
    }
}

impl Web for Tape {
    fn send(&self, r: &Request) -> Result<Reply, String> {
        // 只看比對，歌詞和圖檔都不抓；知道有圖就給一張小的
        let reply = |status, body| Ok(Reply { status, location: None, retry_after: None, crowded: false, body });
        if r.url.starts_with("https://lain.bgm.tv/") {
            return reply(200, dot());
        }
        if !self.sites.iter().any(|x| r.url.starts_with(x)) || std::env::var("SKIP").is_ok_and(|x| r.url.contains(&x)) {
            return reply(404, vec![]);
        }
        self.all.fetch_add(1, Ordering::SeqCst);
        let name: String = Sha1::digest(format!("{}{}", r.url, r.body.as_deref().unwrap_or("")).as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
        let (file, gone) = (self.dir.join(format!("{name}.json")), self.dir.join(format!("{name}.404")));
        if gone.exists() {
            return reply(404, vec![]);
        }
        if let Ok(body) = std::fs::read(&file) {
            return reply(200, body);
        }
        // 錄過的不用等，所以間隔在這裡算
        let host = r.url.split('/').nth(2).unwrap_or_default().to_string();
        let last = self.last.lock().unwrap().entry(host).or_insert_with(|| Arc::new(Mutex::new(Instant::now()))).clone();
        let mut last = last.lock().unwrap();
        let mut got: Result<Reply, String> = Err("沒有連上".to_string());
        // 對方忙的時候慢慢再試，名單才比得完
        for n in 0..40u64 {
            let asked = got.as_ref().ok().and_then(|g: &Reply| g.retry_after).unwrap_or(0) as f64;
            let least = if ["https://musicbrainz.org/", "https://api.bgm.tv/", "https://coverartarchive.org/"].iter().any(|x| r.url.starts_with(x)) { 1200 } else { 2500 };
            std::thread::sleep((Duration::from_millis(least + 400 * n.min(20)) + Duration::from_secs_f64(asked.clamp(0.0, 300.0))).saturating_sub(last.elapsed()));
            *last = Instant::now();
            self.asked.fetch_add(1, Ordering::SeqCst);
            got = self.web.send(r);
            if got.as_ref().is_ok_and(|g| !matches!(g.status, 429 | 500..)) {
                break;
            }
        }
        let mut got = got?;
        if r.url.starts_with("https://coverartarchive.org/") && matches!(got.status, 301..=308) {
            (got.status, got.location, got.body) = (200, None, dot());
        }
        match got.status {
            200 => std::fs::write(file, &got.body).map_err(|e| e.to_string())?,
            404 => std::fs::write(gone, b"").map_err(|e| e.to_string())?,
            _ => {}
        }
        Ok(got)
    }
}

fn dot() -> Vec<u8> {
    let mut b = std::io::Cursor::new(Vec::new());
    image::RgbImage::new(4, 4).write_to(&mut b, image::ImageFormat::Png).unwrap();
    b.into_inner()
}

/// 介紹在畫面上的樣子：轉成繁體之後的內容與語言。
fn shown(x: &Value, k: &str) -> Value {
    x[k].as_str().map(|t| zh::show(t, &zh::Names::default())).map_or(Value::Null, |(text, lang)| json!({"text": text, "lang": lang}))
}

/// 名單沒有曲目時，看專輯名稱裡的作品認得幾部。題目附了答案（`kind`、`first`）時，一併對答案。
fn works(albums: &[Value], tape: &Path) {
    let web = Tape::new(&["https://www.wikidata.org/", "https://graphql.anilist.co", "https://api.bgm.tv/"], tape);
    let net = Net::new(web.clone(), 0.0);
    let (mut seen, mut all, mut hit) = (HashSet::new(), 0, 0);
    let graded = albums.iter().any(|a| a.get("first").is_some());
    let people = |a: &Value| -> HashSet<String> { if graded { a["artist"].as_str().unwrap_or("").split(['、', '/', '・', '&']).map(rondo_core::names::key).collect() } else { HashSet::new() } };
    if graded {
        // AniList 先全部問完；Wikidata 常常要等
        for a in albums {
            let title = a["title"].as_str().unwrap_or("");
            judge::works(title).iter().for_each(|w| drop(fetch::anime(&net, w, &people(a), judge::Hint::of(title, a["year"].as_i64()))));
        }
        eprintln!("AniList 問完");
    }
    for a in albums {
        let title = a["title"].as_str().unwrap_or("");
        let names = judge::works(title);
        if names.is_empty() {
            println!("{}", json!({"album": title, "work": null}));
        }
        for w in names.into_iter().filter(|w| graded || seen.insert(judge::tkey(w))) {
            let album = [(title, a["year"].as_i64())];
            let said = which::Said::of(&w, &album);
            let keep = |r: Result<fetch::Found, Fail>| match r {
                Ok(fetch::Found::Yes(mut d, _)) => { d["rule"] = json!(which::RULE); Some(Item::ok("1", "auto", *d)) }
                Ok(fetch::Found::No(o)) => Some(Item::none(json!({"rule": which::RULE}), o)),
                Err(_) => None,
            };
            let none = || Ok(fetch::Found::No(json!([])));
            let anime = keep(if said.staged { none() } else { fetch::anime(&net, &w, &people(a), said.hint()) });
            let wiki = keep(if said.staged { none() } else { fetch::wikidata_work(&net, &w, said.hint()) });
            // 和程式一樣：先看這兩個來源，再把線索交給 Bangumi，最後一起決定是哪一部
            let key = judge::tkey(&w);
            let mut found = which::Found { anime: anime.as_ref(), work: wiki.as_ref(), bangumi: None };
            let (known, others) = found.clue(&key, &said);
            let more = keep(bangumi::Clue::of(&w, &album, people(a), known).map_or(none(), |c| bangumi::work(&net, &w, &bangumi::Clue { others, ..c })));
            found.bangumi = more.as_ref();
            let one = found.settle(&key, &said).one;
            all += 1;
            hit += one.is_some() as usize;
            let show = |x: &Option<Item>| match x {
                Some(x) if x.state == "ok" => json!({"title": x.data["title"], "kind": x.data["kind"], "year": x.data["year"], "id": x.data["id"], "url": x.data["url"], "sure": x.data["sure"], "format": x.data["format"], "cast": x.data["cast"]}),
                Some(x) => json!({"near": x.options}),
                None => json!("沒有連上"),
            };
            let told = more.as_ref().filter(|x| x.state == "ok").map(|x| &x.data);
            println!("{}", json!({"album": title, "year": a["year"], "artist": a["artist"], "work": w, "wiki": show(&wiki), "anime": show(&anime), "shown": told.map(|m| shown(m, "intro")), "bangumi": told,
                "now": one.map(|x| json!({"from": format!("{:?}", x.0), "title": x.1["title"], "kind": x.1["kind"], "year": x.1["year"], "id": x.1["id"], "url": x.1["url"]}))}));
        }
    }
    eprintln!("作品：{all} 部，配到 {hit}；要求 {} 次，其中新的 {} 次", web.all.load(Ordering::SeqCst), web.asked.load(Ordering::SeqCst));
}

/// 人物的一題變成一張專輯：掛名的歌，以及他配音的角色或替這個角色配音的人。
fn sheet(q: &Value) -> Value {
    let (name, role) = (q["name"].as_str().unwrap_or(""), q["role"].as_str().unwrap_or(""));
    let job = match role { "作曲" => "composer", "作詞" => "lyricist", "編曲" => "arranger", _ => "artist" };
    let mut tracks: Vec<Value> = judge::list(q, "songs").map(|t| json!({"title": t, job: name})).collect();
    for c in judge::list(q, "cast").filter_map(Value::as_str) {
        let who = if role == "角色" { format!("{name} (CV: {c})") } else { format!("{c} (CV: {name})") };
        tracks.push(json!({"title": null, "artist": who}));
    }
    if tracks.is_empty() {
        tracks.push(json!({"title": null, job: name}));
    }
    for (i, t) in tracks.iter_mut().enumerate() {
        (t["dur"], t["disc"], t["no"]) = (json!(240), json!(1), json!(i + 1));
    }
    json!({"title": q["album"].as_str().filter(|x| !x.is_empty()), "artist": null, "tracks": tracks})
}

/// 同一個名字指不同人的題目不能放在同一個音樂庫，分成幾批。
fn batches(all: &[Value]) -> Vec<Vec<Value>> {
    let mut out: Vec<(HashSet<String>, Vec<Value>)> = Vec::new();
    for q in all {
        let key = rondo_core::names::key(q["name"].as_str().unwrap_or(""));
        match out.iter_mut().find(|b| !b.0.contains(&key)) {
            Some(b) => { b.0.insert(key); b.1.push(sheet(q)) }
            None => out.push(([key].into(), vec![sheet(q)])),
        }
    }
    out.into_iter().map(|b| b.1).collect()
}

const WIKI: [&str; 9] = ["https://musicbrainz.org/", "https://api.bgm.tv/", "https://query.wikidata.org/", "https://www.wikidata.org/", "https://zh.wikipedia.org/", "https://ja.wikipedia.org/", "https://en.wikipedia.org/", "https://commons.wikimedia.org/", "https://graphql.anilist.co"];

fn main() {
    let args: Vec<PathBuf> = std::env::args_os().skip(1).map(Into::into).collect();
    let [list, work, tape] = &args[..] else { panic!("要有名單、暫存資料夾、錄音資料夾") };
    std::fs::create_dir_all(tape).unwrap();
    let all: Vec<Value> = serde_json::from_slice(&std::fs::read(list).unwrap()).unwrap();
    if all.iter().all(|a| a["role"].is_string()) {
        // 人物的題目：連簡介一起看；專輯不必查
        batches(&all).iter().enumerate().for_each(|(i, b)| library(b, true, true, i, work, tape));
    } else if all.iter().all(|a| a["tracks"].is_null()) {
        works(&all, tape);
    } else {
        library(&all, std::env::var_os("BIO").is_some(), false, 0, work, tape);
    }
}

/// 用名單做一個音樂庫，讓背景把專輯與人物查完，印出每一筆的結果。
/// `people` 連人物的簡介一起看（專輯名單要設環境變數 `BIO`；設 `ART` 就不看人，只看專輯與封面），`only` 不查專輯，`batch` 是第幾批。
fn library(albums: &[Value], people: bool, only: bool, batch: usize, work: &Path, tape: &Path) {
    let _ = std::fs::remove_dir_all(work);
    std::fs::create_dir_all(work.join("covers")).unwrap();
    let path = work.join("library.db");
    let mut db = lib::connect(&path).unwrap();
    for (i, a) in albums.iter().enumerate() {
        for (k, t) in a["tracks"].as_array().into_iter().flatten().enumerate() {
            let many = |v: &Value| if v.is_string() { json!([v]) } else { v.clone() };
            let tags = json!({"ok": true, "title": t["title"], "album": a["title"], "albumartist": many(&a["artist"]), "artist": many(&t["artist"]), "composer": many(&t["composer"]), "lyricist": many(&t["lyricist"]), "arranger": many(&t["arranger"]),
                "catalog": a["catalog"], "disc": t["disc"], "track": t["no"], "dur": t["dur"], "year": a["year"]});
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/m/{i}/{k}.flac"), tags.to_string())).unwrap();
        }
    }
    lib::rebuild(&mut db, &[]).unwrap();
    let web = Tape::new(if people { &WIKI } else { &["https://musicbrainz.org/", "https://coverartarchive.org/", "https://api.bgm.tv/"] }, tape);
    let ext = Ext::open(&path, &work.join("covers"), Arc::new(Db::open(path.clone()).unwrap()), web.clone(), 0.0, true).unwrap();
    // 不看的那一半先記成查過
    let art = std::env::var_os("ART").is_some();
    for (kind, table) in [("album", "albums"), ("person", "people")].into_iter().filter(|x| if x.0 == "album" { only } else { art }) {
        for r in lib::rows(&db, &format!("SELECT key FROM {table}"), vec![]).unwrap() {
            let skip = Item { due: 9e12, ..Item::none(Value::Null, Value::Null) };
            ext.store.put(kind, r["key"].as_str().unwrap(), &skip).unwrap();
        }
    }
    ext.start(Box::new(|_| ()));
    let (mut before, mut still) = (0, Instant::now());
    let kept = rusqlite::Connection::open(work.join("external.db")).unwrap();
    // 角色與 Bangumi 的介紹只有看到那一頁才查
    let mut chars = if people { lib::ids(&db, "SELECT id FROM people WHERE n>0", vec![]).unwrap() } else { Vec::new() };
    loop {
        std::thread::sleep(Duration::from_millis(500));
        chars.retain(|id| ext.person_view(*id).unwrap().is_some_and(|v| v["busy"] == true));
        let left: i64 = db.query_row("SELECT (SELECT COUNT(*) FROM albums WHERE n>0)+(SELECT COUNT(*) FROM people WHERE n>0 AND is_char=0 AND NOT ?)", [art], |r| r.get(0)).unwrap();
        let done: i64 = kept.query_row("SELECT COUNT(*) FROM x_item WHERE state<>'todo' AND (kind='album' OR (kind='person' AND due>10 AND NOT ?))", [art], |r| r.get(0)).unwrap();
        let waiting: i64 = if people { kept.query_row("SELECT COUNT(*) FROM x_item WHERE kind='wiki' AND due<10", [], |r| r.get(0)).unwrap() } else {
            db.query_row("SELECT COUNT(*) FROM albums a WHERE a.n>0 AND NOT EXISTS(SELECT 1 FROM ext.x_item x WHERE x.key=a.key AND x.kind IN ('art','bgm:art') AND x.state IN ('ok','none') AND (x.kind='bgm:art' OR x.state='ok'))", [], |r| r.get(0)).unwrap()
        };
        let n = web.all.load(Ordering::SeqCst);
        if n != before {
            (before, still) = (n, Instant::now());
        }
        if still.elapsed() > Duration::from_secs(if done >= left && chars.is_empty() && waiting == 0 { 5 } else { 900 }) || (art && done >= left && waiting == 0) {
            break;
        }
    }
    ext.stop();
    for (kind, table, name) in [("album", "albums", "title||' / '||COALESCE(artist,'')"), ("person", "people", "name")] {
        let mut q = db.prepare(&format!("SELECT {name},COALESCE(x.state,'todo'),COALESCE(x.ref,''),COALESCE(x.by,''),COALESCE(json_extract(x.data,'$.title'),json_extract(x.data,'$.name'),''),COALESCE(x.options,''), \
            COALESCE((SELECT w.data FROM ext.x_item w WHERE w.kind='wiki' AND w.key=a.key AND w.state='ok'),''),COALESCE((SELECT c.data FROM ext.x_item c WHERE c.kind='char' AND c.key=a.key AND c.state='ok'),''),COALESCE(json_extract(x.data,'$.begin'),''), \
            COALESCE((SELECT b.data FROM ext.x_item b WHERE b.kind IN ('bgm:person','bgm:art') AND b.key=a.key AND b.state='ok'),''),COALESCE((SELECT r.state FROM ext.x_item r WHERE r.kind='art' AND r.key=a.key),'') \
            FROM {table} a LEFT JOIN ext.x_item x ON x.kind='{kind}' AND x.key=a.key WHERE a.n>0 ORDER BY 1")).unwrap();
        let rows: Vec<Vec<String>> = q.query_map([], |r| (0..11).map(|i| r.get(i)).collect()).unwrap().map(Result::unwrap).collect();
        eprintln!("{kind}：{} 個，配到 {}", rows.len(), rows.iter().filter(|r| r[1] == "ok").count());
        for r in rows {
            let mut v = json!({"kind": kind, "batch": batch, "name": r[0], "state": r[1], "ref": r[2], "by": r[3], "as": r[4], "options": r[5]});
            let read = |x: &str| serde_json::from_str::<Value>(x).unwrap_or_default();
            v["bangumi"] = read(&r[9]);
            if people {
                (v["wiki"], v["char"], v["begin"], v["shown"]) = (read(&r[6]), read(&r[7]), json!(r[8]), shown(&v["bangumi"], "bio"));
            } else if kind == "album" {
                v["art"] = json!(r[10]);
            }
            println!("{v}");
        }
    }
    // 每首歌補上的作詞、作曲、編曲
    for id in lib::ids(&db, "SELECT id FROM albums WHERE n>0 ORDER BY title", vec![]).unwrap().into_iter().filter(|_| art) {
        for l in rondo_core::ext::credit::lines(&db, id).unwrap() {
            println!("{}", json!({"kind": "credit", "album": id, "title": l.title, "role": l.role, "mine": l.mine, "theirs": l.theirs}));
        }
    }
    eprintln!("要求 {} 次，其中新的 {} 次", web.all.load(Ordering::SeqCst), web.asked.load(Ordering::SeqCst));
}
