//! 搜尋：手寫的題目，加上從音樂庫抽歌、照規則改寫的題目。看答案排第幾。
use crate::world::{list, World};
use fastrand::Rng;
use rondo_core::{library as lib, names};
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::Instant;

struct Q {
    q: String,
    kind: &'static str,
    want: Vec<String>,
    /// 同名時要的是哪一首（曲目編號）；空的只看名稱
    ids: Vec<i64>,
    ty: String,
}

const KINDS: [(&str, &str); 3] = [("track", "tracks"), ("album", "albums"), ("person", "people")];

fn swap_kana(s: &str) -> String {
    s.chars().map(|c| match c {
        'ぁ'..='ゖ' => char::from_u32(c as u32 + 0x60).unwrap(),
        'ァ'..='ヶ' => char::from_u32(c as u32 - 0x60).unwrap(),
        'a'..='z' | 'A'..='Z' | '0'..='9' => char::from_u32(c as u32 + 0xFEE0).unwrap(),
        c => c,
    }).collect()
}

/// 一個字的錯誤：漏字、多字、對調、換成別的字。
fn typo(r: &mut Rng, s: &str) -> String {
    let mut c: Vec<char> = s.chars().collect();
    let i = r.usize(..c.len());
    match r.usize(..4) {
        0 => drop(c.remove(i)),
        1 => c.insert(i, c[r.usize(..c.len())]),
        2 if i + 1 < c.len() && c[i] != c[i + 1] => c.swap(i, i + 1),
        _ => {
            let pool: Vec<char> = if c[i].is_ascii() { ('a'..='z').collect() } else if ('ぁ'..='ヶ').contains(&c[i]) { "あいうかきくさしすたちつなにはひまみらりアイウカキクサシスタチツナニハヒマミラリン".chars().collect() } else { "夢光空星花風約束心記憶永遠涙夜明奇跡翼青春".chars().collect() };
            c[i] = pool[r.usize(..pool.len())];
        }
    }
    c.into_iter().collect()
}

/// 只留文字，拿掉標點與空格。
fn bare(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).collect()
}

/// 新舊字不同的同名人物在資料庫裡是兩個人，列出哪一個都算。
fn plain(swaps: &[(String, String)], s: &str) -> String {
    swaps.iter().fold(names::key(s), |t, (a, b)| t.replace(&names::key(a), &names::key(b)))
}

fn swaps(v: &Value) -> Vec<(String, String)> {
    v["swap"].as_array().into_iter().flatten().map(|p| (p[0].as_str().unwrap().into(), p[1].as_str().unwrap().into())).filter(|p: &(String, String)| p.0 != p.1).collect()
}

fn auto(w: &World, v: &Value, seed: u64) -> Vec<Q> {
    let mut r = Rng::with_seed(seed ^ 0x5ea5c4);
    let swaps = swaps(v);
    let other = |s: &str| swaps.iter().fold(s.to_string(), |t, (a, b)| if t.contains(a.as_str()) { t.replace(a.as_str(), b) } else { t.replace(b.as_str(), a) });
    let here: Vec<String> = lib::rows(&w.db, "SELECT name FROM people WHERE n>0 ORDER BY id", vec![]).unwrap().iter().map(|x| x["name"].as_str().unwrap().to_string()).collect();
    let heard: Vec<usize> = (0..w.songs.len()).filter(|i| w.songs[*i].plays > 0).collect();
    let mut out = Vec::new();
    let mut take = |out: &mut Vec<Q>, ty: &str, n: usize, f: &mut dyn FnMut(&mut Rng, &str) -> Option<String>| {
        for (kind, _) in KINDS {
            let mut left = if kind == "track" { n * 2 } else { n };
            for _ in 0..n * 400 {
                if left == 0 { break }
                // 一半是聽過的歌
                let i = if r.bool() { heard[r.usize(..heard.len())] } else { r.usize(..w.songs.len()) };
                let s = &w.songs[i];
                let name = match kind { "track" => s.title.clone(), "album" => w.albums[s.album].0.clone(), _ => here[r.usize(..here.len())].clone() };
                if kind == "track" && s.kind != crate::world::Kind::Vocal { continue }
                let Some(q) = f(&mut r, &name) else { continue };
                if q == name && ty != "exact" { continue }
                let ids = if ty == "multi" && kind == "track" { w.songs.iter().enumerate().filter(|x| x.1.song == s.song).map(|x| x.0 as i64 + 1).collect() } else { vec![] };
                let q = if ty == "multi" {
                    // 歌名或專輯的一段，加上演出者
                    match kind { "track" => format!("{q} {}", s.artist.rsplit("CV. ").next().unwrap().trim_end_matches(')')), "album" => format!("{} {q}", w.albums[s.album].1.rsplit("CV. ").next().unwrap().trim_end_matches(')')), _ => q }
                } else { q };
                out.push(Q { q, kind, want: vec![name], ids, ty: ty.into() });
                left -= 1;
            }
        }
    };
    let len = |s: &str| bare(s).chars().count();
    take(&mut out, "exact", 25, &mut |_, s| Some(s.into()));
    take(&mut out, "partial", 25, &mut |r, s| { let c: Vec<char> = s.chars().collect(); (c.len() >= 7).then(|| { let n = r.usize(4..c.len()); let i = r.usize(..=c.len() - n); c[i..i + n].iter().collect() }) });
    take(&mut out, "kana", 25, &mut |_, s| Some(swap_kana(s)));
    take(&mut out, "kanji", 25, &mut |_, s| Some(other(s)));
    take(&mut out, "punct", 25, &mut |r, s| (len(s) >= 2).then(|| if r.bool() { bare(s) } else { s.replace(['・', '、', '☆', '〜', '×'], " ").replace('ー', "") }));
    take(&mut out, "typo", 40, &mut |r, s| (len(s) >= 4).then(|| typo(r, s)));
    take(&mut out, "multi", 25, &mut |_, s| (len(s) >= 3).then(|| s.split(['、', '〜', '・']).next().unwrap().to_string()));
    // 只打一個詞或姓：要最常聽的那個
    for word in list(v, "words") {
        let mut hit: Vec<usize> = (0..w.songs.len()).filter(|i| w.songs[*i].title.contains(&word)).collect();
        hit.sort_by_key(|i| std::cmp::Reverse(w.songs[*i].plays));
        let Some(second) = hit.iter().find(|i| w.songs[**i].song != w.songs[hit[0]].song) else { continue };
        if w.songs[hit[0]].plays >= 5 && w.songs[hit[0]].plays >= 2 * w.songs[*second].plays {
            out.push(Q { want: vec![w.songs[hit[0]].title.clone()], ids: vec![hit[0] as i64 + 1], q: word, kind: "track", ty: "popular".into() });
        }
    }
    let mut plays: std::collections::HashMap<&str, usize> = Default::default();
    w.songs.iter().for_each(|s| *plays.entry(s.artist.rsplit("CV. ").next().unwrap().trim_end_matches(')')).or_default() += s.plays);
    for f in list(v, "family") {
        let mut hit: Vec<(usize, &String)> = here.iter().filter(|n| n.starts_with(&f)).map(|n| (plays.get(n.as_str()).copied().unwrap_or(0), n)).collect();
        hit.sort_by_key(|h| std::cmp::Reverse(h.0));
        if hit.len() > 2 && hit[0].0 >= 10 && hit[0].0 >= 2 * hit[1].0 {
            out.push(Q { want: vec![hit[0].1.clone()], ids: vec![], q: f, kind: "person", ty: "popular".into() });
        }
    }
    // 看起來像真的、但音樂庫裡沒有的人名
    let keys: std::collections::HashSet<String> = here.iter().map(|n| plain(&swaps, n)).collect();
    let (family, given) = (list(v, "family"), list(v, "given"));
    while out.iter().filter(|q| q.ty == "none").count() < 60 {
        let q = format!("{}{}", family[r.usize(..family.len())], given[r.usize(..given.len())]);
        if !keys.contains(&plain(&swaps, &q)) {
            out.push(Q { q, kind: "person", want: vec![], ids: vec![], ty: "none".into() });
        }
    }
    out.retain(|q| !(q.ty == "multi" && q.kind == "person"));
    out
}

fn hand(w: &World, v: &Value) -> Vec<Q> {
    let first = w.songs.len() - v["plant"].as_array().map_or(0, Vec::len);
    v["queries"].as_array().into_iter().flatten().map(|x| {
        let (kind, ty) = (KINDS.iter().find(|k| x["kind"] == k.0).unwrap().0, x["type"].as_str().unwrap().to_string());
        let want = list(x, "want");
        let mut ids = vec![];
        if ty == "popular" && kind == "track" {
            ids.extend((first..w.songs.len()).filter(|i| want.contains(&w.songs[*i].title)).max_by_key(|i| w.songs[*i].plays).map(|i| i as i64 + 1));
        }
        Q { q: x["q"].as_str().unwrap().into(), kind, want, ids, ty }
    }).collect()
}

#[derive(Default)]
struct Sum {
    n: usize,
    top: [usize; 3],
    mrr: f64,
}

pub fn run(w: &World, v: &Value, seed: u64, verbose: bool) {
    let start = Instant::now();
    let x = rondo_core::search::Index::build(&w.db).unwrap();
    let find = |q: &str| x.find(&w.db, q).unwrap();
    println!("索引 {:.1} MB", x.bytes() as f64 / 1e6);
    let once = |q: &str| { let t = Instant::now(); find(q); t.elapsed().as_secs_f64() * 1000.0 };
    println!("剛開啟時連查三次「歌」：{:.0}、{:.0}、{:.0} ms", once("歌"), once("歌"), once("歌"));
    println!("第一次 {:.0} ms", start.elapsed().as_secs_f64() * 1000.0);
    let (mut times, mut slow, pairs) = (Vec::new(), Vec::new(), swaps(v));
    for (group, qs) in [("手寫", hand(w, v)), ("抽樣", auto(w, v, seed))] {
        let mut by: BTreeMap<String, Sum> = BTreeMap::new();
        let (mut false_hits, mut none, mut quiet) = (0, 0, 0);
        for q in &qs {
            // 使用者一個字一個字打，每次都要快；挑幾個長度量
            let t = Instant::now();
            let r = find(&q.q);
            times.push(t.elapsed().as_secs_f64() * 1000.0);
            slow.push((times[times.len() - 1], q.q.clone()));
            let half: String = q.q.chars().take(q.q.chars().count().div_ceil(2)).collect();
            let t = Instant::now();
            find(&half);
            times.push(t.elapsed().as_secs_f64() * 1000.0);
            let got = r[KINDS.iter().find(|k| k.0 == q.kind).unwrap().1].as_array().unwrap();
            if q.ty == "none" {
                none += 1;
                false_hits += got.len();
                quiet += got.is_empty() as usize;
                continue;
            }
            let right = |x: &Value| { let n = x[if q.kind == "person" { "name" } else { "title" }].as_str().unwrap(); q.want.iter().any(|w| w == n || plain(&pairs, w) == plain(&pairs, n)) && (q.ids.is_empty() || q.ids.contains(&x["id"].as_i64().unwrap())) };
            let at = got.iter().position(right);
            for k in [q.ty.clone(), "全部".into()] {
                let s = by.entry(k).or_default();
                s.n += 1;
                for (i, top) in [1, 5, 24].into_iter().enumerate() {
                    s.top[i] += at.is_some_and(|a| a < top) as usize;
                }
                s.mrr += at.map_or(0.0, |a| 1.0 / (a + 1) as f64);
            }
            if verbose && at.is_none_or(|a| a >= 5) {
                println!("  {} {} 「{}」要 {:?}，第 {:?}，得到 {:?}", q.ty, q.kind, q.q, q.want, at.map(|a| a + 1), got.iter().take(3).map(|x| x["title"].as_str().or(x["name"].as_str()).unwrap()).collect::<Vec<_>>());
            }
        }
        println!("{group}　　　題數　第1　前5　前24　MRR");
        for (k, s) in &by {
            let p = |x: usize| 100.0 * x as f64 / s.n as f64;
            println!("{k:8} {:5} {:5.1} {:5.1} {:5.1} {:6.3}", s.n, p(s.top[0]), p(s.top[1]), p(s.top[2]), s.mrr / s.n as f64);
        }
        if none > 0 {
            println!("沒有答案的 {none} 題：{quiet} 題正確留白，平均多列 {:.1} 筆", false_hits as f64 / none as f64);
        }
    }
    slow.sort_by(|a, b| b.0.total_cmp(&a.0));
    println!("最慢的：{}", slow.iter().take(5).map(|s| format!("{}（{:.0} ms）", s.1, s.0)).collect::<Vec<_>>().join("、"));
    times.sort_by(f64::total_cmp);
    let at = |p: f64| times[((times.len() - 1) as f64 * p) as usize];
    println!("查詢 {} 次：中位 {:.1} ms、95% {:.1} ms、最慢 {:.1} ms", times.len(), at(0.5), at(0.95), at(1.0));
}
