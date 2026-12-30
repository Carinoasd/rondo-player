//! 每日推薦：藏起一部分聽過的歌，看推薦找不找得回來；連看四週，量每天換掉多少。
use crate::radio::Facts;
use crate::world::{Kind, World};
use fastrand::Rng;
use rondo_core::radio::{self, Index, Profile, Seed, Taste};
use rondo_core::{browse, daily, library as lib};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::time::Instant;

const DAYS: usize = 28;

fn report(w: &World, f: &Facts, name: &str, days: &[Vec<(i64, Value)>], hidden: &HashSet<usize>, last: &HashMap<i64, f64>) {
    let song = |i: &i64| &w.songs[*i as usize - 1];
    let all: Vec<&(i64, Value)> = days.iter().flatten().collect();
    let share = |f: &dyn Fn(&(i64, Value)) -> bool| 100.0 * all.iter().filter(|x| f(x)).count() as f64 / all.len().max(1) as f64;
    let mean = |f: &dyn Fn(&daily::Batch) -> f64| days.iter().map(f).sum::<f64>() / days.len() as f64;
    let most = |l: Vec<Option<String>>| { let mut n: HashMap<String, usize> = HashMap::new(); l.iter().flatten().for_each(|x| *n.entry(x.clone()).or_default() += 1); 100.0 * n.values().copied().max().unwrap_or(0) as f64 / l.len().max(1) as f64 };
    let again = |back: usize| (back..days.len()).map(|d| { let old: HashSet<i64> = days[d - back..d].iter().flatten().map(|x| x.0).collect(); 100.0 * days[d].iter().filter(|x| old.contains(&x.0)).count() as f64 / days[d].len().max(1) as f64 }).sum::<f64>() / (days.len() - back) as f64;
    let mut liked: Vec<usize> = (0..w.taste.len()).collect();
    liked.sort_by(|a, b| w.taste[*b].total_cmp(&w.taste[*a]));
    println!("{name}：每天 {:.0} 首", mean(&|d| d.len() as f64));
    println!("  喜歡的四個圈子 {:.1}%、藏起來的 {:.2}%、說得出人或作品 {:.1}%、非歌曲 {:.1}%", share(&|x| liked[..4].contains(&song(&x.0).scene)), share(&|x| hidden.contains(&song(&x.0).song)), share(&|x| !x.1.is_null()), share(&|x| song(&x.0).kind != Kind::Vocal));
    println!("  和昨天相同 {:.1}%、一週內出現過 {:.1}%、四週共 {} 首", again(1), again(7), all.iter().map(|x| x.0).collect::<HashSet<_>>().len());
    println!("  一天之中：不同的人 {:.1}、最多的人 {:.1}%、最多的理由 {:.1}%、最多的圈子 {:.1}%、圈子數 {:.1}", mean(&|d| d.iter().filter_map(|x| f.lead.get(&x.0)).collect::<HashSet<_>>().len() as f64), mean(&|d| most(d.iter().map(|x| f.lead.get(&x.0).map(|p| p.to_string())).collect())), mean(&|d| most(d.iter().map(|x| Some(x.1.to_string())).collect())), mean(&|d| most(d.iter().map(|x| Some(song(&x.0).scene.to_string())).collect())), mean(&|d| d.iter().map(|x| song(&x.0).scene).collect::<HashSet<_>>().len() as f64));
    println!("  聽過的次數平均 {:.1}、上次聽是 {:.0} 天前", all.iter().map(|x| song(&x.0).plays as f64).sum::<f64>() / all.len().max(1) as f64, all.iter().filter_map(|x| last.get(&x.0)).map(|at| (w.now - at) / 86400.0).sum::<f64>() / all.iter().filter(|x| last.contains_key(&x.0)).count().max(1) as f64);
}

pub fn run(w: &World, seed: u64) {
    let mut r = Rng::with_seed(seed ^ 0xda11);
    let heard: HashSet<usize> = w.songs.iter().filter(|s| s.plays > 0).map(|s| s.song).collect();
    let mut heard: Vec<usize> = heard.into_iter().collect();
    heard.sort_unstable();
    r.shuffle(&mut heard);
    let hidden: HashSet<usize> = heard[..heard.len() / 4].iter().copied().collect();
    let ids: Vec<i64> = (0..w.songs.len()).filter(|i| hidden.contains(&w.songs[*i].song)).map(|i| i as i64 + 1).collect();
    for t in ["plays", "likes"] {
        w.db.execute(&format!("DELETE FROM {t} WHERE path IN (SELECT path FROM tracks WHERE id IN ({}))", ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",")), []).unwrap();
    }
    let x = Index::build(&w.db, &browse::facets(&w.db).unwrap()).unwrap();
    let f = Facts::new(w);
    let last: HashMap<i64, f64> = lib::rows(&w.db, "SELECT t.id,MAX(k.at) at,COUNT(*) n FROM plays k JOIN tracks t ON t.path=k.path GROUP BY t.id", vec![]).unwrap().iter().map(|r| (r["id"].as_i64().unwrap(), r["at"].as_f64().unwrap())).collect();
    let vocal: Vec<i64> = (0..w.songs.len()).filter(|i| w.songs[*i].kind == Kind::Vocal).map(|i| i as i64 + 1).filter(|i| !last.contains_key(i)).collect();
    println!("沒聽過的歌裡，藏起來的佔 {:.2}%", 100.0 * vocal.iter().filter(|i| hidden.contains(&w.songs[**i as usize - 1].song)).count() as f64 / vocal.len() as f64);

    let random: Vec<_> = (0..DAYS).map(|d| { let mut r = Rng::with_seed(d as u64); (0..daily::N).map(|_| (vocal[r.usize(..vocal.len())], Value::Null)).collect() }).collect();
    report(w, &f, "隨機", &random, &hidden, &last);

    // 每天抽八首聽過的歌當出發點，各取三首
    let taste = Taste::load(&w.db).unwrap();
    let mut from: Vec<i64> = last.keys().copied().collect();
    from.sort_unstable();
    let several: Vec<_> = (0..DAYS).map(|d| {
        let mut r = Rng::with_seed(d as u64);
        let mut out: Vec<(i64, Value)> = Vec::new();
        for _ in 0..8 {
            let p = Profile::new(&w.db, &x, Seed::Track(from[r.usize(..from.len())])).unwrap();
            let gone: Vec<i64> = from.iter().copied().chain(out.iter().map(|x| x.0)).collect();
            let got = radio::pick(&x, &p, &taste, &[], &gone, 3, &mut r);
            out.extend(radio::explain(&w.db, &x, &p, &got).unwrap());
        }
        out
    }).collect();
    report(w, &f, "抽八首聽過的歌各取三首", &several, &hidden, &last);

    let (mut new, mut old, mut slow) = (Vec::new(), Vec::new(), Vec::new());
    for d in 0..DAYS {
        let t = Instant::now();
        let (a, b) = daily::today(&w.db, &x, (w.now / 86400.0).floor() * 86400.0 + d as f64 * 86400.0).unwrap();
        slow.push(t.elapsed().as_secs_f64() * 1000.0);
        new.push(a);
        old.push(b);
    }
    report(w, &f, "照全部紀錄的份量", &new, &hidden, &last);
    slow.sort_by(f64::total_cmp);
    println!("  中位 {:.0} ms、最慢 {:.0} ms", slow[DAYS / 2], slow[DAYS - 1]);

    let by = |sql: &str| -> Vec<Vec<(i64, Value)>> { let l = lib::ids(&w.db, sql, vec![]).unwrap(); (0..DAYS).map(|_| l.iter().map(|i| (*i, Value::Null)).collect()).collect() };
    report(w, &f, "很久沒聽：只照次數", &by("SELECT t.id FROM plays k JOIN tracks t ON t.path=k.path GROUP BY t.id HAVING MAX(k.at)<strftime('%s','now')-180*86400 ORDER BY COUNT(*) DESC,t.id LIMIT 24"), &hidden, &last);
    report(w, &f, "很久沒聽", &old, &hidden, &last);
}
