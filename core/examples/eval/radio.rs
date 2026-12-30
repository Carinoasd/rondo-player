//! 電台：從固定的出發點連放六十首，量相不相關、理由的分布、重複與多樣性。
use crate::world::{Kind, World};
use fastrand::Rng;
use rondo_core::ext::view;
use rondo_core::radio::{self, Index, Profile, Seed, Taste};
use rondo_core::{browse, library as lib};
use std::collections::{HashMap, HashSet};
use std::time::Instant;

pub const LONG: usize = 60;

/// 每首歌的演出者、作曲者、作品。
pub struct Facts {
    pub lead: HashMap<i64, i64>,
    composer: HashMap<i64, i64>,
    work: HashMap<i64, String>,
}

impl Facts {
    pub fn new(w: &World) -> Self {
        let one = |role: &str| {
            let mut m = HashMap::new();
            for r in lib::rows(&w.db, &format!("SELECT track_id t,person_id p FROM credits WHERE role='{role}' ORDER BY track_id,pos"), vec![]).unwrap() {
                m.entry(r["t"].as_i64().unwrap()).or_insert(r["p"].as_i64().unwrap());
            }
            m
        };
        let albums: HashMap<i64, String> = view::works(&w.db).unwrap().into_iter().map(|x| (x.2, x.0)).collect();
        let work = lib::rows(&w.db, "SELECT id,album_id a FROM tracks", vec![]).unwrap().iter().filter_map(|r| Some((r["id"].as_i64()?, albums.get(&r["a"].as_i64()?)?.clone()))).collect();
        Self { lead: one("artist"), composer: one("composer"), work }
    }
}

fn seeds(w: &World, seed: u64) -> Vec<(&'static str, Seed, usize)> {
    let mut r = Rng::with_seed(seed ^ 0x7ad10);
    let vocal: Vec<usize> = (0..w.songs.len()).filter(|i| w.songs[*i].kind == Kind::Vocal).collect();
    let heard: Vec<usize> = vocal.iter().copied().filter(|i| w.songs[*i].plays > 3).collect();
    let mut out = Vec::new();
    for i in 0..48 {
        let t = if i % 2 == 0 { heard[r.usize(..heard.len())] } else { vocal[r.usize(..vocal.len())] };
        let one = |sql: &str| lib::ids(&w.db, sql, vec![(t as i64 + 1).into()]).unwrap()[0];
        out.push(match i % 4 {
            0 | 1 => ("歌曲", Seed::Track(t as i64 + 1), w.songs[t].scene),
            2 => ("專輯", Seed::Album(one("SELECT album_id FROM tracks WHERE id=?")), w.songs[t].scene),
            _ => ("人物", Seed::Person(one("SELECT person_id FROM credits WHERE track_id=? AND role='artist' ORDER BY pos")), w.songs[t].scene),
        });
    }
    out
}

#[derive(Default)]
struct Sum(Vec<(&'static str, f64)>, usize);

impl Sum {
    fn add(&mut self, row: &[(&'static str, f64)]) {
        self.1 += 1;
        for (i, (k, v)) in row.iter().enumerate() {
            match self.0.get_mut(i) {
                Some(x) => x.1 += v,
                None => self.0.push((k, *v)),
            }
        }
    }
}

pub fn run(w: &World, seed: u64) {
    let t = Instant::now();
    let facets = browse::facets(&w.db).unwrap();
    let x = Index::build(&w.db, &facets).unwrap();
    println!("建立索引 {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
    let (f, taste) = (Facts::new(w), Taste::load(&w.db).unwrap());
    let mut by: Vec<(&str, Sum)> = ["歌曲", "專輯", "人物", "全部"].map(|k| (k, Sum::default())).into();
    let mut slow = Vec::new();
    for (n, (kind, from, scene)) in seeds(w, seed).into_iter().enumerate() {
        let mut rng = Rng::with_seed(n as u64);
        let mut queue: Vec<i64> = if let Seed::Track(i) = from { vec![i] } else { vec![] };
        let (first, mut why) = (queue.len(), HashMap::new());
        while queue.len() < LONG + first {
            // 和程式一樣，每次都重新載入，一次補八首
            let t = Instant::now();
            let p = Profile::new(&w.db, &x, from).unwrap();
            let got = radio::pick(&x, &p, &taste, &queue, &[], 8, &mut rng);
            let said = radio::explain(&w.db, &x, &p, &got).unwrap();
            slow.push(t.elapsed().as_secs_f64() * 1000.0);
            if got.is_empty() { break }
            queue.extend(got.iter().map(|g| g.0));
            why.extend(said);
        }
        let q = &queue[first..];
        let song = |i: &i64| &w.songs[*i as usize - 1];
        let share = |f: &dyn Fn(&i64) -> bool| 100.0 * q.iter().filter(|i| f(i)).count() as f64 / q.len() as f64;
        let said = |i: &i64| why.get(i).and_then(|v| v["k"].as_str()).unwrap_or("");
        // 前面 n 首裡已經有同一個值的比例
        fn again<T: PartialEq>(l: &[Option<T>], n: usize) -> f64 {
            100.0 * (0..l.len()).filter(|i| l[*i].is_some() && l[i.saturating_sub(n)..*i].contains(&l[*i])).count() as f64 / l.len() as f64
        }
        fn most<T: Eq + std::hash::Hash>(l: &[Option<T>]) -> f64 {
            let mut n: HashMap<&T, usize> = HashMap::new();
            l.iter().flatten().for_each(|x| *n.entry(x).or_default() += 1);
            100.0 * n.values().copied().max().unwrap_or(0) as f64 / l.len() as f64
        }
        let leads: Vec<_> = q.iter().map(|i| f.lead.get(i)).collect();
        let works: Vec<_> = q.iter().map(|i| f.work.get(i)).collect();
        let composers: Vec<_> = q.iter().map(|i| f.composer.get(i)).collect();
        let reasons: Vec<_> = q.iter().map(|i| why.get(i).filter(|v| !v.is_null()).map(|v| (v["k"].to_string(), v["id"].to_string(), v["name"].to_string()))).collect();
        let row = [
            ("同圈子", share(&|i| song(i).scene == scene)),
            ("前十同圈", 10.0 * q[..10].iter().filter(|i| song(i).scene == scene).count() as f64),
            ("直接關聯", share(&|i| !matches!(said(i), "" | "year" | "genre" | "with" | "near"))),
            ("隔一層", share(&|i| matches!(said(i), "with" | "near"))),
            ("無關聯", share(&|i| matches!(said(i), "" | "year" | "genre"))),
            ("五首內同人", again(&leads, 5)),
            ("五首內同作品", again(&works, 5)),
            ("五首內同作曲", again(&composers, 5)),
            ("五首內同理由", again(&reasons, 5)),
            ("最多的人", most(&leads)),
            ("最多的理由", most(&reasons)),
            ("不同的人", leads.iter().flatten().collect::<HashSet<_>>().len() as f64),
            ("重複的歌", (q.len() - q.iter().map(|i| song(i).song).collect::<HashSet<_>>().len()) as f64),
            ("非歌曲", share(&|i| song(i).kind != Kind::Vocal)),
        ];
        by.iter_mut().filter(|b| b.0 == kind || b.0 == "全部").for_each(|b| b.1.add(&row));
    }
    print!("　　　　　　　");
    by.iter().for_each(|b| print!("{:>6}", b.0));
    println!();
    for i in 0..by[0].1 .0.len() {
        print!("{}{}", by[0].1 .0[i].0, "　".repeat(7 - by[0].1 .0[i].0.chars().count()));
        by.iter().for_each(|b| print!("{:8.1}", b.1 .0[i].1 / b.1 .1 as f64));
        println!();
    }
    slow.sort_by(f64::total_cmp);
    println!("補一次歌：中位 {:.0} ms、最慢 {:.0} ms", slow[slow.len() / 2], slow[slow.len() - 1]);
}

/// 使用者按「少播這首」「多播這類」之後，接下來四十首有沒有跟著變；其他電台不該跟著走樣。
pub fn feedback(w: &World, seed: u64) {
    let x = Index::build(&w.db, &browse::facets(&w.db).unwrap()).unwrap();
    let f = Facts::new(w);
    let song = |i: &i64| &w.songs[*i as usize - 1];
    let play = |from: Seed, queue: &[i64], n: u64| -> Vec<i64> {
        let mut rng = Rng::with_seed(n);
        let (mut q, taste) = (queue.to_vec(), Taste::load(&w.db).unwrap());
        while q.len() < queue.len() + 40 {
            let p = Profile::steered(&w.db, &x, from, &q).unwrap();
            q.extend(radio::pick(&x, &p, &taste, &q, &[], 8, &mut rng).iter().map(|g| g.0));
        }
        q.split_off(queue.len())
    };
    let share = |q: &[i64], f: &dyn Fn(&i64) -> bool| 100.0 * q.iter().filter(|i| f(i)).count() as f64 / q.len() as f64;
    let (mut more, mut less) = ([0.0; 6], [0.0; 6]);
    let (mut a, mut b) = (0.0, 0.0);
    let all = seeds(w, seed ^ 99);
    for (n, (_, from, scene)) in all.iter().enumerate().filter(|x| x.0 % 2 == 0) {
        let n = n as u64;
        let first = play(*from, &[], n);
        let plain = play(*from, &first, n + 1);
        let other = &all[(n as usize + 1) % all.len()];
        let away = play(other.1, &[], n + 2);
        // 多播：前面出現過、不是出發點圈子的一首；沒有就挑最後一首
        let hit = *first.iter().rev().find(|i| song(i).scene != *scene).unwrap_or(&first[39]);
        let (target, lead) = (song(&hit).scene, f.lead.get(&hit));
        let near = |i: &i64| f.lead.get(i) == lead || f.composer.get(i) == f.composer.get(&hit);
        lib::rate(&w.db, hit, 1).unwrap();
        let q = play(*from, &first, n + 1);
        let o = play(other.1, &[], n + 2);
        for (i, v) in [share(&plain, &near), share(&q, &near), share(&plain, &|i| song(i).scene == target), share(&q, &|i| song(i).scene == target), share(&away, &|i| song(i).scene == other.2), share(&o, &|i| song(i).scene == other.2)].into_iter().enumerate() {
            more[i] += v;
        }
        a += 1.0;
        lib::rate(&w.db, hit, 0).unwrap();
        assert_eq!(play(*from, &first, n + 1), plain, "取消後要和原本一樣");
        // 少播：出現最多次的人，按掉他的兩首
        let mut times: HashMap<i64, Vec<i64>> = HashMap::new();
        first.iter().for_each(|i| if let Some(l) = f.lead.get(i) { times.entry(*l).or_default().push(*i) });
        let Some((who, songs)) = times.into_iter().filter(|t| t.1.len() >= 2).max_by_key(|t| (t.1.len(), t.0)) else { continue };
        songs[..2].iter().for_each(|i| lib::rate(&w.db, *i, -1).unwrap());
        // 重新開同一個電台
        let (again, q) = (play(*from, &[], n), play(*from, &[], n + 1));
        let gone = again.iter().chain(&q).filter(|i| songs[..2].iter().any(|s| song(s).song == song(i).song)).count() as f64;
        for (i, v) in [share(&first, &|i| f.lead.get(i) == Some(&who)), share(&q, &|i| f.lead.get(i) == Some(&who)), gone, share(&first, &|i| song(i).scene == *scene), share(&q, &|i| song(i).scene == *scene), 0.0].into_iter().enumerate() {
            less[i] += v;
        }
        b += 1.0;
        songs[..2].iter().for_each(|i| lib::rate(&w.db, *i, 0).unwrap());
    }
    let m = more.map(|v| v / a);
    let l = less.map(|v| v / b);
    println!("多播這類：同一個人或作曲者 {:.1} → {:.1}，那個圈子 {:.1} → {:.1}，別的電台的同圈子 {:.1} → {:.1}", m[0], m[1], m[2], m[3], m[4], m[5]);
    println!("少播兩首：那兩首再出現 {} 次，同一個人 {:.1} → {:.1}，同圈子 {:.1} → {:.1}", less[2], l[0], l[1], l[3], l[4]);
}
