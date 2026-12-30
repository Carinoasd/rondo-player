//! 同名的歌：同一首的不同版本要認得出來，剛好同名的另一首不能混在一起。
use crate::world::World;
use fastrand::Rng;
use rondo_core::{browse, library as lib, radio::Index};
use std::collections::HashMap;

/// 版本的寫法。同一首歌的每個版本各抽一種。
const VERSION: [&str; 12] = ["", "", "", " (TV Size)", " -Short Ver.-", "【TVサイズ】", " (Off Vocal)", " 〜Piano Ver.〜", " (2019 Remaster)", " ～Acoustic Version～", " [Live]", "(カラオケ)"];

/// 模擬音樂庫改成評測用：精選與單曲各用不同的版本寫法，部分歌曲改成和別首同名，部分沒寫作曲者，部分作曲者寫法不同。
pub fn run(w: &World, seed: u64, wrong: bool) {
    let mut r = Rng::with_seed(seed ^ 0x5a3e);
    let mut by: HashMap<usize, Vec<usize>> = HashMap::new();
    w.songs.iter().enumerate().for_each(|(i, s)| by.entry(s.song).or_default().push(i));
    let mut songs: Vec<(usize, Vec<usize>)> = by.into_iter().collect();
    songs.sort_unstable();
    let plain: Vec<String> = songs.iter().map(|s| w.songs[s.1[0]].title.split(" (").next().unwrap().to_string()).collect();
    w.db.execute_batch("BEGIN").unwrap();
    let mut title = w.db.prepare("UPDATE tracks SET title=? WHERE id=?").unwrap();
    for (k, (_, l)) in songs.iter().enumerate() {
        // 每三十首有一首和別首剛好同名
        let name = if k > 0 && r.u8(..30) == 0 { &plain[r.usize(..k)] } else { &plain[k] };
        for i in l {
            title.execute((format!("{name}{}", VERSION[r.usize(..VERSION.len())]), *i as i64 + 1)).unwrap();
        }
    }
    drop(title);
    // 一成的版本沒寫作曲與作詞
    let mut drop_credits = w.db.prepare("DELETE FROM credits WHERE track_id=? AND role IN ('composer','lyricist')").unwrap();
    (1..=w.songs.len() as i64).filter(|_| r.u8(..10) == 0).collect::<Vec<_>>().into_iter().for_each(|i| { drop_credits.execute([i]).unwrap(); });
    drop(drop_credits);
    // 半成的版本由別人翻唱
    let singers = lib::ids(&w.db, "SELECT DISTINCT person_id FROM credits WHERE role='artist' ORDER BY person_id", vec![]).unwrap();
    let mut cover = w.db.prepare("UPDATE OR IGNORE credits SET person_id=? WHERE track_id=? AND role='artist' AND pos=0").unwrap();
    for i in 1..=w.songs.len() as i64 {
        if r.u8(..20) == 0 {
            cover.execute((singers[r.usize(..singers.len())], i)).unwrap();
        }
    }
    drop(cover);
    w.db.execute_batch("COMMIT").unwrap();

    let x = Index::build(&w.db, &browse::facets(&w.db).unwrap()).unwrap();
    let names: HashMap<i64, String> = lib::rows(&w.db, "SELECT id,title FROM tracks", vec![]).unwrap().iter().map(|r| (r["id"].as_i64().unwrap(), r["title"].as_str().unwrap().to_string())).collect();
    let (mut found, mut pairs) = (0, 0);
    for (_, l) in &songs {
        for (n, a) in l.iter().enumerate() {
            for b in &l[..n] {
                pairs += 1;
                found += usize::from(x.alike(*a as i64 + 1, *b as i64 + 1));
            }
        }
    }
    // 看起來同名、其實是不同的歌
    let mut like: HashMap<String, Vec<usize>> = HashMap::new();
    for i in 0..w.songs.len() {
        let t = &names[&(i as i64 + 1)];
        like.entry(VERSION.iter().skip(3).find_map(|v| t.strip_suffix(v)).unwrap_or(t).to_string()).or_default().push(i);
    }
    let (mut bad, mut others, mut said) = (0, 0, Vec::new());
    for l in like.values() {
        for (n, a) in l.iter().enumerate() {
            for b in l[..n].iter().filter(|b| w.songs[**b].song != w.songs[*a].song) {
                others += 1;
                if x.alike(*a as i64 + 1, *b as i64 + 1) {
                    bad += 1;
                    said.push((*a as i64 + 1, *b as i64 + 1));
                }
            }
        }
    }
    println!("同一首歌的版本 {pairs} 對：認出 {:.2}%", 100.0 * found as f64 / pairs as f64);
    println!("剛好同名的不同首 {others} 對：弄混 {:.2}%", 100.0 * bad as f64 / others as f64);
    if wrong {
        said.sort_unstable();
        let who = |i: i64| lib::rows(&w.db, "SELECT c.role,p.name FROM credits c JOIN people p ON p.id=c.person_id WHERE track_id=? ORDER BY role,pos", vec![i.into()]).unwrap().iter().map(|r| format!("{}:{}", &r["role"].as_str().unwrap()[..3], r["name"].as_str().unwrap())).collect::<Vec<_>>().join(" ");
        said.iter().take(25).for_each(|(a, b)| println!("  {}〔{}〕／{}〔{}〕", names[a], who(*a), names[b], who(*b)));
    }
}
