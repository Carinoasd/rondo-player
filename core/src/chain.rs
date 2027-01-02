//! 歌曲接龍：從一首走到另一首，相鄰的兩首都有同一個人（演出、作曲、作詞、編曲）。走最少步的路，同樣長的隨機挑。
//!
//! 用電台的索引：伴奏、廣播劇、很短的片段、整張一檔的不走，收起來的版本用主要的那一首。說過電台不播的也不走。
use crate::library::Result;
use crate::radio::{Index, Kind, Track};
use crate::server::{bad, internal, ok, Ctx, Reply};
use axum::extract::{Query, State};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

/// 每一段中間最多多放幾首。
const MORE: usize = 5;

/// 這首歌的人，與他做了什麼。
fn who(t: &Track) -> impl Iterator<Item = (Kind, u32)> + '_ {
    t.feats.iter().copied().filter(|f| matches!(f.0, Kind::Artist | Kind::Composer | Kind::Lyricist | Kind::Arranger))
}

/// 一段：上一首和這一首都有的人。
#[derive(Debug, PartialEq)]
pub struct Step {
    pub id: i64,
    pub by: Option<u32>,
}

/// 從 `from` 走到 `to`；接不起來是空的。`more` 是每一段中間多放幾首同一個人的歌。
pub fn walk(x: &Index, from: i64, to: i64, more: usize, off: &HashSet<i64>, r: &mut fastrand::Rng) -> Vec<Step> {
    let (Some(a), Some(b)) = (x.get(from), x.get(to)) else { return Vec::new() };
    if from == to {
        return Vec::new();
    }
    let good = |t: &Track| !t.odd && t.main == 0 && t.short < 2 && t.long < 2 && !off.contains(&t.id) && !x.same(a, t) && !x.same(b, t);
    let mut of: HashMap<u32, Vec<&Track>> = HashMap::new();
    for t in x.tracks.iter().filter(|t| t.id == to || good(t)) {
        let mut seen: Vec<u32> = who(t).map(|f| f.1).collect();
        seen.sort_unstable();
        seen.dedup();
        seen.into_iter().for_each(|p| of.entry(p).or_default().push(t));
    }
    of.values_mut().for_each(|l| r.shuffle(l));
    // 一圈一圈往外走；每個人、每首歌只走一次
    let (mut back, mut met) = (HashMap::from([(from, (0i64, 0u32))]), HashSet::new());
    let mut edge = vec![a];
    'out: while !edge.is_empty() {
        let mut next = Vec::new();
        r.shuffle(&mut edge);
        for t in edge {
            let mut all: Vec<_> = who(t).collect();
            // 同一首裡的演出者與作曲者比作詞、編曲更像是「接得起來」
            all.sort_by(|p, q| q.0.weight().total_cmp(&p.0.weight()));
            for (_, p) in all {
                if !met.insert(p) {
                    continue;
                }
                for n in of.get(&p).into_iter().flatten() {
                    if let std::collections::hash_map::Entry::Vacant(e) = back.entry(n.id) {
                        e.insert((t.id, p));
                        next.push(*n);
                    }
                    if n.id == to {
                        break 'out;
                    }
                }
            }
        }
        edge = next;
    }
    let mut path = Vec::new();
    let mut at = to;
    while at != from {
        let Some((before, p)) = back.get(&at) else { return Vec::new() };
        path.push(Step { id: at, by: Some(*p) });
        at = *before;
    }
    path.push(Step { id: from, by: None });
    path.reverse();
    if more == 0 {
        return path;
    }
    // 同一首歌只放一次，包含別的版本
    let mut used: Vec<&Track> = path.iter().filter_map(|s| x.get(s.id)).collect();
    let mut out = Vec::new();
    for s in path {
        if let Some(p) = s.by {
            let mut n = 0;
            for t in of.get(&p).into_iter().flatten() {
                if n == more.min(MORE) {
                    break;
                }
                if !used.iter().any(|u| u.id == t.id || x.same(u, t)) {
                    used.push(t);
                    out.push(Step { id: t.id, by: Some(p) });
                    n += 1;
                }
            }
        }
        out.push(s);
    }
    out
}

fn name(db: &Connection, id: u32) -> Result<Option<String>> {
    db.prepare_cached("SELECT name FROM people WHERE id=?").and_then(|mut q| q.query_row([id], |r| r.get(0)).optional()).map_err(|e| e.to_string())
}

/// 走過的歌與每一段是誰。`seed` 相同時走法相同，換一條就換一個數字。
pub async fn answer(State(app): State<Ctx>, Query(q): Query<HashMap<String, String>>) -> Reply {
    let n = |k: &str| q.get(k).and_then(|v| v.parse::<i64>().ok()).ok_or_else(|| bad(k));
    let (from, to, more, seed) = (n("from")?, n("to")?, n("more")?.clamp(0, MORE as i64) as usize, n("seed")? as u64);
    let me = app.clone();
    ok(app.query(move |db| {
        let x = me.index(db)?;
        let off = crate::mute::tracks(db, f64::MAX)?;
        let mut list = Vec::new();
        for s in walk(&x, from, to, more, &off, &mut fastrand::Rng::with_seed(seed)) {
            let by = match s.by {
                Some(p) => Some(json!({"id": p, "name": name(db, p)?})),
                None => None,
            };
            list.push(json!({"id": s.id, "by": by}));
        }
        Ok(Value::from(list))
    }).await.map_err(internal)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library as lib;

    /// 每首：曲名、演出者、作曲者。
    fn home(songs: &[(&str, &str, &str)]) -> (Connection, HashMap<String, i64>) {
        let mut db = lib::connect(&tempfile::tempdir().unwrap().keep().join("library.db")).unwrap();
        for (i, (title, artist, composer)) in songs.iter().enumerate() {
            let t = json!({"ok": true, "title": title, "album": format!("專輯{i}"), "artist": [artist], "composer": [composer], "track": 1, "dur": 200});
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/{i}.flac"), t.to_string())).unwrap();
        }
        lib::rebuild(&mut db, &[]).unwrap();
        let ids = songs.iter().enumerate().map(|(i, s)| (s.0.to_string(), db.query_row("SELECT id FROM tracks WHERE path=?", [format!("/{i}.flac")], |r| r.get(0)).unwrap())).collect();
        (db, ids)
    }

    #[test]
    fn walks_from_song_to_song() {
        // 計畫裡的例子：GO! GO! MANIAC → OxT 的歌 → ようこそジャパリパークへ
        let (db, id) = home(&[("GO! GO! MANIAC", "放課後ティータイム", "Tom-H@ck"), ("Clattanoia", "オーイシマサヨシ", "Tom-H@ck"), ("Clattanoia (off vocal)", "オーイシマサヨシ", "Tom-H@ck"), ("ようこそジャパリパークへ", "どうぶつビスケッツ", "オーイシマサヨシ"),
            ("ようこそジャパリパークへ (TV size)", "どうぶつビスケッツ", "オーイシマサヨシ"), ("Cagayake!GIRLS", "放課後ティータイム", "Tom-H@ck"), ("君じゃなきゃダメみたい", "オーイシマサヨシ", "オーイシマサヨシ"), ("孤島", "誰也不認識", "也沒有別的歌")]);
        let x = Index::build(&db, &HashMap::new()).unwrap();
        let go = |a: &str, b: &str, more, off: &[&str], seed| {
            let l = walk(&x, id[a], id[b], more, &off.iter().map(|t| id[*t]).collect(), &mut fastrand::Rng::with_seed(seed));
            // 相鄰的兩首真的都有那個人
            for w in l.windows(2) {
                let has = |i: i64| who(x.get(i).unwrap()).any(|f| Some(f.1) == w[1].by);
                assert!(has(w[0].id) && has(w[1].id), "{l:?}");
            }
            l.iter().map(|s| id.iter().find(|x| *x.1 == s.id).unwrap().0.clone()).collect::<Vec<_>>()
        };
        for seed in 0..40 {
            assert_eq!(go("GO! GO! MANIAC", "ようこそジャパリパークへ", 0, &[], seed), ["GO! GO! MANIAC", "Clattanoia", "ようこそジャパリパークへ"]);
            let long = go("GO! GO! MANIAC", "ようこそジャパリパークへ", 1, &[], seed);
            assert_eq!(long, ["GO! GO! MANIAC", "Cagayake!GIRLS", "Clattanoia", "君じゃなきゃダメみたい", "ようこそジャパリパークへ"], "伴奏與別的版本不走");
        }
        assert_eq!(go("GO! GO! MANIAC", "Cagayake!GIRLS", 0, &[], 1).len(), 2, "本來就有同一個人");
        assert_eq!(go("Clattanoia (off vocal)", "ようこそジャパリパークへ", 0, &[], 1).len(), 2, "從伴奏出發也可以");
        for (a, b, off) in [("GO! GO! MANIAC", "孤島", &[][..]), ("孤島", "GO! GO! MANIAC", &[]), ("孤島", "孤島", &[]), ("GO! GO! MANIAC", "ようこそジャパリパークへ", &["Clattanoia"])] {
            assert!(go(a, b, 3, off, 1).is_empty(), "接不起來：{a} {b}");
        }
    }
}
