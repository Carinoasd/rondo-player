//! 每日推薦與「很久沒聽」：只看本機的播放紀錄與最愛，每天換一批，當天不變。
use crate::library::Result;
use crate::radio::{self, owner, Index, Kind, Map, Profile, Taste, Track};
use rusqlite::Connection;
use serde_json::Value;
use std::collections::HashSet;

const DAY: f64 = 86400.0;
/// 一批幾首
pub const N: usize = 18;
/// 這麼多天沒聽才算很久
const LONG: f64 = 180.0;
/// 候選夠多時，隔這麼多天才會再推薦同一張專輯
const ROUND: usize = 14;

/// 編號與理由。
pub type Batch = Vec<(i64, Value)>;

/// 這台電腦所在時區，今天從什麼時候開始。
pub fn midnight(db: &Connection) -> Result<f64> {
    db.query_row("SELECT CAST(strftime('%s','now','localtime','start of day','utc') AS REAL)", [], |r| r.get(0)).map_err(|e| e.to_string())
}

/// 聽過與喜歡的歌，換成每個人、每部作品的份量。最近聽的比重高。
fn want(x: &Index, taste: &Taste, now: f64) -> Map<radio::Feat, f64> {
    let mut out: Map<radio::Feat, f64> = Map::default();
    let ids: HashSet<i64> = taste.plays.keys().chain(&taste.liked).copied().collect();
    let mut ids: Vec<i64> = ids.into_iter().collect();
    ids.sort_unstable(); // 加總的順序固定，同一天每次算都一樣
    for id in ids {
        let Some(t) = x.get(id) else { continue };
        let (n, at) = taste.plays.get(&id).copied().unwrap_or((1, 0.0));
        let recent = 0.3 + 0.7 * 0.5f64.powf((now - at) / DAY / 90.0);
        let much = ((n as f64).ln_1p() + if taste.liked.contains(&id) { 1.0 } else { 0.0 }) * recent;
        let mut seen = Vec::new();
        for f in t.feats.iter().filter(|f| f.0 != Kind::Genre) {
            if !seen.contains(&owner(*f)) {
                seen.push(owner(*f));
                *out.entry(*f).or_default() += much;
            }
        }
    }
    out.iter_mut().for_each(|(f, w)| *w = w.ln_1p() * f.0.weight() * x.rarity(*f));
    out
}

/// 把候選的專輯分成幾批輪流，這樣不必記住推薦過什麼，也不會天天重複。每批約 `per` 張。
fn turn(x: &Index, day: i64, per: usize, ok: impl Fn(&Track) -> bool) -> impl Fn(&Track) -> bool {
    let albums: HashSet<i64> = x.tracks.iter().filter(|t| ok(t)).map(|t| t.album).collect();
    let k = (albums.len() / per).clamp(1, ROUND) as i64;
    move |t| ok(t) && fastrand::Rng::with_seed(t.album as u64).i64(0..k) == day.rem_euclid(k)
}

/// `day` 是今天的開始。只用這之前的紀錄，所以同一天內不變。前一批是沒聽過的，後一批是以前常聽、很久沒聽的。
pub fn today(db: &Connection, x: &Index, day: f64) -> Result<(Batch, Batch)> {
    let taste = Taste::at(db, day)?.on(x);
    let want = want(x, &taste, day);
    if want.is_empty() {
        return Ok(Default::default());
    }
    let p = Profile::of(x, want);
    let no = (day / DAY).round() as i64;
    let rng = || fastrand::Rng::with_seed(no as u64);
    let heard: Vec<i64> = taste.plays.keys().chain(&taste.liked).copied().collect();
    let new = turn(x, no, N * 4, |t| !taste.plays.contains_key(&t.id) && !taste.liked.contains(&t.id) && p.fits(t) >= 1.0);
    let fresh = radio::pick_from(x, &p, &taste, &[], &heard, N, &mut rng(), &|t| f64::from(u8::from(new(t))));
    // 聽過好幾次或加了最愛
    let fond = |t: &Track| {
        let (n, at) = taste.plays.get(&t.id).copied().unwrap_or_default();
        let n = n as f64 + if taste.liked.contains(&t.id) { 5.0 } else { 0.0 };
        if at > 0.0 && n >= 3.0 && day - at > LONG * DAY { n } else { 0.0 }
    };
    let old = turn(x, no, 12, |t| fond(t) > 0.0);
    let old = radio::pick_from(x, &p, &taste, &[], &[], N, &mut rng(), &|t| if old(t) { fond(t) } else { 0.0 });
    Ok((radio::explain(db, x, &p, &fresh)?, radio::explain(db, x, &p, &old)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library as lib;
    use serde_json::json;
    use std::collections::HashMap;

    /// 沒聽過的才推薦、很久沒聽的才算、同一天不變、隔天換一批，而且說得出理由。
    #[test]
    fn a_new_batch_every_day() {
        let mut db = lib::connect(&tempfile::tempdir().unwrap().keep().join("library.db")).unwrap();
        for i in 0..900 {
            let title = if i % 9 == 0 { format!("曲{i} (off vocal)") } else { format!("曲{i}") };
            let t = json!({"ok": true, "title": title, "album": format!("專輯{}", i / 3), "artist": [format!("演者{}", i / 3 % 40)], "composer": [format!("作曲{}", i % 25)], "track": i % 3 + 1, "dur": 240});
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/{i:03}.flac"), t.to_string())).unwrap();
        }
        lib::rebuild(&mut db, &[]).unwrap();
        let x = Index::build(&db, &HashMap::new()).unwrap();
        let day = midnight(&db).unwrap();
        assert!(day <= lib::now() && lib::now() - day < 90000.0 && day.rem_euclid(900.0) == 0.0);
        assert_eq!(today(&db, &x, day).unwrap(), (vec![], vec![]));
        let play = |i: i64, ago: f64| db.execute("INSERT INTO plays VALUES(?,?)", (format!("/{i:03}.flac"), day - ago * DAY)).unwrap();
        for i in 0..60 {
            (0..4).for_each(|k| { play(i, if i < 30 { 300.0 + f64::from(k) } else { 10.0 }); });
        }
        let get = |d: i32| today(&db, &x, day + f64::from(d) * DAY).unwrap();
        let ids = |b: &Batch| b.iter().map(|x| x.0).collect::<HashSet<_>>();
        let track = |i: &i64| x.get(*i).unwrap();
        let (new, old) = get(0);
        let heard: HashSet<i64> = lib::ids(&db, "SELECT id FROM tracks WHERE path IN (SELECT path FROM plays)", vec![]).unwrap().into_iter().collect();
        let gone: HashSet<i64> = lib::ids(&db, "SELECT id FROM tracks WHERE path<'/030'", vec![]).unwrap().into_iter().collect();
        assert!(new.len() == N && ids(&new).is_disjoint(&heard) && new.iter().all(|t| t.1["name"].is_string() && t.0 % 9 != 1), "{new:?}");
        assert!(old.len() > 5 && ids(&old).is_subset(&gone), "{old:?}");
        assert_eq!(new.iter().map(|t| track(&t.0).album).collect::<HashSet<_>>().len(), N);
        play(500, -0.2); // 今天才聽的，明天才算
        assert_eq!(get(0), (new.clone(), old));
        assert!(ids(&get(1).0).is_disjoint(&ids(&new)));
    }

    /// 常聽的作曲者有長曲時也會推薦；伴奏、沒有作曲者的長錄音、整張一檔不推薦。
    #[test]
    fn long_pieces_are_recommended_too() {
        let mut db = lib::connect(&tempfile::tempdir().unwrap().keep().join("library.db")).unwrap();
        for i in 0..400 {
            for (n, (title, composer, dur)) in [("曲", "作曲", 240), ("曲 [Inst]", "作曲", 240), ("組曲", "作曲", 1500), ("第1話", "", 1500), ("全曲", "作曲", 3600)].into_iter().enumerate() {
                let by = if composer.is_empty() { json!([]) } else { json!([format!("{composer}{}", i % 20)]) };
                let t = json!({"ok": true, "title": format!("{i}{title}"), "album": format!("專輯{i}-{n}"), "artist": [format!("演者{}", i % 50)], "composer": by, "track": 1, "dur": dur});
                db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/{i:03}/{n}.flac"), t.to_string())).unwrap();
            }
        }
        lib::rebuild(&mut db, &[]).unwrap();
        let x = Index::build(&db, &HashMap::new()).unwrap();
        let day = midnight(&db).unwrap();
        // 聽過的有一般的歌，也有長曲
        for i in (0..400).filter(|i| i % 20 < 3) {
            for n in [0, 2] {
                (0..4).for_each(|k| { db.execute("INSERT INTO plays VALUES(?,?)", (format!("/{i:03}/{n}.flac"), day - (200.0 + f64::from(k)) * DAY)).unwrap(); });
            }
        }
        let mut sum = [[0; 5]; 2];
        for d in 0..14 {
            let (new, old) = today(&db, &x, day + f64::from(d) * DAY).unwrap();
            for (sum, batch) in sum.iter_mut().zip([new, old]) {
                batch.iter().for_each(|t| sum[((t.0 - 1) % 5) as usize] += 1);
            }
        }
        println!("曲、伴奏、長曲、廣播劇、整張一檔：每日推薦 {:?}，很久沒聽 {:?}", sum[0], sum[1]);
        assert!(sum.iter().all(|s| s[0] > 20 && s[2] > 20 && s[1] + s[3] + s[4] == 0), "{sum:?}");
    }

    /// 收起來的版本不推薦；以前常聽的是收起來的那張時，很久沒聽列主要的那張，也不會當成沒聽過的。
    #[test]
    fn hidden_editions_count_for_the_main_one() {
        let mut db = lib::connect(&tempfile::tempdir().unwrap().keep().join("library.db")).unwrap();
        for i in 0..60 {
            for (k, album) in [format!("專輯{i}"), format!("專輯{i} [Hi-Res]")].iter().enumerate() {
                for n in 1..=4 {
                    let t = json!({"ok": true, "title": format!("曲{i}-{n}"), "album": album, "artist": [format!("演者{}", i % 10)], "composer": [format!("作曲{}", i % 6)], "track": n, "dur": 200 + n * 10, "bits": 16 + 8 * k, "rate": 44100});
                    db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/{i:02}/{k}/{n}.flac"), t.to_string())).unwrap();
                }
            }
        }
        lib::rebuild(&mut db, &[]).unwrap();
        assert_eq!(db.query_row("SELECT COUNT(*) FROM lb_same e JOIN tracks t ON t.album_id=e.main WHERE e.main<>e.album_id AND t.path LIKE '%/1/%'", [], |r| r.get::<_, i64>(0)).unwrap(), 240, "主要的是 Hi-Res 那張");
        let x = Index::build(&db, &HashMap::new()).unwrap();
        let day = midnight(&db).unwrap();
        // 前二十張聽的都是收起來的那個版本
        for i in 0..20 {
            for n in 1..=4 {
                (0..5).for_each(|k| { db.execute("INSERT INTO plays VALUES(?,?)", (format!("/{i:02}/0/{n}.flac"), day - (300.0 + f64::from(k)) * DAY)).unwrap(); });
            }
        }
        let mut seen = [0; 4];
        for d in 0..14 {
            let (new, old) = today(&db, &x, day + f64::from(d) * DAY).unwrap();
            for (k, batch) in [new, old].iter().enumerate() {
                for (id, _) in batch {
                    let (album, main): (i64, bool) = db.query_row("SELECT CAST(substr(path,2,2) AS INT),path LIKE '%/1/%' FROM tracks WHERE id=?", [id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
                    assert_eq!(k == 1, album < 20, "聽過的是另一個版本");
                    seen[k * 2 + usize::from(main)] += 1;
                }
            }
        }
        println!("每日推薦：收起來的 {}、主要的 {}；很久沒聽：收起來的 {}、主要的 {}", seen[0], seen[1], seen[2], seen[3]);
        assert!(seen[0] == 0 && seen[1] > 100 && seen[2] == 0 && seen[3] > 50, "{seen:?}");
    }
}
