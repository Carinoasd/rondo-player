//! 用縮小的模擬音樂庫守住搜尋的命中率；完整的評測見 `examples/eval`。
#[path = "../examples/eval/world.rs"]
#[allow(dead_code)]
mod world;

use rondo_core::search::Index;
use serde_json::Value;

#[test]
fn finds_what_people_type() {
    let v: Value = serde_json::from_str(include_str!("../eval/dev.json")).unwrap();
    let w = world::make(&v, 1, 4000);
    let x = Index::build(&w.db).unwrap();
    let (mut miss, mut n) = (Vec::new(), 0);
    for q in v["queries"].as_array().unwrap() {
        let kind = q["kind"].as_str().unwrap();
        let (table, field) = match kind { "track" => ("tracks", "title"), "album" => ("albums", "title"), _ => ("people", "name") };
        let r = x.find(&w.db, q["q"].as_str().unwrap()).unwrap();
        let got: Vec<&str> = r[table].as_array().unwrap().iter().take(5).map(|x| x[field].as_str().unwrap()).collect();
        let want = world::list(q, "want");
        n += 1;
        if if want.is_empty() { !got.is_empty() } else { !want.iter().any(|w| got.contains(&w.as_str())) } {
            miss.push(format!("{} {}：{got:?}", q["type"], q["q"]));
        }
    }
    assert!(miss.len() * 25 <= n, "{} / {n}\n{}", miss.len(), miss.join("\n"));
    // 剛聽過的馬上往前：同名的歌聽多了排第一
    let r = x.find(&w.db, "恋花火").unwrap();
    let last = r["tracks"].as_array().unwrap().last().unwrap()["id"].as_i64().unwrap();
    (0..200).for_each(|_| x.played(last));
    assert_eq!(x.find(&w.db, "恋花火").unwrap()["tracks"][0]["id"], last);
}
