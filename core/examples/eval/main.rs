//! 演算法評測。用法：cargo run --release -p rondo-core --example eval -- <search|radio|feedback|daily|same|sound|save 檔案> [--final]
//!
//! `eval/dev.json` 是平常用的；`eval/final.json` 用詞、題目都不同，只在最後檢查時跑，不要照它調整。
use serde_json::Value;

mod daily;
mod radio;
mod same;
mod search;
mod sound;
mod world;

/// 平常用的資料與保留的資料，用詞、題目、亂數都不同。
pub fn data(last: bool) -> (Value, u64) {
    let name = if last { "final.json" } else { "dev.json" };
    let text = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("eval").join(name)).unwrap();
    (serde_json::from_str(&text).unwrap(), if last { 977 } else { 1 })
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let last = args.iter().any(|a| a == "--final");
    let (v, seed) = data(last);
    if args.first().is_some_and(|a| a == "sound") {
        return sound::run(seed);
    }
    let w = world::make(&v, seed, world::TRACKS);
    println!("{} 首、{} 張專輯、{} 人、播放 {} 次", w.songs.len(), w.albums.len(), w.singers.len(), w.songs.iter().map(|s| s.plays).sum::<usize>());
    match args.first().map(String::as_str) {
        Some("search") => search::run(&w, &v, seed, args.iter().any(|a| a == "-v")),
        Some("radio") => radio::run(&w, seed),
        Some("feedback") => radio::feedback(&w, seed),
        Some("same") => same::run(&w, seed, args.iter().any(|a| a == "-v")),
        Some("daily") => daily::run(&w, seed),
        // 存成檔案，給實際的程式開來看
        Some("save") => { w.db.execute("VACUUM INTO ?", [args.get(1).expect("要存到哪裡")]).unwrap(); }
        _ => panic!("search、radio、feedback、daily、same、sound 或 save"),
    }
}
