//! 「這首歌的其他版本」的題目：配錯 0 才能上。題目與答案在 `versions/`，先定好才寫程式。
use rondo_core::{library as lib, radio, versions};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::HashMap;

/// 每首歌：曲名、演出者、作曲、作詞、專輯、長度。
fn library(songs: &[&Value]) -> (tempfile::TempDir, Connection) {
    let dir = tempfile::tempdir().unwrap();
    let mut db = lib::connect(&dir.path().join("library.db")).unwrap();
    for (i, s) in songs.iter().enumerate() {
        let one = |n: usize| if s[n] == "" { json!([]) } else { json!([s[n]]) };
        let t = json!({"ok": true, "title": s[0], "artist": one(1), "composer": one(2), "lyricist": one(3), "album": s[4], "albumartist": ["-"], "track": i + 1, "dur": s[5]});
        db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/{}/{i}.flac", s[4].as_str().unwrap().replace('/', "_")), t.to_string())).unwrap();
    }
    lib::rebuild(&mut db, &[]).unwrap();
    (dir, db)
}

fn asked(name: &str) -> Vec<Value> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(format!("{}/tests/versions/{name}.json", env!("CARGO_MANIFEST_DIR"))).unwrap()).unwrap();
    v["exam"].as_array().unwrap().clone()
}

fn at(db: &Connection, i: usize) -> i64 {
    db.query_row("SELECT id FROM files WHERE path LIKE ?", [format!("%/{i}.flac")], |r| r.get(0)).unwrap()
}

/// 每一題最後的 `is` 是兩個方向各該說是哪一種（從第一首看第二首、從第二首看第一首）；沒有寫的是不該列。
/// 現在答錯或答不出來的另外寫 `now`，是實際的結果：變差要失敗，變好了也要來改。
fn mark(name: &str) {
    let mut by: HashMap<String, [usize; 5]> = HashMap::new();
    let (mut bad, mut old) = (Vec::new(), [0; 2]);
    for (n, q) in asked(name).iter().enumerate() {
        let (want, why) = (q[0].as_str().unwrap(), q[1].as_str().unwrap());
        let songs: Vec<&Value> = [&q[2], &q[3]].into_iter().chain(q[4]["more"].as_array().into_iter().flatten()).collect();
        let (_dir, db) = library(&songs);
        let (a, b) = (at(&db, 0), at(&db, 1));
        let k = |x: i64, y: i64| versions::find(&db, x).unwrap().into_iter().find(|v| v.0 == y).map_or("-".into(), |v| v.1.join("+"));
        let got = json!([k(a, b), k(b, a)]);
        let none = json!(["-", "-"]);
        let is = q[4].get("is").unwrap_or(&none);
        let sum = by.entry(want.into()).or_default();
        sum[4] += 1;
        sum[if got == *is { 0 } else if *is == none { 2 } else if got == none { 3 } else { 1 }] += 1;
        if got != *q[4].get("now").unwrap_or(is) {
            bad.push(format!("{}\t{want} {why}\t{got}\t{is}\t{name}", n + 1));
        }
        // 電台判斷同一首歌的程式，只拿來比較
        let same = radio::Index::build(&db, &HashMap::new()).unwrap().alike(a, b);
        old[0] += usize::from(same && want == "no");
        old[1] += usize::from(!same && !["no", "copy"].contains(&want));
    }
    let mut by: Vec<_> = by.into_iter().collect();
    by.sort();
    println!("{name}（對、種類不對、不該列的列了、漏、共）：{by:?}；電台的判斷：配錯 {}、漏 {}", old[0], old[1]);
    if std::env::var_os("SHOW").is_some() { return println!("{}", bad.join("\n")) }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// 寫程式之前定的。
#[test]
fn exam() {
    mark("exam");
}

/// 規則寫完之後才出的。
#[test]
fn fresh() {
    mark("fresh");
}

/// 規則因五萬首的抽查改過之後，再出的一批。
#[test]
fn again() {
    mark("again");
}

/// 獨立審查出的。
#[test]
fn audit() {
    mark("audit");
}

/// 不看規則出的。
#[test]
fn blind() {
    mark("blind");
}

/// 真實的日系歌曲，封存到規則定案才考。
#[test]
fn sealed_ja() {
    marked("sealed_ja");
}

/// 日系以外的，也是封存的。
#[test]
fn sealed_world() {
    marked("sealed_world");
}

/// 改完之後再換一個人確認，專找資料庫註明是不同首的。
#[test]
fn review_d() {
    marked("review_d");
}

/// 照前兩份改完之後，另一個人出的全新題目。
#[test]
fn review_c() {
    marked("review_c");
}

/// 第二次獨立審查，沒看程式的人出的。
#[test]
fn review_a() {
    marked("review_a");
}

/// 第二次獨立審查，看過程式之後用真實的歌專挑漏洞的。
#[test]
fn review_b() {
    marked("review_b");
}

/// 整張翻唱別人的專輯。
#[test]
fn covers() {
    marked("covers");
}

/// 看過規則之後專挑漏洞的。
#[test]
fn attack() {
    mark("attack");
}

/// 真的歌、連同線上資料的題目：`a`、`b`、`more` 是歌，`works` 與 `online` 只有專輯對到時才有。
fn real(songs: &[&Value]) -> (tempfile::TempDir, Connection) {
    let dir = tempfile::tempdir().unwrap();
    let mut db = lib::connect(&dir.path().join("library.db")).unwrap();
    for (i, s) in songs.iter().enumerate() {
        let album = s["album"].as_str().filter(|x| !x.is_empty()).unwrap_or("未知專輯");
        let same = songs[..i].iter().filter(|x| x["album"] == s["album"]).count() + 1;
        let t = json!({"ok": true, "title": s["title"], "artist": s["artist"], "composer": s["composer"], "lyricist": s["lyricist"], "album": album, "albumartist": ["-"], "track": same, "dur": s["dur"]});
        db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/{}/{i}.flac", album.replace('/', "_")), t.to_string())).unwrap();
    }
    lib::rebuild(&mut db, &[]).unwrap();
    let albums: Vec<(i64, String)> = db.prepare("SELECT id,key FROM albums").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
    for (id, key) in albums {
        let mine: Vec<usize> = db.prepare("SELECT path FROM tracks WHERE album_id=? ORDER BY disc,no,title").unwrap().query_map([id], |r| r.get::<_, String>(0)).unwrap().map(|p| p.unwrap().rsplit('/').next().unwrap().trim_end_matches(".flac").parse().unwrap()).collect();
        if mine.iter().all(|i| songs[*i]["works"].is_null() && songs[*i]["online"].is_null()) { continue }
        let (mut who, mut names) = (json!({}), Vec::new());
        let tracks: Vec<Value> = mine.iter().enumerate().map(|(n, i)| {
            let s = songs[*i];
            let mut by = json!({});
            for role in ["composer", "lyricist"] {
                let l = s["online"][role].as_array().cloned().unwrap_or_default();
                l.iter().for_each(|p| who[p[0].as_str().unwrap()] = json!([p[1], []]));
                if !l.is_empty() { by[role] = l.iter().map(|p| p[0].clone()).collect() }
            }
            let mut t = json!({"no": n + 1, "title": s["title"], "dur": s["dur"], "by": by});
            if let Some(w) = s["works"].as_array().filter(|w| !w.is_empty()) {
                names.extend(w.iter().map(|w| format!("work:{}", w.as_str().unwrap())));
                let mut w = w.clone();
                w.sort_by_key(|x| x.to_string());
                t["work"] = json!(w);
            }
            t
        }).collect();
        db.execute("INSERT INTO x_item(kind,key,state,ref,by,data,due) VALUES('album',?,'ok','r','auto','{}',9e18)", [&key]).unwrap();
        db.execute("INSERT INTO x_item(kind,key,state,ref,by,data,options,due) VALUES('credit',?,'ok','r','auto',?,?,9e18)", (&key, json!({"who": who, "media": [{"no": 1, "video": false, "tracks": tracks}]}).to_string(), json!(names).to_string())).unwrap();
    }
    (dir, db)
}

/// 逐題考；列了但種類說得不同，分數上算找到。`now` 是已經知道答錯或答不出來的，寫法和 `mark` 相同。
fn marked(name: &str) {
    let mut by: std::collections::BTreeMap<String, [usize; 4]> = Default::default();
    let mut bad = Vec::new();
    for (n, q) in asked(name).iter().enumerate() {
        let songs: Vec<&Value> = [&q["a"], &q["b"]].into_iter().chain(q["more"].as_array().into_iter().flatten()).collect();
        let (_dir, db) = real(&songs);
        let (a, b) = (at(&db, 0), at(&db, 1));
        let k = |x: i64, y: i64| versions::find(&db, x).unwrap().into_iter().find(|v| v.0 == y).map_or("-".into(), |v| v.1.join("+"));
        let got = json!([k(a, b), k(b, a)]);
        let none = json!(["-", "-"]);
        let good = match q["want"].as_str().unwrap() { "no" => got == none, "copy" => true, _ => got[0] != "-" && got[1] != "-" && (q["is"].is_null() || got == q["is"]) };
        let e = by.entry(format!("{} {}", q["want"].as_str().unwrap(), q["kind"].as_str().unwrap_or(""))).or_default();
        e[3] += 1;
        e[if good { 0 } else if q["want"] == "no" { 1 } else if got == none { 2 } else { 0 }] += 1;
        if !good && q["now"] != got || good && !q["now"].is_null() { bad.push(format!("{}\t{} {}\t{got}\t{}\t{} ｜ {}", n + 1, q["want"], q["why"], q["is"], q["a"], q["b"])) }
    }
    let sum = |w: &str, i: usize| by.iter().filter(|x| x.0.starts_with(w)).map(|x| x.1[i]).sum::<usize>();
    println!("{name}：陷阱 {} 題，錯 {}；真的 {} 題，找到 {}、漏 {}", sum("no", 3), sum("no", 1), sum("yes", 3), sum("yes", 3) - sum("yes", 2), sum("yes", 2));
    for (k, v) in &by { println!("  {k}：對 {}、列錯 {}、漏 {}、共 {}", v[0], v[1], v[2], v[3]); }
    if std::env::var_os("SHOW").is_some() { return println!("{}", bad.join("\n")) }
    assert!(bad.is_empty(), "\n{}", bad.join("\n"));
}

/// 還沒收進來的題目：`EXAM=<檔名，不含 .json>`，`SHOW=1` 只印分數。
#[test]
#[ignore]
fn sealed() {
    marked(&std::env::var("EXAM").unwrap());
}

/// 全部的題目放進同一個音樂庫，互相之間也不能配錯。`SHOW=1` 列出每一對，用眼睛看。
#[test]
fn together() {
    let all: Vec<Value> = ["exam", "fresh", "again", "audit", "blind", "attack"].iter().flat_map(|n| asked(n)).collect();
    let songs: Vec<&Value> = all.iter().flat_map(|q| [&q[2], &q[3]].into_iter().chain(q[4]["more"].as_array().into_iter().flatten())).collect();
    let (_dir, db) = library(&songs);
    let id: Vec<i64> = (0..songs.len()).map(|i| at(&db, i)).collect();
    let of: HashMap<i64, usize> = id.iter().enumerate().map(|(i, x)| (*x, i)).collect();
    let place = |s: &Value| songs.iter().position(|x| std::ptr::eq(*x, s)).unwrap();
    let apart: Vec<(usize, usize)> = all.iter().filter(|q| q[0] == "no" && q[4].get("now").is_none()).map(|q| (place(&q[2]), place(&q[3]))).collect();
    let mut pairs = std::collections::BTreeSet::new();
    for (i, x) in id.iter().enumerate() {
        for (y, k) in versions::find(&db, *x).unwrap() {
            let j = of[&y];
            assert!(!apart.contains(&(i.min(j), i.max(j))), "{} {}", songs[i], songs[j]);
            pairs.insert((songs[i.min(j)].to_string(), songs[i.max(j)].to_string(), if i < j { k.join("+") } else { String::new() }));
        }
    }
    if std::env::var_os("SHOW").is_some() {
        pairs.iter().filter(|p| !p.2.is_empty()).for_each(|(a, b, k)| println!("{k}\n  {a}\n  {b}"));
    }
    println!("{} 對", pairs.iter().filter(|p| !p.2.is_empty()).count());
}

/// 同一位歌手有兩首同名的歌時，沒寫作者的版本分不出是哪一首的，兩邊都不列；寫了作者的照樣找得到。
#[test]
fn two_songs_of_one_name() {
    let v = json!([["夢の旋律", "甲", "作者一", "詞一", "A", 240], ["夢の旋律", "甲", "作者二", "詞二", "B", 250], ["夢の旋律 (Live)", "甲", "", "", "C", 260], ["夢の旋律 -TV size-", "甲", "作者二", "", "D", 90],
        ["祈りの歌がきこえる", "乙", "作者三", "詞三", "E", 240], ["祈りの歌がきこえる", "丙", "作者三", "詞四", "F", 250], ["祈りの歌がきこえる (TV size)", "丙", "作者三", "", "G", 90]]);
    let (_dir, db) = library(&v.as_array().unwrap().iter().collect::<Vec<_>>());
    let near = |i: usize| versions::find(&db, at(&db, i)).unwrap().iter().map(|x| (0..7).find(|j| at(&db, *j) == x.0).unwrap()).collect::<Vec<_>>();
    assert_eq!((near(0), near(2), near(4)), (vec![], vec![], vec![]));
}

/// 註明出自不同作品的，人都一樣也不是同一首；只有一邊註明的不算衝突。
#[test]
fn songs_of_two_works() {
    let v = json!([["ヒカリ (『甲』主題歌)", "星奈", "岡田", "詞", "A", 240], ["TVアニメ「乙」主題歌「ヒカリ」", "星奈", "岡田", "詞", "B", 250], ["ヒカリ (Live)", "星奈", "岡田", "詞", "C", 260]]);
    let (_dir, db) = library(&v.as_array().unwrap().iter().collect::<Vec<_>>());
    let near = |i: usize| versions::find(&db, at(&db, i)).unwrap().iter().map(|x| x.0).collect::<Vec<_>>();
    assert_eq!((near(0), near(1)), (vec![at(&db, 2)], vec![at(&db, 2)]));
}

/// 古典作曲家寫得再短也認得；中文的版本說明；專輯名稱裡的「ライブ」不一定是現場；壞掉的長歌名不拖慢。
#[test]
fn ways_of_writing() {
    let list = |v: &Value, i: usize| {
        let (_dir, db) = library(&v.as_array().unwrap().iter().collect::<Vec<_>>());
        versions::find(&db, at(&db, i)).unwrap().into_iter().map(|x| ((0..9).find(|j| db.query_row("SELECT id FROM files WHERE path LIKE ?", [format!("%/{j}.flac")], |r| r.get::<_, i64>(0)).is_ok_and(|y| y == x.0)).unwrap(), x.1.join("+"))).collect::<Vec<_>>()
    };
    for who in ["J.S. Bach", "Bach", "JS Bach", "J.S.バッハ", "Johann Sebastian Bach"] {
        assert_eq!(list(&json!([["Sarabande", "大提琴家", who, "", "組曲", 164], ["Sarabande (Remastered)", "大提琴家", who, "", "組曲 2010", 263], ["Sarabande (Live)", "大提琴家", who, "", "音樂會", 300]]), 0), [], "{who}");
    }
    for (mark, is) in [("(伴奏)", "inst"), ("(純音樂)", "inst"), ("(演唱會版)", "live"), ("(Live in Tokyo)", "live"), ("(國語版)", "other"), ("(混音版)", "remix"), ("(鋼琴版)", "other")] {
        assert_eq!(list(&json!([["月光下的海", "林星", "周海", "方雨", "海", 240], [format!("月光下的海 {mark}"), "林星", "周海", "方雨", "海", 243]]), 0), [(1, is.to_string())], "{mark}");
    }
    let album = |name: &str| list(&json!([["海へ", "星奈", "岡田", "詞", "單曲", 240], ["海へ", "星奈", "岡田", "詞", name, 243]]), 0);
    assert_eq!((album("サウンドライブラリー Vol.3"), album("ドライブミュージック"), album("LIVE TOUR 2020")), (vec![], vec![], vec![(1, "live".to_string())]));
    let t = std::time::Instant::now();
    assert_eq!(list(&json!([[format!("うた{}", " (x)".repeat(4000)), "甲", "乙", "丙", "A", 200], ["うた", "甲", "乙", "丙", "B", 200]]), 1), []);
    assert!(t.elapsed().as_secs() < 5);
}

/// 同一份錄音只列一次，同一張專輯的優先；一張寫了演出者、一張沒寫的伴奏也是同一份，結尾多幾秒空白的也是。
#[test]
fn one_recording_is_listed_once() {
    let v = json!([["海へ", "星奈", "岡田", "詞", "精選", 251], ["海へ (off vocal)", "星奈", "岡田", "", "精選", 254], ["海へ (off vocal)", "星奈", "岡田", "詞", "單曲", 251], ["海へ (off vocal)", "", "岡田", "", "單曲", 251],
        ["海へ", "星奈", "岡田", "詞", "單曲", 251], ["海へ (Live)", "星奈", "岡田", "詞", "LIVE A", 270], ["海へ (Live)", "星奈", "岡田", "詞", "LIVE B", 290]]);
    let (_dir, db) = library(&v.as_array().unwrap().iter().collect::<Vec<_>>());
    let near = |i: usize| versions::find(&db, at(&db, i)).unwrap().iter().map(|x| ((0..7).find(|j| at(&db, *j) == x.0).unwrap(), x.1.join("+"))).collect::<Vec<_>>();
    let s = |x: usize, k: &str| (x, k.to_string());
    assert_eq!(near(0), [s(1, "inst"), s(5, "live"), s(6, "live")]);
    assert_eq!(near(4), [s(2, "inst"), s(5, "live"), s(6, "live")]);
    assert_eq!(near(2), [s(4, "plain"), s(5, "live"), s(6, "live")]);
}

/// 五萬首：`CROWD=<library.db 的複本>`。照原樣抽查，再混進知道答案的版本；量查詢的時間。會改寫那個檔案。
#[test]
#[ignore]
fn crowd() {
    let path = std::path::PathBuf::from(std::env::var("CROWD").unwrap());
    let mut db = lib::connect(&path).unwrap();
    let mut rng = fastrand::Rng::with_seed(std::env::var("SEED").map_or(9, |s| s.parse().unwrap()));
    let line = |db: &Connection, id: i64| -> String {
        db.query_row("SELECT t.title||' | '||t.artist||' | '||COALESCE((SELECT group_concat(c.role||':'||p.name,' ') FROM credits c JOIN people p ON p.id=c.person_id WHERE c.track_id=t.id AND c.role IN('composer','lyricist')),'')||' | '||t.dur||' | '||a.title FROM tracks t JOIN albums a ON a.id=t.album_id WHERE t.id=?", [id], |r| r.get(0)).unwrap()
    };
    let look = |db: &Connection, ids: &[i64]| -> (Vec<(i64, i64, String)>, Vec<f64>) {
        let (mut pairs, mut took) = (Vec::new(), Vec::new());
        for a in ids {
            let t = std::time::Instant::now();
            let l = versions::view(db, *a).unwrap();
            took.push(t.elapsed().as_secs_f64() * 1000.0);
            pairs.extend(l.as_array().unwrap().iter().map(|r| (*a, r["id"].as_i64().unwrap(), r["is"].to_string())));
        }
        took.sort_by(f64::total_cmp);
        (pairs, took)
    };
    let all = lib::ids(&db, "SELECT id FROM tracks ORDER BY id", vec![]).unwrap();
    let some: Vec<i64> = (0..4000).map(|_| all[rng.usize(..all.len())]).collect();
    let (pairs, t) = look(&db, &some);
    println!("原樣：查 {} 首，{} 對；中位 {:.1} ms、最慢一成 {:.1}、最慢 {:.1}", some.len(), pairs.len(), t[t.len() / 2], t[t.len() * 9 / 10], t[t.len() - 1]);
    for (a, b, k) in pairs.iter().take(120) {
        println!("{k}\n  {}\n  {}", line(&db, *a), line(&db, *b));
    }
    // 每張專輯挑一首，換成別首歌的版本；作者有時沒寫，作詞者常常沒寫
    let forms = [" (TV size)", " -TV ver.-", " (Instrumental)", " -off vocal ver.-", "（カラオケ）", " (Live)", " ～DJ KAZ mix～", " (2018 ver.)", " -Acoustic ver.-", " (Remastered)", "", " (Cover)", " ～after～", " II", " (Reprise)"];
    let mut origin: HashMap<String, (i64, usize)> = HashMap::new();
    for x in 0..3000usize {
        let (from, to) = (all[rng.usize(..all.len())], all[rng.usize(..all.len())]);
        let get = |id: i64| -> (String, Value) { db.query_row("SELECT path,json(tags) FROM files WHERE id=?", [id], |r| Ok((r.get(0)?, serde_json::from_str(&r.get::<_, String>(1)?).unwrap()))).unwrap() };
        let ((root, src), (path, mut tag)) = (get(from), get(to));
        if from == to || origin.contains_key(&root) || origin.contains_key(&path) || src["title"].as_str().unwrap().contains("ラジオ") {
            continue;
        }
        let form = x % forms.len();
        tag["title"] = json!(format!("{}{}", src["title"].as_str().unwrap(), forms[form]));
        for k in ["composer", "lyricist", "arranger"] {
            tag[k] = if rng.f64() < 0.35 { json!([]) } else { src[k].clone() };
        }
        // 空的那種是沒有標示的翻唱
        if !(10..=11).contains(&form) { tag["artist"] = src["artist"].clone(); }
        if form < 2 { tag["dur"] = json!(90); }
        origin.insert(root, (from, 99));
        origin.insert(path.clone(), (from, form));
        db.execute("UPDATE files SET tags=? WHERE path=?", (tag.to_string(), &path)).unwrap();
    }
    lib::rebuild(&mut db, &[]).unwrap();
    let song = |id: i64| -> Option<(i64, usize)> { origin.get(&db.query_row("SELECT path FROM files WHERE id=?", [id], |r| r.get::<_, String>(0)).unwrap()).copied() };
    let asked: Vec<i64> = origin.values().filter(|x| x.1 == 99).map(|x| x.0).collect();
    let (pairs, t) = look(&db, &asked);
    let real = |a: i64, b: i64| song(a).zip(song(b)).is_some_and(|(a, b)| a.0 == b.0 && b.1 < 12);
    let (good, odd): (Vec<_>, Vec<_>) = pairs.iter().partition(|p| real(p.0, p.1));
    println!("混進 {} 首（其中 {} 首是續作等陷阱）：找到 {}，不在答案裡 {}；中位 {:.1} ms、最慢 {:.1}", asked.len(), origin.values().filter(|x| (12..99).contains(&x.1)).count(), good.len(), odd.len(), t[t.len() / 2], t[t.len() - 1]);
    let mut by = [[0; 2]; 15];
    origin.values().filter(|x| x.1 < 99).for_each(|x| by[x.1][1] += 1);
    good.iter().for_each(|p| by[song(p.1).unwrap().1][0] += 1);
    forms.iter().zip(by).for_each(|(f, n)| println!("  「歌名{f}」 找到 {} / {}", n[0], n[1]));
    for (a, b, k) in &odd {
        println!("{k}\n  {}\n  {}", line(&db, *a), line(&db, *b));
    }
}

/// 幾百萬份有標準答案的真錄音：`MASS=<facts.tsv> WHO=<artists.tsv> OUT=<檔案>`。作品藏起來，只看標籤判斷，再和作品比。
/// `HIDE=c` 其中一邊沒寫作曲，`l` 沒寫作詞，`cl` 都沒寫；`ONE=1` 只有一邊知道作品。
#[test]
#[ignore]
fn mass() {
    use std::io::{BufRead, Write};
    struct Fact { song: [versions::Song; 2], works: Vec<u32>, comp: Vec<u32>, line: String }
    let open = |k: &str| std::io::BufReader::new(std::fs::File::open(std::env::var(k).unwrap()).unwrap());
    let who: HashMap<u32, String> = open("WHO").lines().map(|l| { let l = l.unwrap(); let (a, b) = l.split_once('\t').unwrap(); (a.parse().unwrap(), b.to_string()) }).collect();
    let (ja, hide) = (std::env::var_os("JA").is_some(), std::env::var("HIDE").unwrap_or_default());
    // 記憶體不夠時只看八分之一的歌名：`PART=0` 到 `7`，以第一個字母分
    let part: Option<u32> = std::env::var("PART").ok().map(|p| p.parse().unwrap());
    let judge_part = |t: &str| t.chars().take(3).flat_map(char::to_lowercase).map(u32::from).sum::<u32>() % 8;
    let nums = |s: &str| s.split(',').filter(|x| !x.is_empty()).map(|x| x.parse().unwrap()).collect::<Vec<u32>>();
    let list = |s: &str| nums(s).into_iter().map(|x| vec![x.to_string(), who.get(&x).cloned().unwrap_or_default()]).collect::<Vec<_>>();
    let mut all: HashMap<String, Vec<Fact>> = HashMap::new();
    for l in open("MASS").lines() {
        let l = l.unwrap();
        let c: Vec<&str> = l.splitn(9, '\t').collect();
        if part.is_some_and(|p| judge_part(c.last().unwrap_or(&"")) != p) { continue }
        if c.len() < 9 || c[6].is_empty() || ja && !c[8].chars().any(|c| ('ぁ'..='ヿ').contains(&c)) { continue }
        let (id, album) = (c[0].parse().unwrap(), c[1].parse::<i64>().unwrap());
        let make = |h: &str| versions::Song::new((id, if album == 0 { -id } else { album }), c[8], c[2].parse().unwrap(), [list(c[5]), if h.contains('c') { vec![] } else { list(c[6]) }, if h.contains('l') { vec![] } else { list(c[7]) }], vec![]);
        let song = make("");
        if song.key().is_empty() { continue }
        let line = format!("{}|{}s|w{}|a{}|c{}|l{}|專{}", c[8], c[2], c[4], list(c[5]).iter().map(|x| x[1].as_str()).collect::<Vec<_>>().join("・"), list(c[6]).iter().map(|x| x[1].as_str()).collect::<Vec<_>>().join("・"), list(c[7]).iter().map(|x| x[1].as_str()).collect::<Vec<_>>().join("・"), c[1]);
        all.entry(song.key().to_string()).or_default().push(Fact { works: nums(c[4]), comp: nums(c[6]), line, song: [song, make(&hide)] });
    }
    let mut out = std::io::BufWriter::new(std::fs::File::create(std::env::var("OUT").unwrap()).unwrap());
    let mut sets = [(); 4].map(|_| std::collections::HashSet::new());
    let mut rng = fastrand::Rng::with_seed(7);
    for l in all.values_mut() {
        rng.shuffle(l); l.truncate(300);
        for (i, a) in l.iter().enumerate() {
            for b in &l[i + 1..] {
                let hit = !versions::kinds(&a.song[0], &b.song[1], true).is_empty();
                let same = a.works.iter().any(|w| b.works.contains(w));
                let id = (a.works[0].min(b.works[0]), a.works[0].max(b.works[0]));
                if same { sets[usize::from(!hit)].insert((id.0, id.1)); }
                else if hit {
                    // 作曲者也完全不同的，才確定不是重複建檔
                    let real = !a.comp.iter().any(|c| b.comp.contains(c));
                    if sets[2 + usize::from(real)].insert(id) { writeln!(out, "{}\t{}\t{}", if real { "不同" } else { "重複?" }, a.line, b.line).unwrap(); }
                }
            }
        }
    }
    println!("作品：有列到的 {}、有漏的 {}；列了作品不同的一對：作曲者有相同的 {}、完全不同的 {}", sets[0].len(), sets[1].len(), sets[2].len(), sets[3].len());
}

/// 五萬首、每張都有線上資料、五百首同名時，查一首要多久：`QUICK=<library.db 的複本>`。
#[test]
#[ignore]
fn quick() {
    let db = lib::connect(&std::path::PathBuf::from(std::env::var("QUICK").unwrap())).unwrap();
    let time = |what: &str, ids: Vec<i64>| {
        let mut t: Vec<f64> = ids.iter().map(|i| { let t = std::time::Instant::now(); versions::view(&db, *i).unwrap(); t.elapsed().as_secs_f64() * 1000.0 }).collect();
        t.sort_by(f64::total_cmp);
        println!("{what}：{} 首，中位 {:.1} 毫秒、九成 {:.1}、最慢 {:.1}", t.len(), t[t.len() / 2], t[t.len() * 9 / 10], t[t.len() - 1]);
    };
    time("隨便挑", lib::ids(&db, "SELECT id FROM tracks ORDER BY id*7919%50021 LIMIT 400", vec![]).unwrap());
    time("五百首同名的", lib::ids(&db, "SELECT id FROM tracks WHERE title='光' LIMIT 30", vec![]).unwrap());
}
