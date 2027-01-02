//! tests/test_library.py 與 tests/test_hostile.py 裡不需要 mpv 的部分。
mod common;
use common::{has_ffmpeg, make};
use rondo_core::search::Index;
use rondo_core::library as lib;
use rondo_core::{edit, playlist as pl, rule, tags, undo};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

fn scan(db: &Path, cache: &Path, roots: &[&Path]) -> lib::Summary {
    let roots: Vec<String> = roots.iter().map(|r| r.to_str().unwrap().to_string()).collect();
    lib::scan(db, cache, &roots, &|_, _, _| (), Some(2)).unwrap()
}

fn titles(v: &[Value]) -> Vec<&str> {
    v.iter().map(|x| x["title"].as_str().unwrap()).collect()
}

#[test]
fn scan_rescan_and_removal() {
    if !has_ffmpeg() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let (root, db_path, cache) = (tmp.path().join("音樂"), tmp.path().join("l.db"), tmp.path().join("covers"));
    fs::create_dir(&cache).unwrap();
    let one = root.join("A/DISC1/01.flac");
    make(&one, 0.2, 440, &[("title", "一"), ("artist", "くろむ (CV. 東山奈央)"), ("album", "A"), ("album_artist", "X"), ("track", "1")]);
    make(&root.join("A/DISC2/01.flac"), 0.2, 440, &[("title", "二"), ("artist", "東山 奈央"), ("album", "A"), ("album_artist", "X"), ("track", "1")]);
    make(&root.join("B/03 - 無標題.flac"), 0.2, 440, &[]);
    let go = || scan(&db_path, &cache, &[&root]);
    assert_eq!(go(), lib::Summary { added: 3, total: 3, covers: 2, redone: true, ..Default::default() });

    let db = lib::connect(&db_path).unwrap();
    let a = lib::albums(&db).unwrap().into_iter().find(|x| x["title"] == "A").unwrap();
    assert_eq!(a["n"], 2);
    let aid = a["id"].as_i64().unwrap();
    let tracks = lib::album(&db, aid).unwrap().unwrap()["tracks"].clone();
    assert_eq!([&tracks[0]["disc"], &tracks[0]["title"], &tracks[1]["disc"], &tracks[1]["title"]], [&json!(1), &json!("一"), &json!(2), &json!("二")]);
    let p = Index::build(&db).unwrap().find(&db, "東山奈央").unwrap()["people"][0].clone();
    assert_eq!(p["n"], 2);
    let chars = lib::person(&db, p["id"].as_i64().unwrap()).unwrap().unwrap()["characters"].clone();
    assert_eq!((chars.as_array().unwrap().len(), &chars[0]["name"]), (1, &json!("くろむ")));
    assert_eq!(Index::build(&db).unwrap().find(&db, "無標題").unwrap()["tracks"][0]["no"], 3);

    let id = tracks[0]["id"].as_i64().unwrap();
    lib::like(&db, id, true).unwrap();
    let before = fs::read(&one).unwrap();
    assert_eq!(go().added, 0); // 沒有變動也要能重新掃描
    assert_eq!(lib::track_ids(&db, "liked").unwrap(), [id]);
    assert_eq!(fs::read(&one).unwrap(), before);
    lib::like(&db, id, false).unwrap();
    assert!(lib::track_ids(&db, "liked").unwrap().is_empty());

    fs::remove_file(root.join("A/DISC2/01.flac")).unwrap();
    assert_eq!(go().removed, 1);
    assert_eq!(lib::album(&db, aid).unwrap().unwrap()["n"], 1);

    // 磁碟沒接上時，不能把整個音樂庫清空
    fs::rename(&root, tmp.path().join("moved")).unwrap();
    go();
    assert_eq!(lib::albums(&db).unwrap().len(), 2);
    // 從清單移除的資料夾才清掉
    scan(&db_path, &cache, &[]);
    assert!(lib::albums(&db).unwrap().is_empty());
}

#[test]
fn bad_stored_row_does_not_stop_rebuild() {
    let tmp = tempfile::tempdir().unwrap();
    let mut db = lib::connect(&tmp.path().join("l.db")).unwrap();
    let rows = [r#"{"title": "壞", "rate": 1180591620717411303424, "dur": Infinity, "track": 1180591620717411303424}"#, r#"{"title": "好", "rate": 44100}"#, "壞掉的 JSON"];
    for (i, t) in rows.iter().enumerate() {
        db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,0,0,?,0)", (format!("/a/{i}.flac"), t)).unwrap();
    }
    lib::rebuild(&mut db, &[]).unwrap();
    let got = lib::tracks(&db, "all", 200, 0).unwrap();
    let mut t = titles(&got);
    t.sort();
    assert_eq!(t, ["2", "壞", "好"]);
}

fn chunk(id: &[u8; 4], body: &[u8], n: Option<u64>) -> Vec<u8> {
    let mut out = [id.as_slice(), &n.unwrap_or(body.len() as u64).to_be_bytes(), body].concat();
    if body.len() % 2 == 1 {
        out.push(0);
    }
    out
}

fn dff(chunks: &[u8]) -> Vec<u8> {
    [b"FRM8".as_slice(), &(4 + chunks.len() as u64).to_be_bytes(), b"DSD ", chunks].concat()
}

#[test]
fn dff_lengths() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("a.dff");
    let name = b"\x8b\xc8\x96\xbc"; // 曲名（Shift-JIS）
    let diti = [&(name.len() as u32).to_be_bytes()[..], name].concat();
    let title = |bytes: Vec<u8>| {
        fs::write(&p, bytes).unwrap();
        tags::read(&p)["title"].as_str().unwrap().to_string()
    };
    assert_eq!(title(dff(&chunk(b"DIIN", &[chunk(b"XXXX", b"abc", None), chunk(b"DITI", &diti, None)].concat(), None))), "曲名");
    for n in [u64::MAX, 1 << 63, 1 << 40] {
        assert_eq!(title(dff(&chunk(b"XXXX", b"ab", Some(n)))), "a");
        assert_eq!(title(dff(&chunk(b"DIIN", &chunk(b"DITI", &diti, Some(n)), None))), "a");
    }
}

#[test]
fn bad_file_does_not_stop_scan() {
    if !has_ffmpeg() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let (root, cache, db_path) = (tmp.path().join("m"), tmp.path().join("c"), tmp.path().join("l.db"));
    fs::create_dir(&cache).unwrap();
    make(&root.join("CD99999999999999999999/x.flac"), 0.2, 440, &[("track", &"9".repeat(30)), ("title", "好")]);
    assert_eq!(scan(&db_path, &cache, &[&root]).errors, 0);
    let db = lib::connect(&db_path).unwrap();
    assert_eq!(titles(&lib::tracks(&db, "all", 200, 0).unwrap()), ["好"]);
}

/// 層層相疊、長度造假的區塊不能讓程式用光堆疊或記憶體。
#[test]
fn nested_and_oversized_boxes() {
    let tmp = tempfile::tempdir().unwrap();
    let mut deep = Vec::new();
    for _ in 0..200_000 {
        deep.extend_from_slice(&[0, 0, 0, 0]);
        deep.extend_from_slice(b"moov");
    }
    let ftyp = [&16u32.to_be_bytes()[..], b"ftypM4A \0\0\0\0"].concat();
    for (name, body) in [("deep.m4a", deep), ("huge.m4a", [&u32::MAX.to_be_bytes()[..], b"moov", &[0xff; 64]].concat())] {
        let p = tmp.path().join(name);
        fs::write(&p, [&ftyp[..], &body].concat()).unwrap();
        assert_eq!(tags::read(&p)["title"], json!(name.trim_end_matches(".m4a")));
        assert!(tags::picture(&p).is_none());
    }
    // 宣稱有 256 MB 的 ID3
    let p = tmp.path().join("big.mp3");
    fs::write(&p, b"ID3\x04\0\0\x7f\x7f\x7f\x7fTIT2\x7f\x7f\x7f\x7f\0\0\x03x").unwrap();
    assert_eq!(tags::read(&p)["title"], "big");
}

/// 第一次掃描時全部同時加入：最近加入改看檔案時間。播放紀錄少時首頁用其他內容補足。
#[test]
fn home_is_useful_on_the_first_day() {
    let tmp = tempfile::tempdir().unwrap();
    let mut db = lib::connect(&tmp.path().join("library.db")).unwrap();
    for i in 0..60i64 {
        for n in 0..=i % 3 {
            let t = json!({"ok": true, "title": format!("曲{n}"), "album": format!("專輯{i:02}"), "artist": [format!("演者{}", i % 20)], "track": n + 1, "dur": 60});
            // 檔案時間和名稱順序無關；最後兩張是後來才加入的，但檔案很舊
            let (mtime, added) = if i >= 58 { (1.0, 200.0 + i as f64) } else { (1000.0 + ((i * 7) % 58) as f64, 100.0) };
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,?,0,?,?)", (format!("/a/{i}/{n}.flac"), mtime, t.to_string(), added)).unwrap();
        }
    }
    lib::rebuild(&mut db, &[]).unwrap();
    db.execute("INSERT INTO plays SELECT path,5 FROM tracks LIMIT 1", []).unwrap();
    let titles = |v: &Value| v.as_array().unwrap().iter().map(|a| a["title"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let mut want: Vec<i64> = (0..58).collect();
    want.sort_by_key(|i| -((i * 7) % 58));
    let want: Vec<String> = [59, 58].into_iter().chain(want).map(|i| format!("專輯{i:02}")).collect();
    let home = rondo_core::browse::home(&db).unwrap();
    assert_eq!(titles(&home["added"]), want[..36]);
    assert_eq!(titles(&json!(rondo_core::browse::albums(&db, &Default::default()).unwrap())), want);
    let (random, added) = (titles(&home["random"]), titles(&home["added"]));
    assert!(random.len() == 18 && random.iter().all(|t| !added.contains(t)) && titles(&rondo_core::browse::home(&db).unwrap()["random"]) == random);
    let (fav, most) = (home["people"].as_array().unwrap(), home["most"].as_array().unwrap());
    assert!(fav.len() == 1 && most.len() == 19 && most.iter().all(|p| p["id"] != fav[0]["id"]), "{home}");
}

#[test]
fn a_newer_library_is_left_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("library.db");
    let db = lib::open(&path).unwrap();
    db.execute_batch("PRAGMA user_version=99").unwrap();
    drop(db);
    assert!(lib::open(&path).unwrap_err().contains("較新版"));
}

/// 掃描到一半沒有權限或硬碟拔掉的資料夾，裡面的歌不能當成被刪除；打不開的檔案下次要再讀。
#[test]
fn unreadable_places_are_not_deleted_songs() {
    if !common::has_ffmpeg() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let (db_path, root, cache) = (tmp.path().join("library.db"), tmp.path().join("音樂 ひかり"), tmp.path().join("covers"));
    for d in ["開", "鎖"] {
        make(&root.join(d).join("歌 うた.flac"), 0.2, 440, &[("title", d)]);
    }
    let go = || scan(&db_path, &cache, &[&root]);
    assert_eq!(go().total, 2);
    let lock = |p: &Path, on: bool| {
        #[cfg(unix)]
        fs::set_permissions(p, std::os::unix::fs::PermissionsExt::from_mode(if on { 0 } else { 0o755 })).unwrap();
        #[cfg(windows)]
        assert!(std::process::Command::new("icacls").arg(p).args(if on { ["/deny", "*S-1-1-0:(RX)"] } else { ["/remove:d", "*S-1-1-0"] }).stdout(std::process::Stdio::null()).status().unwrap().success());
    };
    lock(&root.join("鎖"), true);
    if fs::read_dir(root.join("鎖")).is_ok() {
        return; // Linux 的 root 什麼都讀得到
    }
    let s = go();
    lock(&root.join("鎖"), false);
    assert_eq!((s.removed, s.lost, s.total), (0, 1, 1));
    let db = lib::connect(&db_path).unwrap();
    let count = || lib::track_ids(&db, "all").unwrap().len();
    assert_eq!(count(), 2);

    let new = root.join("開/新的.flac");
    make(&new, 0.2, 440, &[("title", "新的")]);
    lock(&new, true);
    let s = go();
    lock(&new, false);
    assert_eq!((s.errors, count()), (1, 2));
    let s = go();
    assert_eq!((s.added, s.errors, count()), (1, 0, 3));
}

/// 0.7 以前「A with B」是一個人。更新後拆成兩個人，最愛與播放紀錄都還在，團名不拆。
#[test]
fn with_is_two_people_after_an_update() {
    let tmp = tempfile::tempdir().unwrap();
    let mut db = lib::connect(&tmp.path().join("l.db")).unwrap();
    for (i, who) in ["Aimer with chelly", "Aimer", "MAN WITH A MISSION"].iter().enumerate() {
        let t = json!({"title": format!("歌{i}"), "album": "合輯", "artist": [who], "ok": true, "dur": 200.0}).to_string();
        db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,0,0,?,0)", (format!("/a/{i}.flac"), t)).unwrap();
    }
    lib::rebuild(&mut db, &["/a".into()]).unwrap();
    let id = lib::ids(&db, "SELECT id FROM tracks WHERE title='歌0'", vec![]).unwrap()[0];
    // 排成舊版的樣子
    db.execute_batch(&format!("INSERT INTO people(key,name,n) VALUES('aimerwithchelly','Aimer with chelly',1);
        DELETE FROM credits WHERE track_id={id}; INSERT INTO credits SELECT {id},id,'artist',NULL,0 FROM people WHERE key='aimerwithchelly';
        INSERT INTO kv VALUES('names','2') ON CONFLICT(k) DO UPDATE SET v='2'; INSERT INTO plays VALUES('/a/0.flac',1),('/a/0.flac',2)")).unwrap();
    lib::like(&db, id, true).unwrap();
    let was = db.query_row("SELECT group_concat(id||path||tags) FROM files", [], |r| r.get::<_, String>(0)).unwrap();
    assert!(lib::refresh(&mut db, &["/a".into()]).unwrap());
    let people = |id: i64| -> Vec<String> { lib::rows(&db, "SELECT p.name FROM credits c JOIN people p ON p.id=c.person_id WHERE c.track_id=? ORDER BY c.pos", vec![id.into()]).unwrap().iter().map(|x| x["name"].as_str().unwrap().to_string()).collect() };
    assert_eq!(people(id), ["Aimer", "chelly"]);
    let band = lib::ids(&db, "SELECT id FROM tracks WHERE title='歌2'", vec![]).unwrap()[0];
    assert_eq!(people(band), ["MAN WITH A MISSION"]);
    let count = |sql: &str| db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!((count("SELECT n FROM people WHERE key='aimer'"), count("SELECT n FROM people WHERE key='aimerwithchelly'")), (2, 0));
    assert_eq!((lib::track_ids(&db, "liked").unwrap(), count("SELECT COUNT(*) FROM plays WHERE path='/a/0.flac'")), (vec![id], 2));
    // 顯示的文字與讀到的標籤照原樣
    assert_eq!(lib::ids(&db, "SELECT id FROM tracks WHERE artist='Aimer with chelly'", vec![]).unwrap(), [id]);
    assert_eq!(db.query_row("SELECT group_concat(id||path||tags) FROM files", [], |r| r.get::<_, String>(0)).unwrap(), was);
}

/// 拆人名的規則改過：名下的歌變了的人，線上資料重查，Bangumi 的也是；沒變的、使用者選過的不動。
#[test]
fn people_whose_songs_changed_are_looked_up_again() {
    let tmp = tempfile::tempdir().unwrap();
    let mut db = lib::connect(&tmp.path().join("library.db")).unwrap();
    for who in ["甲", "乙", "丙"] {
        db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", [format!("/m/{who}.flac"), json!({"ok": true, "title": who, "artist": [who], "album": "輯", "track": 1, "dur": 100}).to_string()]).unwrap();
    }
    lib::rebuild(&mut db, &[]).unwrap();
    db.execute_batch("DELETE FROM credits WHERE person_id IN (SELECT id FROM people WHERE name IN ('甲','丙')); DELETE FROM kv WHERE k='names';
        INSERT INTO x_item(kind,key,state,by) VALUES('person','甲','ok','auto'),('wiki','甲','ok','auto'),('bgm:person','甲','ok','auto'),('bgm:person','乙','ok','auto'),('person','丙','ok','user'),('wiki','丙','ok','auto')").unwrap();
    assert!(lib::refresh(&mut db, &[]).unwrap());
    let left: Vec<String> = db.prepare("SELECT kind||key FROM x_item ORDER BY 1").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    assert_eq!(left, ["bgm:person乙", "person丙", "wiki丙"]);
}


/// 0.8.0 以前把「歌愛ユキ」記成「愛ユキ」。更新後，自己放在錯的名字上的東西都要跟到對的名字；真的叫那個名字的人、和人名無關的都不動。
#[test]
fn what_was_put_on_a_cut_name_follows_it() {
    let tmp = tempfile::tempdir().unwrap();
    let mut db = lib::connect(&tmp.path().join("l.db")).unwrap();
    let roots = ["/a".to_string()];
    // （以前拆出來的, 標籤裡真正寫的）
    let all = [("愛ユキ", "歌愛ユキ"), ("稲葉曇 feat. 愛ユキ", "稲葉曇 feat. 歌愛ユキ"), ("Kaai Yuki", "Kaai Yuki"), ("広場 淳", "歌広場 淳"), ("JUN", "JUN"),
        ("Point", "Vocal Point"), ("Point", "Point"), ("い手", "歌い手"), ("歌組", "歌組 (ユニット)"), ("組", "歌組"), ("歌麿", "歌麿 (絵師)"), ("麿", "歌麿"), ("別人", "別人"), (":東山奈央", "C.V.：東山奈央")];
    let put = |db: &rusqlite::Connection, i: usize, who: &str| {
        let t = json!({"title": format!("曲{i}"), "album": format!("盤{i}"), "artist": [who], "ok": true, "dur": 200.0}).to_string();
        db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?1,0,0,?2,0) ON CONFLICT(path) DO UPDATE SET tags=?2", (format!("/a/{i}.flac"), t)).unwrap();
    };
    // 用以前拆出來的名字建索引，就和舊版的一樣
    all.iter().enumerate().for_each(|(i, x)| put(&db, i, x.0));
    lib::rebuild(&mut db, &roots).unwrap();
    let id = |db: &rusqlite::Connection, name: &str| lib::ids(db, "SELECT id FROM people WHERE key=?", vec![rondo_core::names::key(name).into()]).unwrap()[0];
    let set = |db: &mut rusqlite::Connection, who: &str, v: Value| { let i = id(db, who); let r = edit::change(db, "person", &[i], v.as_object().unwrap()).unwrap(); lib::rebuild(db, &roots).unwrap(); r.1 };
    let yuki = id(&db, "愛ユキ");
    // 改名、別人併進來、只分走一首、標籤、智慧清單、手動配對（連同查到的照片）
    let renamed = set(&mut db, "愛ユキ", json!({"name": "ユキ（歌愛）"})).unwrap();
    let v = json!({"merge": yuki});
    set(&mut db, "Kaai Yuki", v);
    let one = lib::ids(&db, "SELECT id FROM tracks WHERE title='曲1'", vec![]).unwrap();
    set(&mut db, "愛ユキ", json!({"apart": {"name": "別のユキ", "tracks": one}}));
    let tag = pl::make_tag(&db, "常聽").unwrap();
    for who in ["愛ユキ", "広場 淳", "Point", "い手", ":東山奈央"] { pl::set_tag(&db, tag, "person", &[id(&db, who)], true).unwrap(); }
    for who in ["愛ユキ", "い手"] { assert!(rondo_core::mute::set(&db, "person", id(&db, who), true).unwrap()); }
    let list = json!({"rules": [{"f": "person", "op": "is", "v": "愛ユキ"}, {"f": "title", "op": "has", "v": "愛ユキ"}], "all": false}).to_string();
    db.execute("INSERT INTO pl_list(name,rule) VALUES('ユキ',?)", [list]).unwrap();
    for (kind, key, by) in [("person", "愛ユキ", "user"), ("wiki", "愛ユキ", "auto"), ("person", "い手", "auto"), ("person", "歌組", "user"), ("person", "組", "user")] {
        db.execute("INSERT INTO x_item(kind,key,state,ref,by,due) VALUES(?1,?2,'ok',?2,?3,9e9)", (kind, key, by)).unwrap();
    }
    // 併到別人身上的，以及自己已經把對的、錯的併在一起的
    let v = json!({"merge": id(&db, "JUN")});
    set(&mut db, "広場 淳", v);
    let v = json!({"merge": id(&db, "歌組")});
    set(&mut db, "組", v);
    let v = json!({"merge": id(&db, "麿")});
    set(&mut db, "歌麿", v);
    set(&mut db, "麿", json!({"name": "うたまろ"}));
    // 最愛、播放紀錄照原樣。自己改過歌手的那首，表單預先填好的就是切壞的名字，所以還是同一個人
    lib::like(&db, one[0], true).unwrap();
    lib::played(&db, one[0], 5.0).unwrap();
    let last = lib::ids(&db, "SELECT id FROM tracks WHERE title='曲12'", vec![]).unwrap();
    edit::set(&mut db, "track", &last, json!({"artist": [{"name": "愛ユキ", "char": "自己打的"}], "genre": "Pop"}).as_object().unwrap()).unwrap();

    // 換成新版：標籤裡其實是這樣寫的
    all.iter().enumerate().for_each(|(i, x)| put(&db, i, x.1));
    lib::kv_set(&db, "names", &json!(3)).unwrap();
    let who = |db: &rusqlite::Connection| -> Vec<String> { lib::rows(db, "SELECT t.title||' '||group_concat(p.name,'+' ORDER BY c.pos) s FROM credits c JOIN people p ON p.id=c.person_id JOIN tracks t ON t.id=c.track_id GROUP BY t.id ORDER BY t.id", vec![]).unwrap().iter().map(|x| x["s"].as_str().unwrap().into()).collect() };
    let list = |db: &rusqlite::Connection, sql: &str| -> Vec<String> { db.prepare(sql).unwrap().query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap() };
    let mine = "SELECT id||path||tags FROM files UNION ALL SELECT path||at FROM likes UNION ALL SELECT path||at FROM plays UNION ALL SELECT key||field||value||at FROM lb_edit WHERE kind='track' AND field NOT LIKE 'who:%'";
    let was: Vec<String> = list(&db, mine).iter().map(|x| x.replace("\"name\":\"愛ユキ\"", "\"name\":\"歌愛ユキ\"")).collect();
    for again in [true, false] {
        assert_eq!(lib::refresh(&mut db, &roots).unwrap(), again);
        assert_eq!(who(&db), ["曲0 ユキ（歌愛）", "曲1 稲葉曇+別のユキ", "曲2 ユキ（歌愛）", "曲3 JUN", "曲4 JUN", "曲5 Vocal Point", "曲6 Point", "曲7 歌い手", "曲8 歌組", "曲9 歌組", "曲10 うたまろ", "曲11 うたまろ", "曲12 ユキ（歌愛）", "曲13 東山奈央"]);
        assert_eq!(id(&db, "歌愛ユキ"), yuki, "開著的頁面與電台記的是編號");
        assert_eq!(list(&db, "SELECT key||' '||name FROM pl_tagged ORDER BY key"), ["jun JUN", "point Point", "東山奈央 東山奈央", "歌い手 歌い手", "歌広場淳 歌広場 淳", "歌愛ユキ 歌愛ユキ"]);
        assert_eq!(list(&db, "SELECT key FROM lb_mute_who ORDER BY key"), ["歌い手", "歌愛ユキ"], "電台不播的人");
        assert_eq!(list(&db, "SELECT kind||' '||key||' '||ref FROM x_item WHERE kind<>'album' ORDER BY 1"), ["person 歌愛ユキ 愛ユキ", "person 歌組 歌組", "person 組 組", "wiki 歌愛ユキ 愛ユキ"]);
        let r: Value = serde_json::from_str(&list(&db, "SELECT rule FROM pl_list")[0]).unwrap();
        assert_eq!((&r["rules"][0]["v"], &r["rules"][1]["v"]), (&json!("歌愛ユキ"), &json!("愛ユキ")));
        assert_eq!(rule::run(&db, &rule::Rule::parse(&r).unwrap(), 1).unwrap().len(), 3);
        assert_eq!(pl::tag_view(&db, tag).unwrap().unwrap()["gone"], json!([]), "標籤頁不能說有人不見了");
        assert_eq!(list(&db, mine), was);
    }
    // 改名那一次還可以復原
    let hit = undo::run(&mut db, renamed, &roots).unwrap();
    assert_eq!((hit.done, hit.skipped), (1, 0));
    lib::rebuild(&mut db, &roots).unwrap();
    assert_eq!(who(&db)[0], "曲0 歌愛ユキ");
}

/// 0.8.0 以前把「μ's [高坂穂乃果(CV.新田恵海)、絢瀬絵里(CV.南條愛乃)]」拆成「μ's [高坂穂乃果」與「絢瀬絵里(CV.南條愛乃)]」。
/// 放在這種壞名字上的標籤、手動配對、智慧清單與併進來的人跟到對的人；改名、併走、拆開是為了收拾壞名字，不能套到對的人身上。
#[test]
fn what_was_put_on_a_broken_name_goes_to_the_right_person() {
    let tmp = tempfile::tempdir().unwrap();
    let mut db = lib::connect(&tmp.path().join("l.db")).unwrap();
    let roots = ["/a".to_string()];
    // （舊版拆出來一樣的寫法, 標籤裡真正寫的）；「‖」是兩個值，CV 中間多一個空白就不算標示，鍵不變
    let all = [("μ's [高坂穂乃果(CV.新田恵海)‖絢瀬絵里(CV.南條愛乃)]", "μ's [高坂穂乃果(CV.新田恵海)、絢瀬絵里(CV.南條愛乃)]"), ("南條愛乃", "南條愛乃"), ("Yoshino", "Yoshino"),
        ("国木田花丸(C  V.高槻かなこ) from Aqours", "国木田花丸(CV.高槻かなこ) from Aqours"), ("くろむ【C  V:東山奈央】", "くろむ【CV:東山奈央】"), ("東山奈央", "東山奈央"),
        ("レム【C  V:水瀬いのり】", "レム【CV:水瀬いのり】"), ("水瀬いのり", "水瀬いのり")];
    let put = |db: &rusqlite::Connection, i: usize, who: &str| {
        let t = json!({"title": format!("曲{i}"), "album": format!("盤{i}"), "artist": who.split('‖').collect::<Vec<_>>(), "ok": true, "dur": 200.0}).to_string();
        db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?1,0,0,?2,0) ON CONFLICT(path) DO UPDATE SET tags=?2", (format!("/a/{i}.flac"), t)).unwrap();
    };
    all.iter().enumerate().for_each(|(i, x)| put(&db, i, x.0));
    lib::rebuild(&mut db, &roots).unwrap();
    let id = |db: &rusqlite::Connection, name: &str| lib::ids(db, "SELECT id FROM people WHERE key=? AND n>0", vec![rondo_core::names::key(name).into()]).unwrap()[0];
    let set = |db: &mut rusqlite::Connection, who: &str, v: Value| { let i = id(db, who); edit::set(db, "person", &[i], v.as_object().unwrap()).unwrap(); lib::rebuild(db, &roots).unwrap(); };
    let tag = pl::make_tag(&db, "常聽").unwrap();
    for who in ["絢瀬絵里(CV.南條愛乃)]", "μ's [高坂穂乃果", "くろむ【CV:東山奈央】"] { pl::set_tag(&db, tag, "person", &[id(&db, who)], true).unwrap(); }
    db.execute("INSERT INTO pl_list(name,rule) VALUES('單',?)", [json!({"rules": [{"f": "person", "op": "is", "v": rondo_core::names::key("絢瀬絵里(CV.南條愛乃)]")}]}).to_string()]).unwrap();
    db.execute("INSERT INTO x_item(kind,key,state,ref,by,due) VALUES('person',?,'ok','高槻','user',9e9)", [rondo_core::names::key("国木田花丸(CV.高槻かなこ) from Aqours")]).unwrap();
    // 改名去掉多出來的「]」、把別的寫法併進來；自己併到對的人、自己拆成兩個人
    set(&mut db, "絢瀬絵里(CV.南條愛乃)]", json!({"name": "絢瀬絵里 (南條愛乃)"}));
    let v = json!({"merge": id(&db, "絢瀬絵里(CV.南條愛乃)]")});
    set(&mut db, "Yoshino", v);
    let v = json!({"merge": id(&db, "東山奈央")});
    set(&mut db, "くろむ【CV:東山奈央】", v);
    set(&mut db, "レム【CV:水瀬いのり】", json!({"split": ["レム", "水瀬いのり"]}));

    all.iter().enumerate().for_each(|(i, x)| put(&db, i, x.1));
    lib::kv_set(&db, "names", &json!(3)).unwrap();
    assert!(lib::refresh(&mut db, &roots).unwrap());
    let list = |sql: &str| -> Vec<String> { db.prepare(sql).unwrap().query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap() };
    assert_eq!(list("SELECT t.title||' '||group_concat(p.name||COALESCE('<'||h.name,''),'+' ORDER BY c.pos) FROM credits c JOIN people p ON p.id=c.person_id LEFT JOIN people h ON h.id=c.char_id JOIN tracks t ON t.id=c.track_id GROUP BY t.id ORDER BY t.id"),
        ["曲0 μ's+新田恵海<高坂穂乃果+南條愛乃<絢瀬絵里", "曲1 南條愛乃", "曲2 南條愛乃", "曲3 高槻かなこ<国木田花丸+Aqours", "曲4 東山奈央<くろむ", "曲5 東山奈央", "曲6 水瀬いのり<レム", "曲7 水瀬いのり"]);
    let on: Vec<String> = pl::tag_view(&db, tag).unwrap().unwrap()["people"].as_array().unwrap().iter().map(|p| p["name"].as_str().unwrap().into()).collect();
    assert_eq!(on, ["南條愛乃", "東山奈央", "高坂穂乃果"]);
    assert_eq!(list("SELECT key||' '||ref FROM x_item WHERE kind='person'"), ["高槻かなこ 高槻"]);
    let r: Value = serde_json::from_str(&list("SELECT rule FROM pl_list")[0]).unwrap();
    assert_eq!((&r["rules"][0]["v"], rule::run(&db, &rule::Rule::parse(&r).unwrap(), 1).unwrap().len()), (&json!("南條愛乃"), 3));
}

/// 0.8.0 的音樂庫：每首歌寫的（那時候拆出來的名字, 標籤裡真正寫的）。`update` 換成新版。
struct Older {
    _tmp: tempfile::TempDir,
    db: rusqlite::Connection,
    songs: Vec<[&'static str; 2]>,
}

const AT: &str = "/a";

impl Older {
    fn new(songs: &[[&'static str; 2]]) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("library.db");
        let mut me = Self { _tmp: tmp, db: lib::connect(&path).unwrap(), songs: songs.to_vec() };
        me.write(0);
        me.redo();
        me
    }
    fn write(&self, which: usize) {
        for (i, x) in self.songs.iter().enumerate() {
            let t = json!({"title": format!("曲{i}"), "album": format!("盤{i}"), "artist": x[which].split('‖').collect::<Vec<_>>(), "ok": true, "dur": 200.0}).to_string();
            self.db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?1,0,0,?2,0) ON CONFLICT(path) DO UPDATE SET tags=?2", (format!("{AT}/{i}.flac"), t)).unwrap();
        }
    }
    fn redo(&mut self) {
        lib::rebuild(&mut self.db, &[AT.into()]).unwrap();
    }
    fn update(&mut self) {
        self.write(1);
        lib::kv_set(&self.db, "names", &json!(3)).unwrap();
        assert!(lib::refresh(&mut self.db, &[AT.into()]).unwrap());
        rondo_core::upkeep::rekey(&self.db).unwrap();
    }
    fn list(&self, sql: &str) -> Vec<String> {
        self.db.prepare(sql).unwrap().query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap()
    }
    fn id(&self, name: &str) -> i64 {
        lib::ids(&self.db, "SELECT id FROM people WHERE key=?", vec![rondo_core::names::key(name).into()]).unwrap()[0]
    }
    fn fix(&mut self, kind: &str, id: i64, v: Value) -> Option<i64> {
        let r = edit::change(&mut self.db, kind, &[id], v.as_object().unwrap()).unwrap().1;
        self.redo();
        r
    }
    fn set(&mut self, who: &str, v: Value) -> Option<i64> {
        self.fix("person", self.id(who), v)
    }
    fn merge(&mut self, who: &str, to: &str) {
        self.set(who, json!({"merge": self.id(to)}));
    }
    fn song(&self, i: usize) -> i64 {
        lib::ids(&self.db, "SELECT id FROM tracks WHERE title=?", vec![format!("曲{i}").into()]).unwrap()[0]
    }
    /// 每首歌的演出者，和畫面上一樣。
    fn who(&self) -> Vec<String> {
        self.list("SELECT t.title||' '||group_concat(p.name,'+' ORDER BY c.pos) FROM credits c JOIN people p ON p.id=c.person_id JOIN tracks t ON t.id=c.track_id WHERE c.role='artist' GROUP BY t.id ORDER BY t.id")
    }
    fn tag(&self, name: &str, who: &str) -> i64 {
        let tag = pl::make_tag(&self.db, name).unwrap();
        pl::set_tag(&self.db, tag, "person", &[self.id(who)], true).unwrap();
        tag
    }
    fn tagged(&self, tag: i64) -> usize {
        pl::tag_tracks(&self.db, tag).unwrap().unwrap().len()
    }
    fn smart(&self, op: &str, who: &str) -> i64 {
        let r = json!({"rules": [{"f": "person", "op": op, "v": rondo_core::names::key(who)}]});
        pl::create(&self.db, who, Some(&rule::Rule::parse(&r).unwrap()), None).unwrap()
    }
    fn listed(&self, id: i64) -> usize {
        pl::tracks(&self.db, id).unwrap().unwrap().len()
    }
    /// 使用者選過的線上資料；`id` 是空的就是不要配對。
    fn pick(&self, kind: &str, key: &str, id: &str, by: &str) {
        self.db.execute("INSERT INTO x_item(kind,key,state,ref,by,due) VALUES(?1,?2,CASE ?3 WHEN '' THEN 'off' ELSE 'ok' END,?3,?4,9e12)", [kind, key, id, by]).unwrap();
    }
}

/// 更正的表單預先填好的就是切壞的名字：只多加一個人就存起來的歌、專輯，以及拆開與分開之後的名字，更新後還是同一個人。
#[test]
fn what_was_filled_in_with_a_cut_name_is_still_the_same_person() {
    let same = ["愛ユキ", "歌愛ユキ"];
    let mut l = Older::new(&[same, same, same, same, ["愛ユキ＋初音ミク", "歌愛ユキ＋初音ミク"], ["ユキ", "ユキ"]]);
    let yuki = l.id("愛ユキ");
    l.set("愛ユキ", json!({"name": "ユキちゃん"}));
    let (tag, list) = (l.tag("常聽", "愛ユキ"), l.smart("is", "愛ユキ"));
    let more = l.fix("track", l.song(1), json!({"artist": [{"name": "愛ユキ"}, {"name": "可不", "char": "愛ユキ"}]})).unwrap();
    l.fix("track", l.song(2), json!({"composer": [{"name": "愛ユキ"}, {"name": "ツミキ"}]}));
    let album = lib::ids(&l.db, "SELECT id FROM albums WHERE title='盤3'", vec![]).unwrap()[0];
    l.fix("album", album, json!({"artist": [{"name": "愛ユキ"}, {"name": "可不"}]}));
    l.set("愛ユキ＋初音ミク", json!({"split": ["愛ユキ", "初音ミク"]}));
    let one = l.song(5);
    l.set("ユキ", json!({"apart": {"name": "愛ユキ", "tracks": [one]}}));
    let (was, credits) = (l.who(), "SELECT COUNT(DISTINCT person_id) FROM (SELECT person_id FROM credits UNION SELECT person_id FROM album_artists)");
    assert_eq!((was[1].as_str(), was[4].as_str(), was[5].as_str()), ("曲1 ユキちゃん+可不", "曲4 ユキちゃん+初音ミク", "曲5 ユキちゃん"));
    let people = l.db.query_row(credits, [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!((l.tagged(tag), l.listed(list)), (6, 6));

    l.update();
    assert_eq!((l.who(), l.tagged(tag), l.listed(list), l.id("歌愛ユキ")), (was.clone(), 6, 6, yuki));
    assert_eq!(l.db.query_row(credits, [], |r| r.get::<_, i64>(0)).unwrap(), people, "沒有多出一個人");
    assert_eq!(l.list("SELECT artist FROM albums WHERE title='盤3'"), ["ユキちゃん, 可不"]);
    // 那次更正還可以復原
    assert_eq!(undo::run(&mut l.db, more, &[AT.into()]).map(|x| (x.done, x.skipped)).unwrap(), (1, 0));
    l.redo();
    assert_eq!(l.who()[1], "曲1 ユキちゃん");
}

/// 選過的歌詞、調過的歌詞時間，鍵裡有畫面上的演出者。把切壞的名字改對之後才選的，更新後畫面上的字變了，也要找得到。
/// 重建索引之前、或剛重建好就關掉程式，下次接著做。
#[test]
fn chosen_lyrics_follow_the_name_on_screen() {
    for stop in ["", "重建之前", "重建之後"] {
        let mut l = Older::new(&[["愛ユキ", "歌愛ユキ"], ["くろむ【C  V:東山奈央】", "くろむ【CV:東山奈央】"], ["初音ミク", "初音ミク"]]);
        l.set("愛ユキ", json!({"name": "歌愛ユキ"}));
        l.set("くろむ【C  V:東山奈央】", json!({"name": "奈央"}));
        l.set("初音ミク", json!({"name": "ミク"}));
        // 0.8.0 只換掉標籤裡「愛ユキ」這幾個字，前面的「歌」還在
        l.db.execute("UPDATE tracks SET artist='歌'||artist WHERE title='曲0'", []).unwrap();
        let keys = |l: &Older| l.list("SELECT title||'|'||artist||'|200' FROM tracks ORDER BY id");
        assert_eq!(keys(&l), ["曲0|歌歌愛ユキ|200", "曲1|奈央|200", "曲2|ミク|200"]);
        for k in keys(&l) {
            l.pick("lyrics", &k, &k[..4], "user");
            l.pick("shift", &k, &k[..4], "user");
        }
        l.write(1);
        lib::kv_set(&l.db, "names", &json!(3)).unwrap();
        if stop == "重建之前" {
            l.db.execute_batch("CREATE TRIGGER halt BEFORE DELETE ON tracks BEGIN SELECT RAISE(ABORT,'關掉了'); END").unwrap();
            lib::refresh(&mut l.db, &[AT.into()]).unwrap_err();
            l.db.execute_batch("DROP TRIGGER halt").unwrap();
        } else if stop == "重建之後" {
            lib::refresh(&mut l.db, &[AT.into()]).unwrap();
            lib::kv_set(&l.db, "names", &json!(3)).unwrap();
        }
        l.update();
        assert_ne!(keys(&l)[..2], ["曲0|歌歌愛ユキ|200", "曲1|奈央|200"]);
        for (i, k) in keys(&l).iter().enumerate() {
            let found = l.list(&format!("SELECT kind||ref FROM x_item WHERE key='{}' AND by='user' ORDER BY 1", rondo_core::names::key(k)));
            assert_eq!(found, [format!("lyrics曲{i}"), format!("shift曲{i}")], "{stop} {k}");
        }
    }
}

/// 對的名字已經併到別人身上，或錯的名字併到別人而對的名字另外貼了標籤：更新後標籤底下的歌一首都不能少。取消合併時照樣撕得下來。
#[test]
fn tags_reach_whoever_the_person_was_merged_into() {
    let mut l = Older::new(&[["愛ユキ", "歌愛ユキ"], ["歌愛ユキ‖別人", "歌：歌愛ユキ‖別人"], ["Kaai Yuki", "Kaai Yuki"], [":三森すずこ", "C.V.：三森すずこ"], ["三森すずこ", "三森すずこ"], ["みもりん", "みもりん"],
        ["広場淳", "歌広場淳"], ["歌広場淳", "歌：歌広場淳"], ["JUN", "JUN"], ["μ's [絢瀬絵里(C  V.南条愛乃)]", "μ's [絢瀬絵里(CV.南条愛乃)]"], ["南条愛乃", "南条愛乃"], ["南條愛乃", "南條愛乃"], ["切壞", "歌切壞"], ["甲", "甲"], ["乙", "乙"]]);
    l.merge("歌愛ユキ", "Kaai Yuki");
    l.merge("三森すずこ", "みもりん");
    l.merge("南条愛乃", "南條愛乃");
    let tags = ["愛ユキ", ":三森すずこ", "μ's [絢瀬絵里(C  V.南条愛乃)]"].map(|n| l.tag(n, n));
    assert_eq!(tags.map(|t| l.tagged(t)), [1, 1, 1]);
    // 對的名字另外有標籤，錯的那個併走了、拆開了
    let own = [l.tag("淳", "歌広場淳"), l.tag("甲乙", "切壞")];
    l.merge("広場淳", "JUN");
    l.set("切壞", json!({"split": ["甲", "乙"]}));
    assert_eq!(own.map(|t| l.tagged(t)), [1, 3]);
    l.update();
    assert_eq!((tags.map(|t| l.tagged(t)), own.map(|t| l.tagged(t))), ([3, 3, 3], [3, 3]));
    for t in tags.iter().chain(&own[..1]) {
        assert_eq!(pl::tag_view(&l.db, *t).unwrap().unwrap()["gone"], json!([]), "標籤頁不能說有人不見了");
    }
    // 取消合併：標籤回到本人身上，對方的撕下來
    let who = l.id("歌愛ユキ");
    l.fix("person", who, json!({"merge": null}));
    assert_eq!((l.tagged(tags[0]), l.who()[2].as_str()), (2, "曲2 Kaai Yuki"));
}

/// 兩邊都有同一個標籤，一邊是自己貼的、一邊是因為別人併過來才有的：更新後取消那次合併，自己貼的還在。
#[test]
fn a_tag_put_on_by_hand_outlives_an_unmerge() {
    let mut l = Older::new(&[["愛ユキ", "歌愛ユキ"], ["歌愛ユキ", "歌：歌愛ユキ"], ["甲", "甲"], ["乙", "乙"]]);
    let tags = [("一", "歌愛ユキ", "甲"), ("二", "愛ユキ", "乙"), ("三", "甲", "甲")].map(|(t, own, other)| (l.tag(t, own), l.tag(t, other)).0);
    l.merge("甲", "愛ユキ");
    l.merge("乙", "歌愛ユキ");
    l.update();
    assert_eq!(tags.map(|t| l.tagged(t)), [4, 4, 4]);
    for who in ["甲", "乙"] {
        l.set(who, json!({"merge": null}));
    }
    // 只有「三」是因為甲併過來才貼上的
    assert_eq!((l.who(), tags.map(|t| l.tagged(t))), (["曲0 歌愛ユキ", "曲1 歌愛ユキ", "曲2 甲", "曲3 乙"].map(String::from).to_vec(), [3, 3, 1]));
}

/// 兩個錯的名字都是同一個人，使用者自己併過、串過：更新後是同一個人，不會併到自己、也不會繞成一圈。對的名字併在錯的身上時，換成對的。
#[test]
fn merges_between_wrong_names_of_one_person_do_not_loop() {
    let mimorin = ["lily white [園田海未(C  V.三森すずこ)]", "lily white [園田海未(CV.三森すずこ)]"];
    // 直接併；中間隔著另一種寫法；對的併到錯的
    for (i, chain) in [vec![":三森すずこ", mimorin[0]], vec![":三森すずこ", "みもりん", mimorin[0]], vec![mimorin[0], "みもりん", ":三森すずこ"], vec!["三森すずこ", "みもりん", ":三森すずこ"], vec![mimorin[0], ":三森すずこ", "三森すずこ"]].into_iter().enumerate() {
        let mut l = Older::new(&[[":三森すずこ", "C.V.：三森すずこ"], mimorin, ["みもりん", "みもりん"], if i < 3 { ["別人", "別人"] } else { ["三森すずこ", "三森すずこ"] }]);
        let tag = l.tag("籤", chain[0]);
        for x in chain.windows(2) {
            l.merge(x[0], x[1]);
        }
        let root = *chain.last().unwrap();
        l.set(root, json!({"name": "すずこ"}));
        let id = l.id(root);
        l.update();
        let who: Vec<String> = l.who();
        for x in &chain {
            let song = [":三森すずこ", mimorin[0], "みもりん", "三森すずこ"].iter().position(|n| n == x).unwrap();
            assert!(who[song].contains("すずこ") && !who[song].contains("三森"), "{chain:?} {who:?}");
        }
        let credited = lib::ids(&l.db, "SELECT DISTINCT p.id FROM people p JOIN credits c ON c.person_id=p.id WHERE p.name='すずこ'", vec![]).unwrap();
        let songs = lib::ids(&l.db, "SELECT DISTINCT track_id FROM credits WHERE person_id=?", vec![id.into()]).unwrap().len();
        assert_eq!((credited, l.tagged(tag)), (vec![id], songs), "{chain:?}：編號沿用，標籤都在");
        assert_eq!(l.list("SELECT e.key FROM lb_edit e WHERE e.kind='person' AND e.field='merge' AND (e.key=value->>'$.key' OR EXISTS(SELECT 1 FROM lb_edit o WHERE o.kind='person' AND o.field='merge' AND o.key=e.value->>'$.key' AND o.value->>'$.key'=e.key))"), [""; 0], "{chain:?}");
        assert_eq!(l.list("SELECT src FROM pl_via WHERE src=key"), [""; 0]);
    }
}

/// 在壞名字上按過「不要配對」、選過人的，不能蓋掉本人已經配好的；本人沒有配好時才用選過的。
#[test]
fn a_choice_on_a_broken_name_does_not_replace_the_real_one() {
    let mut l = Older::new(&[["μ's [絢瀬絵里(C  V.南條愛乃)]", "μ's [絢瀬絵里(CV.南條愛乃)]"], ["南條愛乃", "南條愛乃"], ["μ's [矢澤にこ(C  V.徳井青空)]", "μ's [矢澤にこ(CV.徳井青空)]"], ["徳井青空", "徳井青空"], ["国木田花丸(C  V.高槻かなこ) from Aqours", "国木田花丸(CV.高槻かなこ) from Aqours"],
        ["くろむ【C  V:茶太】", "くろむ【CV:茶太】"], [":東山奈央", "C.V.：東山奈央"], ["東山奈央", "東山奈央"], ["愛ユキ", "歌愛ユキ"]]);
    let key = rondo_core::names::key;
    for (name, id, by) in [("μ's [絢瀬絵里(C  V.南條愛乃)]", "", "user"), ("南條愛乃", "南條", "auto"), ("μ's [矢澤にこ(C  V.徳井青空)]", "矢澤", "user"), ("徳井青空", "徳井", "auto"), ("国木田花丸(C  V.高槻かなこ) from Aqours", "高槻", "user"),
        ("くろむ【C  V:茶太】", "", "user"), (":東山奈央", "", "user"), ("東山奈央", "東山", "auto"), ("愛ユキ", "", "user")] {
        l.pick("person", &key(name), id, by);
    }
    l.update();
    // 名下的歌變了的，自動配的會重查，所以不在；選過的才留著
    assert_eq!(l.list("SELECT key||' '||state||' '||by FROM x_item WHERE kind='person' AND key IN (SELECT key FROM people WHERE n>0) ORDER BY key"), ["歌愛ユキ off user", "高槻かなこ ok user"]);
}

/// 本人以前沒有自己的歌：壞名字上的合併、改名、分開照樣有效。說的是同一首歌裡的別人、只是把括號改好看的，新版自己就對了，不搬。
#[test]
fn a_broken_name_with_no_one_behind_it_keeps_its_edits() {
    let mut l = Older::new(&[["μ's [絢瀬絵里(C  V.南條愛乃)]", "μ's [絢瀬絵里(CV.南條愛乃)]"], ["南条愛乃", "南条愛乃"], ["Aqours [桜内梨子(C  V.逢田梨香子)]", "Aqours [桜内梨子(CV.逢田梨香子)]"], ["Saint Snow [鹿角理亞(C  V.佐藤日向)]", "Saint Snow [鹿角理亞(CV.佐藤日向)]"],
        ["Liella! [唐 可可(C  V.Liyuu)]", "Liella! [唐 可可(CV.Liyuu)]"], ["Liella!", "Liella!"], ["μ's [矢澤にこ(C  V.徳井青空)]", "μ's [矢澤にこ(CV.徳井青空)]"], ["徳井青空", "徳井青空"], ["くろむ【C  V:茶太】", "くろむ【CV:茶太】"], ["くろむ【C  V:茶太】", "くろむ【CV:茶太】"]]);
    l.merge("μ's [絢瀬絵里(C  V.南條愛乃)]", "南条愛乃");
    l.set("Aqours [桜内梨子(C  V.逢田梨香子)]", json!({"name": "りきゃこ"}));
    l.set("Saint Snow [鹿角理亞(C  V.佐藤日向)]", json!({"name": "鹿角理亞 (佐藤日向)"}));
    l.merge("Liella! [唐 可可(C  V.Liyuu)]", "Liella!");
    l.set("μ's [矢澤にこ(C  V.徳井青空)]", json!({"name": "そらまる"}));
    let one = l.song(9);
    l.set("くろむ【C  V:茶太】", json!({"apart": {"name": "別的茶太", "tracks": [one]}}));
    l.update();
    assert_eq!(l.who(), ["曲0 μ's+南条愛乃", "曲1 南条愛乃", "曲2 Aqours+りきゃこ", "曲3 Saint Snow+佐藤日向", "曲4 Liella!+Liyuu", "曲5 Liella!", "曲6 μ's+徳井青空", "曲7 徳井青空", "曲8 茶太", "曲9 別的茶太"]);
}

/// 表單預先填好的是壞名字、只多加一個人就存起來的歌：換成現在拆出來的每一個人，標籤與清單不會少了那一首。壞名字分開到別的名字，本人的歌不受影響。
#[test]
fn a_broken_name_filled_in_becomes_everyone_in_it() {
    let muse = ["μ's [高坂穂乃果(CV.新田恵海)‖絢瀬絵里(CV.南條愛乃)]", "μ's [高坂穂乃果(CV.新田恵海)、絢瀬絵里(CV.南條愛乃)]"];
    let kuro = ["くろむ【C  V:東山奈央】", "くろむ【CV:東山奈央】"];
    let triad = ["渋谷凛(C  V:福原綾香) from Triad Primus", "渋谷凛(CV:福原綾香) from Triad Primus"];
    let mut l = Older::new(&[muse, muse, kuro, kuro, triad, triad, ["東山奈央", "東山奈央"]]);
    let tags = ["μ's [高坂穂乃果", "絢瀬絵里(CV.南條愛乃)]", kuro[0], triad[0]].map(|n| l.tag(n, n));
    let list = l.smart("is", kuro[0]);
    for i in [1, 3, 5] {
        let mut who = edit::view(&l.db, "track", l.song(i), &[AT.into()]).unwrap().unwrap()["fields"].as_array().unwrap().iter().find(|f| f["field"] == "artist").unwrap()["value"].clone();
        who.as_array_mut().unwrap().push(json!({"name": "可不"}));
        l.fix("track", l.song(i), json!({"artist": who}));
    }
    // 照專輯分開時，專輯裡真的寫著本人的那一首也會記一筆
    let genuine = l.song(6);
    l.set(kuro[0], json!({"apart": {"name": "別的くろむ", "tracks": [genuine]}}));
    assert_eq!((tags.map(|t| l.tagged(t)), l.listed(list)), ([2, 2, 2, 2], 2));
    l.update();
    let full = l.list("SELECT t.title||' '||group_concat(p.name||COALESCE('<'||h.name,''),'+' ORDER BY c.pos) FROM credits c JOIN people p ON p.id=c.person_id LEFT JOIN people h ON h.id=c.char_id JOIN tracks t ON t.id=c.track_id GROUP BY t.id ORDER BY t.id");
    assert_eq!(full, ["曲0 μ's+新田恵海<高坂穂乃果+南條愛乃<絢瀬絵里", "曲1 μ's+新田恵海<高坂穂乃果+南條愛乃<絢瀬絵里+可不", "曲2 東山奈央<くろむ", "曲3 東山奈央<くろむ+可不", "曲4 福原綾香<渋谷凛+Triad Primus", "曲5 福原綾香<渋谷凛+Triad Primus+可不", "曲6 東山奈央"]);
    assert_eq!((tags.map(|t| l.tagged(t)), l.listed(list)), ([2, 2, 3, 2], 3));
}

/// 名字搬好、索引還沒重建完就關掉，下次從頭再做一遍：和一次做完的完全相同，連編號也是。
#[test]
fn stopping_halfway_ends_the_same() {
    let done = [false, true].map(|stop| {
        let mut l = Older::new(&[["愛ユキ", "歌愛ユキ"], ["くろむ【C  V:東山奈央】", "くろむ【CV:東山奈央】"], ["しろむ【C  V:東山奈央】", "しろむ【CV:東山奈央】"], [":東山奈央", "C.V.：東山奈央"], ["あおい【C  V:茶太】", "あおい【CV:茶太】"], ["みどり【C  V:茶太】", "みどり【CV:茶太】"],
            ["μ's [絢瀬絵里(C  V.南條愛乃)]", "μ's [絢瀬絵里(CV.南條愛乃)]"], ["Yoshino", "Yoshino"], ["広場淳", "歌広場淳"], ["甲", "甲"]]);
        for who in ["愛ユキ", "くろむ【C  V:東山奈央】", "あおい【C  V:茶太】", "μ's [絢瀬絵里(C  V.南條愛乃)]", "広場淳"] {
            l.tag("籤", who);
            l.smart("is", who);
        }
        l.set("しろむ【C  V:東山奈央】", json!({"name": "しろむ（東山）"}));
        l.set("みどり【C  V:茶太】", json!({"name": "ちゃた"}));
        l.merge("Yoshino", "μ's [絢瀬絵里(C  V.南條愛乃)]");
        l.merge("広場淳", "甲");
        l.fix("track", l.song(0), json!({"artist": [{"name": "愛ユキ"}, {"name": "可不"}]}));
        if stop {
            l.write(1);
            lib::kv_set(&l.db, "names", &json!(3)).unwrap();
            l.db.execute_batch("CREATE TRIGGER halt BEFORE DELETE ON tracks BEGIN SELECT RAISE(ABORT,'關掉了'); END").unwrap();
            lib::refresh(&mut l.db, &[AT.into()]).unwrap_err();
            l.db.execute_batch("DROP TRIGGER halt").unwrap();
        }
        l.update();
        ["id||key||name||n FROM people", "track_id||'|'||person_id||'|'||COALESCE(char_id,'') FROM credits", "kind||key||field||value FROM lb_edit", "key||field||batch||COALESCE(old,'')||COALESCE(new,'') FROM lb_undo", "tag||key||name FROM pl_tagged", "tag||key||src FROM pl_via", "rule FROM pl_list"].map(|q| l.list(&format!("SELECT {q} ORDER BY 1")))
    });
    assert_eq!(done[0], done[1]);
}

/// 退回 0.8.0 用了一陣子又換回來：同一項兩邊都改過時，留比較晚的。拿掉的那次合併，貼過去的標籤也撕下來。
#[test]
fn the_later_edit_wins_after_going_back_and_forth() {
    let mut l = Older::new(&[["愛ユキ", "歌愛ユキ"], ["広場淳", "歌広場淳"], ["甲", "甲"], ["乙", "乙"]]);
    l.set("愛ユキ", json!({"name": "第一次"}));
    let tag = l.tag("籤", "広場淳");
    l.merge("広場淳", "甲");
    l.update();
    assert_eq!((l.who(), l.tagged(tag)), (["曲0 第一次", "曲1 甲", "曲2 甲", "曲3 乙"].map(String::from).to_vec(), 2));
    // 舊版照舊拆，看不到新名字上的更正
    l.write(0);
    l.redo();
    assert_eq!(l.who()[..2], ["曲0 愛ユキ", "曲1 広場淳"]);
    l.set("愛ユキ", json!({"name": "第二次"}));
    l.merge("広場淳", "乙");
    l.update();
    assert_eq!((l.who(), l.tagged(tag)), (["曲0 第二次", "曲1 乙", "曲2 甲", "曲3 乙"].map(String::from).to_vec(), 2));
    assert_eq!(l.list("SELECT field||value FROM lb_edit WHERE kind='person' AND field='name'"), ["name\"第二次\""], "沒有多留一筆");
}

/// 併走、拆開的人名下沒有歌，畫面上的名字（「已合併」、清單的條件）也要換成對的。人物表裡沒有那一筆的合併一樣要跟。
#[test]
fn people_without_songs_are_shown_by_the_right_name() {
    let mut l = Older::new(&[["Point", "Vocal Point"], ["甲", "甲"], ["乙", "乙"], ["広場淳", "歌広場淳"]]);
    l.merge("Point", "甲");
    l.set("広場淳", json!({"split": ["甲", "乙"]}));
    let list = l.smart("is", "広場淳");
    assert_eq!(l.listed(list), 1);
    // 先併、後來才出現的名字，人物表裡沒有
    l.db.execute("DELETE FROM people WHERE key='point'", []).unwrap();
    l.update();
    assert_eq!(l.who(), ["曲0 甲", "曲1 甲", "曲2 乙", "曲3 甲+乙"]);
    let merged = edit::view(&l.db, "person", l.id("甲"), &[AT.into()]).unwrap().unwrap()["merged"].clone();
    assert_eq!(merged.as_array().unwrap().iter().map(|m| m["name"].as_str().unwrap()).collect::<Vec<_>>(), ["Vocal Point"]);
    let page = pl::view(&l.db, list).unwrap().unwrap();
    assert_eq!((&page["rule"]["rules"][0]["name"], l.listed(list)), (&json!("歌広場淳"), 1));
}

/// 「諭吉佳作/men」以前被拆成兩個人。更新後是一個人，最愛、播放次數、自己改的都還在；真的叫 men 的人不動。
#[test]
fn a_name_with_a_slash_is_joined_after_an_update() {
    let tmp = tempfile::tempdir().unwrap();
    let mut db = lib::connect(&tmp.path().join("l.db")).unwrap();
    let roots = ["/a".to_string()];
    let put = |db: &rusqlite::Connection, i: usize, who: Value| {
        let t = json!({"title": format!("曲{i}"), "album": format!("盤{i}"), "artist": who, "ok": true, "dur": 200.0}).to_string();
        db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?1,0,0,?2,0) ON CONFLICT(path) DO UPDATE SET tags=?2", (format!("/a/{i}.flac"), t)).unwrap();
    };
    [json!(["諭吉佳作", "men"]), json!(["別人"]), json!(["men"])].into_iter().enumerate().for_each(|(i, x)| put(&db, i, x));
    lib::rebuild(&mut db, &roots).unwrap();
    let track = |db: &rusqlite::Connection, i: usize| lib::ids(db, "SELECT id FROM tracks WHERE title=?", vec![format!("曲{i}").into()]).unwrap()[0];
    let person = |db: &rusqlite::Connection, name: &str| lib::ids(db, "SELECT id FROM people WHERE key=? AND n>0", vec![rondo_core::names::key(name).into()]).unwrap();
    let (one, yu, men) = (track(&db, 0), person(&db, "諭吉佳作")[0], person(&db, "men")[0]);
    lib::like(&db, one, true).unwrap();
    db.execute_batch("INSERT INTO plays VALUES('/a/0.flac',1),('/a/0.flac',2)").unwrap();
    edit::change(&mut db, "track", &[one], json!({"genre": "自己寫的"}).as_object().unwrap()).unwrap();
    // 自己填過兩個人的，以及貼在兩邊的標籤
    let two = track(&db, 1);
    edit::change(&mut db, "track", &[two], json!({"artist": [{"name": "諭吉佳作"}, {"name": "men"}]}).as_object().unwrap()).unwrap();
    let tag = pl::make_tag(&db, "常聽").unwrap();
    pl::set_tag(&db, tag, "person", &[yu, men], true).unwrap();
    // 檔案真正寫的
    put(&db, 0, json!(["諭吉佳作/men"]));
    db.execute("INSERT INTO kv VALUES('names','4') ON CONFLICT(k) DO UPDATE SET v='4'", []).unwrap();
    assert!(lib::refresh(&mut db, &roots).unwrap());
    let who = |i: usize| -> Vec<String> { lib::rows(&db, "SELECT p.name FROM credits c JOIN people p ON p.id=c.person_id WHERE c.track_id=? AND c.role='artist' ORDER BY c.pos", vec![track(&db, i).into()]).unwrap().iter().map(|x| x["name"].as_str().unwrap().to_string()).collect() };
    assert_eq!([who(0), who(1), who(2)], [vec!["諭吉佳作/men"], vec!["諭吉佳作/men"], vec!["men"]]);
    assert!(person(&db, "諭吉佳作").is_empty() && person(&db, "men").len() == 1);
    let count = |sql: &str| db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!((lib::track_ids(&db, "liked").unwrap(), count("SELECT COUNT(*) FROM plays WHERE path='/a/0.flac'"), count("SELECT COUNT(*) FROM lb_edit WHERE field='genre'")), (vec![one], 2, 1));
    let mut tagged: Vec<String> = db.prepare("SELECT key FROM pl_tagged WHERE kind='person'").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    tagged.sort();
    let mut want = vec![rondo_core::names::key("諭吉佳作/men"), rondo_core::names::key("men")];
    want.sort();
    assert_eq!(tagged, want);
    assert!(!lib::refresh(&mut db, &roots).unwrap());
}

/// 每一片自己的品番：只有各片不同、同一片都寫一樣的才有；只有一片的不回答。
#[test]
fn each_disc_has_its_own_catalog() {
    let tmp = tempfile::tempdir().unwrap();
    let mut db = lib::connect(&tmp.path().join("l.db")).unwrap();
    for (album, disc, n, code) in [("盒", 1, 1, "X-1"), ("盒", 1, 2, "X-1"), ("盒", 2, 1, "X-2"), ("盒", 3, 1, "X-3"), ("盒", 3, 2, "X-9"), ("盒", 4, 1, ""), ("同", 1, 1, "S-1"), ("同", 2, 1, "S-1"), ("單", 1, 1, "D-1")] {
        let t = json!({"title": format!("{disc}-{n}"), "album": album, "artist": ["甲"], "disc": disc, "track": n, "catalog": code, "ok": true, "dur": 100.0}).to_string();
        db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,0,0,?,0)", (format!("/a/{album}/{disc}-{n}.flac"), t)).unwrap();
    }
    lib::rebuild(&mut db, &["/a".into()]).unwrap();
    let discs = |title: &str| { let id = lib::ids(&db, "SELECT id FROM albums WHERE title=?", vec![title.to_string().into()]).unwrap()[0]; lib::each_disc(&db, id).unwrap().map(|l| l.as_array().unwrap().iter().map(|d| d["catalog"].clone()).collect::<Vec<_>>()) };
    assert_eq!(discs("盒"), Some(vec![json!("X-1"), json!("X-2"), Value::Null, Value::Null]));
    assert_eq!(discs("同"), Some(vec![Value::Null, Value::Null]));
    assert_eq!(discs("單"), None);
}
