//! 專輯版本的自動歸類：有把握的才併，內容不同的絕不能併。資料是自製的。
use rondo_core::{edit, editions, index, library as lib};
use rusqlite::{params, Connection};
use serde_json::json;
use std::collections::BTreeSet;

struct Disc<'a> {
    folder: &'a str,
    title: &'a str,
    artist: &'a str,
    songs: &'a [(&'a str, f64)],
    rate: i64,
}

const fn d<'a>(folder: &'a str, title: &'a str, artist: &'a str, songs: &'a [(&'a str, f64)]) -> Disc<'a> {
    Disc { folder, title, artist, songs, rate: 44100 }
}

fn library(discs: &[Disc]) -> (tempfile::TempDir, Connection) {
    let tmp = tempfile::tempdir().unwrap();
    let mut db = lib::open(&tmp.path().join("library.db")).unwrap();
    let root = lib::normpath(tmp.path().join("音樂").to_str().unwrap());
    for (i, x) in discs.iter().enumerate() {
        for (n, (title, dur)) in x.songs.iter().enumerate() {
            let tags = json!({"ok": true, "title": title, "artist": [x.artist], "albumartist": [x.artist], "album": x.title, "track": n + 1, "disc": 1, "dur": dur, "bits": if x.rate > 48000 { 24 } else { 16 }, "rate": x.rate});
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,?)", params![lib::normpath(&format!("{root}/{}/{n:02}.flac", x.folder)), tags.to_string(), i as i64]).unwrap();
        }
    }
    index::rebuild(&mut db, &[root]).unwrap();
    (tmp, db)
}

/// 歸在一起的資料夾，單獨的不列。
fn groups(db: &Connection) -> BTreeSet<String> {
    let mut q = db.prepare("SELECT group_concat(f,'＝') FROM (SELECT s.main m,a.folder f FROM lb_same s JOIN albums a ON a.id=s.album_id ORDER BY a.folder) GROUP BY m HAVING COUNT(*)>1").unwrap();
    let rows = q.query_map([], |r| r.get::<_, String>(0)).unwrap();
    rows.map(|x| x.unwrap().split('＝').map(|f| f.rsplit(std::path::MAIN_SEPARATOR).next().unwrap().to_string()).collect::<Vec<_>>().join("＝")).collect()
}

const A: &[(&str, f64)] = &[("星の歌", 240.0), ("夜の道", 200.5), ("朝の光", 310.0), ("花", 180.0)];
const MORE: &[(&str, f64)] = &[("星の歌", 240.0), ("夜の道", 200.5), ("朝の光", 310.0), ("花", 180.0), ("星の歌 (Instrumental)", 240.0), ("特別な歌", 222.0)];
const REMASTER: &[(&str, f64)] = &[("星の歌", 242.0), ("夜の道", 202.0), ("朝の光", 309.0), ("花", 181.0)];
const SINGLE_A: &[(&str, f64)] = &[("海へ", 250.0), ("副歌一", 210.0), ("海へ (off vocal)", 250.0), ("副歌一 (off vocal)", 210.0)];
const SINGLE_B: &[(&str, f64)] = &[("海へ", 250.0), ("副歌二", 230.0), ("海へ (off vocal)", 250.0), ("副歌二 (off vocal)", 230.0)];
const BIG: &[(&str, f64)] = &[("海へ", 250.0), ("a", 201.0), ("b", 202.0), ("c", 203.0), ("d", 204.0), ("e", 205.0), ("f", 206.0), ("g", 207.0), ("h", 208.0), ("i", 209.0)];
const OTHER: &[(&str, f64)] = &[("別の曲", 111.0), ("違う曲", 222.0), ("知らない曲", 133.0)];
const DRAMA1: &[(&str, f64)] = &[("プロローグ", 60.0), ("第一話", 900.0), ("キャストコメント", 300.0)];
const DRAMA2: &[(&str, f64)] = &[("プロローグ", 60.5), ("第二話", 940.0), ("キャストコメント", 301.0)];
const UNKNOWN1: &[(&str, f64)] = &[("Track 01", 200.0), ("Track 02", 210.0), ("Track 03", 220.0)];
const UNKNOWN2: &[(&str, f64)] = &[("Track 01", 200.0), ("Track 02", 214.0), ("Track 03", 190.0)];

#[test]
fn the_same_album_is_grouped() {
    for (what, list) in [
        ("一般盤與限定盤", vec![d("1", "アルバム", "甲", A), d("2", "アルバム(初回限定盤)", "甲", MORE)]),
        ("Hi-Res", vec![d("1", "アルバム", "甲", A), Disc { rate: 96000, ..d("2", "アルバム [FLAC 96kHz/24bit]", "甲", A) }]),
        ("同名、不同資料夾", vec![d("1", "アルバム", "甲", A), d("2", "アルバム", "甲", A)]),
        ("重製版", vec![d("1", "Album", "甲", A), d("2", "Album (2019 Remaster)", "甲", REMASTER)]),
        ("副歌曲不同的單曲", vec![d("1", "海へ [Type-A]", "甲", SINGLE_A), d("2", "海へ [Type-B]", "甲", SINGLE_B)]),
    ] {
        let (_t, db) = library(&list);
        assert_eq!(groups(&db), BTreeSet::from(["1＝2".to_string()]), "{what}");
    }
    // 主要版本取音質好的
    let (_t, db) = library(&[d("1", "アルバム", "甲", A), Disc { rate: 96000, ..d("2", "アルバム", "甲", A) }]);
    let main: String = db.query_row("SELECT folder FROM albums WHERE id=(SELECT main FROM lb_same LIMIT 1)", [], |r| r.get(0)).unwrap();
    assert!(main.ends_with('2'));
}

#[test]
fn different_content_is_never_grouped() {
    for (what, list) in [
        ("Vol.1 與 Vol.2", vec![d("1", "ドラマCD Vol.1", "甲", DRAMA1), d("2", "ドラマCD Vol.2", "甲", DRAMA2)]),
        ("同名、集數只寫在資料夾", vec![d("ドラマCD 第1巻", "ドラマCD", "甲", DRAMA1), d("ドラマCD 第2巻", "ドラマCD", "甲", DRAMA2)]),
        ("內容相同但集數不同", vec![d("1", "歌集 1", "甲", A), d("2", "歌集 2", "甲", A)]),
        ("上卷與下卷", vec![d("1", "物語 上巻", "甲", DRAMA1), d("2", "物語 下巻", "甲", DRAMA2)]),
        ("羅馬數字", vec![d("1", "Songs II", "甲", A), d("2", "Songs III", "甲", A)]),
        ("單曲與同名專輯", vec![d("1", "海へ", "甲", SINGLE_A), d("2", "海へ", "甲", BIG)]),
        ("不同人的同名專輯", vec![d("1", "BEST", "甲", A), d("2", "BEST", "乙", A)]),
        ("同一人、同名、歌不同", vec![d("1", "BEST", "甲", A), d("2", "BEST", "甲", OTHER)]),
        ("現場版", vec![d("1", "Album", "甲", A), d("2", "Album (Live)", "甲", A)]),
        ("伴奏版", vec![d("1", "Album", "甲", A), d("2", "Album (Instrumental)", "甲", A)]),
        ("沒有曲名、長度也不同", vec![d("1", "Album", "甲", UNKNOWN1), d("2", "Album", "甲", UNKNOWN2)]),
    ] {
        let (_t, db) = library(&list);
        assert_eq!(groups(&db), BTreeSet::new(), "{what}");
    }
}

/// 使用者的決定優先，重建與改名之後都還在；回到自動就照規則。
#[test]
fn the_users_choice_wins() {
    let (t, mut db) = library(&[d("1", "アルバム", "甲", A), d("2", "アルバム(通常盤)", "甲", A), d("3", "まったく別", "乙", OTHER)]);
    let roots = [lib::normpath(t.path().join("音樂").to_str().unwrap())];
    let id = |db: &Connection, n: &str| db.query_row("SELECT id FROM albums WHERE folder LIKE '%'||?", [n], |r| r.get::<_, i64>(0)).unwrap();
    let (a, b, c) = (id(&db, "1"), id(&db, "2"), id(&db, "3"));
    editions::change(&mut db, "split", &[b]).unwrap();
    assert!(groups(&db).is_empty());
    editions::change(&mut db, "merge", &[a, c]).unwrap();
    index::rebuild(&mut db, &roots).unwrap();
    assert_eq!(groups(&db), BTreeSet::from(["1＝3".to_string()]));
    edit::set(&mut db, "album", &[a], json!({"title": "改名"}).as_object().unwrap()).unwrap();
    index::rebuild(&mut db, &roots).unwrap();
    assert_eq!(groups(&db), BTreeSet::from(["1＝3".to_string()]));
    edit::set(&mut db, "album", &[a], json!({"title": null}).as_object().unwrap()).unwrap();
    editions::change(&mut db, "auto", &[a, b, c]).unwrap();
    index::rebuild(&mut db, &roots).unwrap();
    assert_eq!(groups(&db), BTreeSet::from(["1＝2".to_string()]));
}

/// 條件都一樣時以一般盤為主，和讀取的順序無關。
#[test]
fn the_plain_edition_wins_a_tie() {
    for dirs in [["1", "2"], ["2", "1"]] {
        let (_t, mut db) = library(&[d(dirs[0], "星の歌（初回限定盤）", "甲", A), d(dirs[1], "星の歌", "甲", A)]);
        db.execute("UPDATE albums SET added=1", []).unwrap(); // 同一次掃描加入的
        editions::group(&mut db).unwrap();
        let t: String = db.query_row("SELECT title FROM albums WHERE id=(SELECT main FROM lb_same LIMIT 1)", [], |r| r.get(0)).unwrap();
        assert_eq!(t, "星の歌");
    }
}

/// 同名的兩個人依專輯分開時，專輯的演出者也要換；還原後回到原樣。
#[test]
fn people_with_the_same_name_can_be_told_apart() {
    let (t, mut db) = library(&[d("1", "甲集", "同名", A), d("2", "乙集", "同名", OTHER)]);
    let roots = [lib::normpath(t.path().join("音樂").to_str().unwrap())];
    let of = |db: &Connection, f: &str| db.query_row("SELECT group_concat(p.name) FROM album_artists x JOIN people p ON p.id=x.person_id JOIN albums a ON a.id=x.album_id WHERE a.folder LIKE '%'||?", [f], |r| r.get::<_, String>(0)).unwrap();
    let (who, b): (i64, i64) = (db.query_row("SELECT id FROM people WHERE name='同名'", [], |r| r.get(0)).unwrap(), db.query_row("SELECT id FROM albums WHERE title='乙集'", [], |r| r.get(0)).unwrap());
    edit::set(&mut db, "person", &[who], json!({"apart": {"name": "另一位", "albums": [b]}}).as_object().unwrap()).unwrap();
    index::rebuild(&mut db, &roots).unwrap();
    assert_eq!((of(&db, "1").as_str(), of(&db, "2").as_str()), ("同名", "另一位"));
    let text: String = db.query_row("SELECT artist FROM albums WHERE id=?", [b], |r| r.get(0)).unwrap();
    assert_eq!(text, "另一位");
    edit::set(&mut db, "person", &[who], json!({"apart": {"name": null, "albums": [b]}}).as_object().unwrap()).unwrap();
    index::rebuild(&mut db, &roots).unwrap();
    assert_eq!(of(&db, "2"), "同名");
    assert_eq!(db.query_row("SELECT COUNT(*) FROM lb_edit", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
}

#[test]
fn a_catalog_number_is_not_a_disc_number() {
    let (_tmp, db) = library(&[d("1", "海へ (ABCD-1234)", "甲", A), d("2", "空へ CD2", "甲", OTHER), d("3", "ベスト CD-12", "甲", BIG)]);
    let mut q = db.prepare("SELECT title FROM albums ORDER BY id").unwrap();
    let titles: Vec<String> = q.query_map([], |r| r.get(0)).unwrap().map(|x| x.unwrap()).collect();
    assert_eq!(titles, ["海へ (ABCD-1234)", "空へ", "ベスト"]);
}

/// 同一張有放不出來的（版權鎖）與放得出來的：主要的是放得出來的那張，除非使用者自己選。
#[test]
fn the_playable_edition_is_the_main_one() {
    let (_t, mut db) = library(&[d("A", "星の歌", "歌手", A), d("B", "星の歌", "歌手", A)]);
    // 先加入的那張換成有版權鎖的 WMA
    db.execute_batch("UPDATE files SET path=replace(path,'.flac','.wma'),tags=json_set(tags,'$.ok',json('false'),'$.err','有版權保護，不能播放') WHERE added=0").unwrap();
    let main = |db: &Connection| db.query_row("SELECT a.folder FROM lb_same s JOIN albums a ON a.id=s.main LIMIT 1", [], |r| r.get::<_, String>(0)).unwrap().chars().last();
    index::rebuild(&mut db, &[]).unwrap();
    assert_eq!((groups(&db), main(&db)), (["A＝B".to_string()].into(), Some('B')));
    db.execute_batch("UPDATE files SET tags=json_set(tags,'$.ok',json('true')) WHERE added=0").unwrap();
    index::rebuild(&mut db, &[]).unwrap();
    assert_eq!(main(&db), Some('A'), "都放得出來：先加入的");
}

/// 拆開一個版本只動那一張：原本和它同一組的，不會改跟別張在一起而從清單上不見。回到自動、復原都是原本的樣子。
#[test]
fn splitting_leaves_the_others_alone() {
    const EARLY: &[(&str, f64)] = &[("星の歌", 236.5), ("夜の道", 197.0), ("朝の光", 306.5), ("花", 176.5)];
    const LATE: &[(&str, f64)] = &[("星の歌", 243.5), ("夜の道", 204.0), ("朝の光", 313.5), ("花", 183.5)];
    let list = [d("1", "Album", "甲", A), d("2", "Album (2019 Remaster)", "甲", LATE), d("3", "Album (Remastered)", "甲", EARLY)];
    let (t, mut db) = library(&list);
    let roots = [lib::normpath(t.path().join("音樂").to_str().unwrap())];
    let id = |db: &Connection, n: &str| db.query_row("SELECT id FROM albums WHERE folder LIKE '%'||?", [n], |r| r.get::<_, i64>(0)).unwrap();
    let first = BTreeSet::from(["1＝2".to_string()]);
    assert_eq!(groups(&db), first, "1 和兩張都對得上，2 和 3 對不上");
    // 本來就分開的，拆了之後照舊是自動的：現有的分組不會因為更新而變
    index::rebuild(&mut db, &roots).unwrap();
    assert_eq!(groups(&db), first);

    let b = id(&db, "2");
    let back = editions::change(&mut db, "split", &[b]).unwrap();
    assert_eq!(groups(&db), BTreeSet::new());
    index::rebuild(&mut db, &roots).unwrap();
    assert_eq!(groups(&db), BTreeSet::new(), "重新掃描之後也一樣");
    editions::undo(&mut db, &back).unwrap();
    assert_eq!(groups(&db), first);
    assert_eq!(db.query_row("SELECT COUNT(*) FROM lb_edition", [], |r| r.get::<_, i64>(0)).unwrap(), 0, "復原之後什麼都不留");

    editions::change(&mut db, "split", &[b]).unwrap();
    editions::change(&mut db, "auto", &[b]).unwrap();
    assert_eq!(groups(&db), first);
    assert_eq!(db.query_row("SELECT COUNT(*) FROM lb_edition", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    // 之後自己合併過的，不再跟著當初拆開的那一張
    editions::change(&mut db, "split", &[b]).unwrap();
    let (a, c) = (id(&db, "1"), id(&db, "3"));
    editions::change(&mut db, "merge", &[a, c]).unwrap();
    editions::change(&mut db, "auto", &[b]).unwrap();
    assert!(groups(&db).iter().any(|g| g.contains("1＝") && g.contains('3')), "{:?}", groups(&db));
}
