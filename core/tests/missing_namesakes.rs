//! 還缺的歌：同名的好幾首（重製版、別人唱的、多了副標題的），只有音樂庫裡那個人唱的才能說「有」。
use rondo_core::db::Db;
use rondo_core::ext::net::Nowhere;
use rondo_core::ext::{songs, Ext};
use rondo_core::library as lib;
use rondo_core::works;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

const OP: i64 = 3003;
const ED: i64 = 3004;
const IN: i64 = 3005;

fn zip(files: &[(&str, String)]) -> Vec<u8> {
    let (mut out, mut dir) = (Vec::new(), Vec::new());
    for (name, text) in files {
        let mut z = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
        z.write_all(text.as_bytes()).unwrap();
        let body = z.finish().unwrap();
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

/// 假的 Bangumi 匯出：動畫與單曲。
#[derive(Default)]
struct Dump {
    subjects: String,
    tracks: String,
    links: String,
    next: i64,
}

impl Dump {
    /// 一部動畫（TV），回傳編號。
    fn anime(&mut self, title: &str, year: i64) -> i64 {
        self.next += 1;
        let id = self.next;
        self.subjects += &format!("{{\"id\":{id},\"type\":2,{}\n", &json!({"name": title, "date": format!("{year}-04-01"), "platform": 1, "infobox": "", "summary": "", "meta_tags": ["日本"]}).to_string()[1..]);
        id
    }

    /// 一張單曲：名稱、演出者、日期、曲目，和哪幾部動畫是什麼關係。曲目只有一首而且和名稱相同時，匯出就算是「確定」。
    fn single(&mut self, name: &str, artist: &str, date: &str, about: &str, songs: &[&str], on: &[(i64, i64)]) -> i64 {
        self.next += 1;
        let id = 500_000 + self.next;
        self.subjects += &format!("{{\"id\":{id},\"type\":3,{}\n", &json!({"name": name, "date": date, "platform": 0, "infobox": format!("{{{{Infobox Album\r\n|艺术家= {artist}\r\n}}}}"), "summary": about}).to_string()[1..]);
        for (i, t) in songs.iter().enumerate() {
            self.tracks += &format!("{}\n", json!({"id": id * 100 + i as i64, "name": t, "description": "", "disc": 1, "sort": i + 1, "type": 0, "subject_id": id}));
        }
        for (a, t) in on {
            self.links += &format!("{}\n{}\n", json!({"subject_id": a, "relation_type": t, "related_subject_id": id}), json!({"subject_id": id, "relation_type": t, "related_subject_id": a}));
        }
        id
    }

    /// 只有一首、名稱相同的單曲。
    fn one(&mut self, title: &str, artist: &str, year: i64, anime: i64, u: i64) -> i64 {
        self.single(title, artist, &format!("{year}-05-01"), "", &[title], &[(anime, u)])
    }

    /// 用真的 `songs::build` 做成 `songs.db`，回傳有幾首。`labels` 是 false 時拿掉 `label`，像 0.10／0.11 下載的。
    fn build(&self, dir: &Path, labels: bool) -> usize {
        let z = zip(&[("subject.jsonlines", self.subjects.clone()), ("episode.jsonlines", self.tracks.clone()), ("subject-relations.jsonlines", self.links.clone()), ("subject-persons.jsonlines", String::new()),
            ("person.jsonlines", String::new()), ("person-characters.jsonlines", String::new()), ("character.jsonlines", String::new())]);
        let (from, to) = (dir.join("dump.zip"), dir.join("songs.db"));
        std::fs::write(&from, z).unwrap();
        let n = songs::build(&from, &to, &|| Ok(())).unwrap();
        let db = Connection::open(&to).unwrap();
        db.execute("INSERT INTO meta VALUES('sum','測試')", []).unwrap();
        if !labels {
            db.execute_batch("DROP TABLE label; DROP TABLE air").unwrap();
        }
        db.close().unwrap();
        std::fs::remove_file(from).unwrap();
        n
    }
}

/// 音樂庫的一首：歌名、演出者、專輯、年份、秒數、路徑。
struct Song<'a>(&'a str, &'a str, &'a str, i64, f64, &'a str);

struct Lab {
    _dir: tempfile::TempDir,
    db: Arc<Db>,
    ext: Arc<Ext>,
}

impl Lab {
    fn new(dump: &Dump, labels: bool, library: &[Song]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.db");
        fill(dir.path(), dump, labels, library);
        let db = Arc::new(Db::open(path.clone()).unwrap());
        let ext = Ext::open(&path, dir.path(), db.clone(), Arc::new(Nowhere), 0.0, false).unwrap();
        ext.match_songs().unwrap();
        Self { _dir: dir, db, ext }
    }

    /// 算一次，回傳 `/api/missing` 會給的 `works`。
    fn gaps(&self) -> Value {
        let works = self.db.read(works::all).unwrap();
        let mark = format!("測試{}", fastrand_like());
        self.ext.count_gaps(mark.clone(), &works, &|| false).unwrap();
        let (v, done) = self.ext.gaps(&mark);
        assert!(done);
        (*v.unwrap()).clone()
    }
}

/// 在資料夾裡放好音樂庫（照標籤建起來）與 `songs.db`。
fn fill(dir: &Path, dump: &Dump, labels: bool, library: &[Song]) {
    let mut db = lib::connect(&dir.join("library.db")).unwrap();
    {
        let tx = db.transaction().unwrap();
        for (i, Song(title, artist, album, year, dur, file)) in library.iter().enumerate() {
            let artist: Vec<&str> = if artist.is_empty() { vec![] } else { vec![artist] };
            let tags = json!({"ok": true, "title": title, "artist": artist, "album": album, "year": if *year > 0 { json!(year) } else { Value::Null }, "track": i % 30 + 1, "disc": 1, "dur": dur, "rate": 44100, "bits": 16});
            tx.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (file.to_string(), tags.to_string())).unwrap();
        }
        tx.commit().unwrap();
    }
    lib::rebuild(&mut db, &[]).unwrap();
    drop(db);
    dump.build(dir, labels);
}

fn fastrand_like() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
}

/// 說「有」的：誰唱的、連到音樂庫的哪一首。
fn have(v: &Value) -> Vec<(String, String)> {
    let mut out: Vec<_> = v.as_array().unwrap().iter().flat_map(|w| w["songs"].as_array().unwrap()).filter(|s| s["state"] == "have")
        .map(|s| (s["artist"].as_str().unwrap().to_string(), s["near"]["title"].as_str().unwrap().to_string())).collect();
    out.sort();
    out
}

fn same(l: &Lab, want: &[(&str, &str)]) {
    let want: Vec<_> = want.iter().map(|x| (x.0.to_string(), x.1.to_string())).collect();
    assert_eq!(have(&l.gaps()), want);
}

fn ost(work: &str) -> String {
    format!("TVアニメ「{work}」オリジナルサウンドトラック")
}


/// 重製版與原版同名（同一頁），片頭曲也同名、不同人唱：音樂庫只有新版那一首。
#[test]
fn remake_same_song_title_other_singer() {
    let mut d = Dump::default();
    let (old, mid, new) = (d.anime("妖怪の森", 1968), d.anime("妖怪の森", 1985), d.anime("妖怪の森", 2018));
    d.one("妖怪の森", "熊野一郎", 1968, old, OP);
    d.one("妖怪の森", "吉田憂歌", 1985, mid, OP);
    d.one("妖怪の森", "氷室きよし", 2018, new, OP);
    d.one("見えない世界", "まふゆ", 2018, new, ED);
    let l = Lab::new(&d, true, &[
        Song("妖怪の森", "氷室きよし", "妖怪の森", 2018, 180.0, "/音樂/氷室きよし/妖怪の森/01 妖怪の森.flac"),
        Song("お化けのポスト", "", &ost("妖怪の森"), 2018, 95.0, "/音樂/OST/妖怪の森 2018/01.flac"),
    ]);
    same(&l, &[("氷室きよし", "妖怪の森")]);
}

/// 同一部裡，同名的歌有兩個版本、不同人唱（原唱與角色翻唱）；以及副標題不同的另一個版本。音樂庫只有原唱。
#[test]
fn same_work_other_version() {
    let mut d = Dump::default();
    let a = d.anime("海賊の旗", 1999);
    d.one("ウィーゴー!", "北谷ひろし", 1999, a, OP);
    d.one("ウィーゴー! 〜7人の海賊団篇〜", "ルッフィ(田仲真弓)、ゾーロ(中居和哉)、ナーミ(岡村明実)", 2001, a, OP);
    let b = d.anime("放課後バンド", 2009);
    d.one("ふわり時間", "放課後ティーポット", 2009, b, IN);
    d.one("ふわり時間", "桜丘高校軽音部", 2009, b, IN);
    let l = Lab::new(&d, true, &[
        Song("ウィーゴー!", "北谷ひろし", "ウィーゴー!", 1999, 240.0, "/音樂/北谷ひろし/ウィーゴー!/01 ウィーゴー!.flac"),
        Song("海賊のテーマ", "", &ost("海賊の旗"), 2000, 95.0, "/音樂/OST/海賊の旗/01.flac"),
        Song("ふわり時間", "放課後ティーポット", "ふわり時間", 2009, 240.0, "/音樂/放課後ティーポット/ふわり時間/01 ふわり時間.flac"),
        Song("部室", "", &ost("放課後バンド"), 2009, 95.0, "/音樂/OST/放課後バンド/01.flac"),
    ]);
    same(&l, &[("北谷ひろし", "ウィーゴー!"), ("放課後ティーポット", "ふわり時間")]);
}

/// 照 Bangumi 上真的條目編的（2026-12-28 查 api.bgm.tv）：2007 與 2018 兩部電視動畫都叫「ゲゲゲの鬼太郎」（18176、234531），
/// 片頭曲的單曲也都叫「ゲゲゲの鬼太郎」：泉谷しげる（735485，2007-05-09）、ザ50回転ズ（735490，2008-05-21）、氷川きよし（255211，2018-10-23）。
/// 單曲裡的曲目是假設的（主打歌、另一首、各自的卡拉 OK）。音樂庫只有 2018 年氷川きよし那一首與 2018 年的原聲帶。
#[test]
fn live_shape_two_series_one_name() {
    let mut d = Dump::default();
    let (a07, a18) = (d.anime("ゲゲゲの鬼太郎", 2007), d.anime("ゲゲゲの鬼太郎", 2018));
    d.single("ゲゲゲの鬼太郎", "泉谷しげる", "2007-05-09", "", &["ゲゲゲの鬼太郎", "カラン コロン", "ゲゲゲの鬼太郎 (オリジナル・カラオケ)", "カラン コロン (オリジナル・カラオケ)"], &[(a07, OP)]);
    d.single("ゲゲゲの鬼太郎", "ザ50回転ズ", "2008-05-21", "", &["ゲゲゲの鬼太郎", "妖怪にご用心", "ゲゲゲの鬼太郎 (オリジナル・カラオケ)", "妖怪にご用心 (オリジナル・カラオケ)"], &[(a07, OP)]);
    d.single("ゲゲゲの鬼太郎", "氷川きよし", "2018-10-23", "2018年4月1日(日)よりフジテレビ系アニメ新番組『ゲゲゲの鬼太郎』。氷川きよしが歌うOPテーマ「ゲゲゲの鬼太郎」", &["ゲゲゲの鬼太郎", "見えんけれども おるんだよ", "ゲゲゲの鬼太郎 (オリジナル・カラオケ)", "見えんけれども おるんだよ (オリジナル・カラオケ)"], &[(a18, OP)]);
    let l = Lab::new(&d, true, &[
        Song("ゲゲゲの鬼太郎", "氷川きよし", "ゲゲゲの鬼太郎", 2018, 190.0, "/音樂/氷川きよし/ゲゲゲの鬼太郎/01 ゲゲゲの鬼太郎.flac"),
        Song("妖怪ポスト", "", "TVアニメ『ゲゲゲの鬼太郎』オリジナル・サウンドトラック", 2018, 95.0, "/音樂/OST/ゲゲゲの鬼太郎 2018/01.flac"),
    ]);
    same(&l, &[("氷川きよし", "ゲゲゲの鬼太郎")]);
}

/// 那一季的歌：照開播的那一季分，同一首的好幾個版本只放一首；以前下載的沒有開播日期，說得出來。
#[test]
fn songs_go_to_the_season_they_aired() {
    let mut d = Dump::default();
    let (a, b) = (d.anime("星の庭", 2010), d.anime("月の海", 2012));
    d.one("はじまりの朝", "星奈", 2010, a, OP);
    d.one("おわりの夜", "月子", 2010, a, ED);
    d.one("波のむこう", "海音", 2012, b, OP);
    let songs = [Song("はじまりの朝", "星奈", "はじまりの朝", 2010, 240.0, "/1.flac"), Song("はじまりの朝 (TV size)", "星奈", "星の庭 主題歌集", 2010, 90.0, "/2.flac"),
        Song("おわりの夜", "月子", "おわりの夜", 2010, 250.0, "/3.flac"), Song("波のむこう", "海音", "波のむこう", 2012, 200.0, "/4.flac"), Song("別の歌", "誰か", "別", 2010, 200.0, "/5.flac")];
    let seasons = |lab: &Lab| lab.db.read(|db| rondo_core::season::list(db, &lab._dir.path().join("songs.db"))).unwrap();
    let lab = Lab::new(&d, true, &songs);
    let id = |p: &str| -> i64 { lab.db.read(|db| db.query_row("SELECT id FROM tracks WHERE path=?", [p], |r| r.get(0)).map_err(|e| e.to_string())).unwrap() };
    let l = seasons(&lab).unwrap();
    let brief: Vec<Value> = l.iter().map(|s| json!([s["year"], s["q"], s["works"].as_array().unwrap().iter().map(|w| json!([w["title"], w["songs"]])).collect::<Vec<_>>()])).collect();
    assert_eq!(json!(brief), json!([[2012, 2, [["月の海", [[id("/4.flac"), 0]]]]], [2010, 2, [["星の庭", [[id("/1.flac"), 0], [id("/3.flac"), 1]]]]]]));
    assert!(seasons(&Lab::new(&d, false, &songs)).is_none(), "以前下載的要再下載一次");
}
