//! 專輯版本的評測：自製的成對專輯，附上該不該歸在一起。量命中與誤併，改規則時要比這裡好。
use rondo_core::{index, library as lib};
use rusqlite::params;
use serde_json::json;

type Songs = &'static [(&'static str, f64)];
/// （名稱, 專輯演出者, 曲目）
type Side = (&'static str, &'static str, Songs);

const ONE: Songs = &[("海へ", 250.0), ("副歌", 210.0), ("海へ (Instrumental)", 250.0), ("副歌 (Instrumental)", 210.0)];
const ONE_OFF: Songs = &[("海へ", 250.0), ("副歌", 210.0), ("海へ -off vocal ver.-", 250.0), ("副歌 -off vocal ver.-", 210.0)];
const ONE_TV: Songs = &[("海へ", 250.0), ("副歌", 210.0), ("海へ (TV size ver.)", 90.0), ("海へ (Instrumental)", 250.0)];
const ONE_NUMBERED: Songs = &[("01. 海へ", 250.0), ("02. 副歌", 210.0), ("03. 海へ (Instrumental)", 250.0), ("04. 副歌 (Instrumental)", 210.0)];
const ONE_FEAT: Songs = &[("海へ feat. 乙", 250.0), ("副歌", 210.0), ("海へ (Instrumental)", 250.0), ("副歌 (Instrumental)", 210.0)];
const ONE_WIDE: Songs = &[("海へ　", 250.0), ("副歌", 211.0), ("海へ（Instrumental）", 250.0), ("副歌（Instrumental）", 210.0)];
const SOLO: Songs = &[("海へ", 250.0)];
const TV: Songs = &[("海へ (TV size)", 90.0)];
const ALBUM: Songs = &[("序", 60.0), ("海へ", 250.0), ("夜の道", 200.0), ("朝の光", 310.0), ("花", 180.0), ("星", 222.0), ("風", 199.0), ("終", 90.0)];
const ALBUM_PLUS: Songs = &[("序", 60.0), ("海へ", 250.0), ("夜の道", 200.0), ("朝の光", 310.0), ("花", 180.0), ("星", 222.0), ("風", 199.0), ("終", 90.0), ("おまけ", 240.0), ("おまけ2", 140.0)];
const ALBUM_ORDER: Songs = &[("海へ", 250.0), ("序", 60.0), ("夜の道", 200.0), ("朝の光", 310.0), ("花", 180.0), ("星", 222.0), ("風", 199.0), ("終", 90.0)];
const ALBUM_LIVE: Songs = &[("序", 75.0), ("海へ", 275.0), ("夜の道", 230.0), ("朝の光", 333.0), ("花", 210.0), ("星", 260.0), ("風", 220.0), ("終", 120.0)];
const ALBUM_OTHER: Songs = &[("序", 60.0), ("空", 251.0), ("昼の道", 201.0), ("月の光", 300.0), ("木", 181.0), ("雲", 223.0), ("雨", 198.0), ("終", 90.0)];
const CHARA_A: Songs = &[("主題歌 (甲 ver.)", 250.0), ("甲のうた", 210.0), ("主題歌 (Instrumental)", 250.0)];
const CHARA_B: Songs = &[("主題歌 (乙 ver.)", 250.0), ("乙のうた", 230.0), ("主題歌 (Instrumental)", 250.0)];
const FEAT_A: Songs = &[("海へ feat. 甲", 250.0), ("海へ (Instrumental)", 250.0)];
const FEAT_B: Songs = &[("海へ feat. 乙", 250.0), ("海へ (Instrumental)", 250.0)];
const TALK_A: Songs = &[("主題歌", 250.0), ("第1話", 200.0), ("主題歌 (Instrumental)", 250.0)];
const TALK_B: Songs = &[("主題歌", 250.0), ("第2話", 201.0), ("主題歌 (Instrumental)", 250.0)];
const COVERS: Songs = &[("海へ", 250.0), ("空へ", 210.0), ("森へ", 240.0), ("街へ", 230.0), ("家へ", 200.0)];
const DRAMA_A: Songs = &[("オープニング", 30.0), ("第1話", 900.0), ("エンディング", 60.0), ("キャストコメント", 300.0)];
const DRAMA_B: Songs = &[("オープニング", 30.0), ("第2話", 950.0), ("エンディング", 60.0), ("キャストコメント", 302.0)];

const SAME: &[(&str, Side, Side)] = &[
    ("初回生産限定盤", ("海へ(初回生産限定盤)", "甲", ONE), ("海へ", "甲", ONE)),
    ("初回限定盤A", ("海へ【初回限定盤A】", "甲", ONE), ("海へ【通常盤】", "甲", ONE)),
    ("期間生産限定アニメ盤", ("海へ(期間生産限定アニメ盤)", "甲", ONE_TV), ("海へ(通常盤)", "甲", ONE)),
    ("附 DVD", ("海へ (CD+DVD)", "甲", ONE), ("海へ", "甲", ONE)),
    ("附藍光", ("海へ [初回限定盤 CD+Blu-ray]", "甲", ONE), ("海へ", "甲", ONE)),
    ("DVD付", ("海へ (DVD付)", "甲", ONE), ("海へ", "甲", ONE)),
    ("Type-A 在括號外", ("海へ Type-A", "甲", ONE), ("海へ Type-B", "甲", ONE)),
    ("數位單曲", ("海へ - Single", "甲", ONE), ("海へ", "甲", ONE)),
    ("數位 EP", ("海へ - EP", "甲", ONE), ("海へ", "甲", ONE)),
    ("只有一首的數位單曲", ("海へ - Single", "甲", SOLO), ("海へ", "甲", ONE)),
    ("品番在前", ("[ABCD-1234] 海へ", "甲", ONE), ("海へ", "甲", ONE)),
    ("品番在後", ("海へ (ABCD-1234)", "甲", ONE), ("海へ", "甲", ONE)),
    ("名稱後面有演出者", ("海へ / 甲", "甲", ONE), ("海へ", "甲", ONE)),
    ("伴奏的寫法不同", ("海へ", "甲", ONE_OFF), ("海へ", "甲", ONE)),
    ("曲名前有曲號", ("海へ", "甲", ONE_NUMBERED), ("海へ", "甲", ONE)),
    ("曲名有 feat.", ("海へ", "甲", ONE_FEAT), ("海へ", "甲", ONE)),
    ("全形", ("海へ（通常盤）", "甲", ONE_WIDE), ("海へ", "甲", ONE)),
    ("加收曲", ("海の歌集 (Deluxe Edition)", "甲", ALBUM_PLUS), ("海の歌集", "甲", ALBUM)),
    ("曲序不同", ("海の歌集", "甲", ALBUM_ORDER), ("海の歌集", "甲", ALBUM)),
    ("重製", ("海の歌集 (Remastered 2020)", "甲", ALBUM), ("海の歌集", "甲", ALBUM)),
    ("週年", ("海の歌集 20周年記念盤", "甲", ALBUM_PLUS), ("海の歌集", "甲", ALBUM)),
    ("一邊沒有專輯演出者", ("海の歌集", "", ALBUM), ("海の歌集", "甲", ALBUM)),
    ("一邊寫群星", ("海の歌集", "Various Artists", ALBUM), ("海の歌集", "甲", ALBUM)),
    ("Hi-Res 標記", ("海の歌集 [24bit/96kHz]", "甲", ALBUM), ("海の歌集", "甲", ALBUM)),
    ("名稱標點", ("海の歌集!!", "甲", ALBUM), ("海の歌集！！", "甲", ALBUM)),
    ("SACD", ("海の歌集 (SACD Hybrid)", "甲", ALBUM), ("海の歌集", "甲", ALBUM)),
];

const DIFFERENT: &[(&str, Side, Side)] = &[
    ("單曲與同名專輯", ("海へ", "甲", ONE), ("海へ", "甲", ALBUM)),
    ("數位單曲與同名專輯", ("海へ - Single", "甲", SOLO), ("海へ", "甲", ALBUM)),
    ("TV size 單曲", ("海へ (TV size) - Single", "甲", TV), ("海へ", "甲", ONE)),
    ("現場版", ("海の歌集 LIVE", "甲", ALBUM_LIVE), ("海の歌集", "甲", ALBUM)),
    ("現場版、同名", ("海の歌集", "甲", ALBUM_LIVE), ("海の歌集", "甲", ALBUM)),
    ("同名不同內容", ("海の歌集", "甲", ALBUM_OTHER), ("海の歌集", "甲", ALBUM)),
    ("Vol.", ("海の歌集 Vol.1", "甲", ALBUM), ("海の歌集 Vol.2", "甲", ALBUM_OTHER)),
    ("廣播劇各集", ("ドラマCD 海", "甲", DRAMA_A), ("ドラマCD 海", "甲", DRAMA_B)),
    ("廣播劇各集、品番不同", ("ドラマCD 海 (ABCD-0001)", "甲", DRAMA_A), ("ドラマCD 海 (ABCD-0002)", "甲", DRAMA_B)),
    ("主題歌相同、集數不同", ("ドラマCD 海", "甲", TALK_A), ("ドラマCD 海", "甲", TALK_B)),
    ("客座不同", ("海へ", "甲", FEAT_A), ("海へ", "甲", FEAT_B)),
    ("數位單曲與迷你專輯", ("海へ - Single", "甲", SOLO), ("海へ", "甲", COVERS)),
    ("角色歌", ("キャラクターソング 甲", "甲", CHARA_A), ("キャラクターソング 乙", "乙", CHARA_B)),
    ("角色歌、同名", ("キャラクターソング", "Various Artists", CHARA_A), ("キャラクターソング", "Various Artists", CHARA_B)),
    ("名稱後面是別人", ("海へ / 乙", "甲", ONE), ("海へ / 丙", "甲", ONE)),
    ("翻唱", ("海へ", "乙", ONE), ("海へ", "甲", ONE)),
    ("兩人各自、專輯演出者寫群星", ("海の歌集", "Various Artists", ALBUM_OTHER), ("海の歌集", "甲", ALBUM)),
    ("伴奏專輯", ("海の歌集 (Instrumental)", "甲", ALBUM), ("海の歌集", "甲", ALBUM)),
    ("續集", ("海の歌集 II", "甲", ALBUM), ("海の歌集", "甲", ALBUM_OTHER)),
    ("年份", ("BEST 2010", "甲", ALBUM), ("BEST 2015", "甲", ALBUM)),
    ("名稱裡的品番樣式", ("計画 (ABC-1)", "甲", ALBUM), ("計画 (ABC-2)", "甲", ALBUM_OTHER)),
];

fn joined(a: &Side, b: &Side) -> bool {
    let tmp = tempfile::tempdir().unwrap();
    let mut db = lib::open(&tmp.path().join("library.db")).unwrap();
    let root = lib::normpath(tmp.path().join("音樂").to_str().unwrap());
    for (i, (title, who, songs)) in [a, b].into_iter().enumerate() {
        for (n, (song, dur)) in songs.iter().enumerate() {
            let mut tags = json!({"ok": true, "title": song, "artist": [if who.is_empty() || *who == "Various Artists" { "甲" } else { who }], "album": title, "track": n + 1, "disc": 1, "dur": dur, "bits": 16, "rate": 44100});
            if !who.is_empty() {
                tags["albumartist"] = json!([who]);
            }
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,?)", params![lib::normpath(&format!("{root}/{i}/{n:02}.flac")), tags.to_string(), i as i64]).unwrap();
        }
    }
    index::rebuild(&mut db, &[root]).unwrap();
    db.query_row("SELECT COUNT(*)>1 FROM lb_same", [], |r| r.get(0)).unwrap()
}

#[test]
fn hits_and_false_merges() {
    let miss: Vec<&str> = SAME.iter().filter(|x| !joined(&x.1, &x.2)).map(|x| x.0).collect();
    let wrong: Vec<&str> = DIFFERENT.iter().filter(|x| joined(&x.1, &x.2)).map(|x| x.0).collect();
    println!("命中 {}/{}，沒歸到：{miss:?}\n誤併 {}/{}：{wrong:?}", SAME.len() - miss.len(), SAME.len(), wrong.len(), DIFFERENT.len());
    assert!(miss.is_empty() && wrong.is_empty());
}
