//! 播放體檢：播到網路播放機時發生過什麼，寫成看得懂的一句一句。
//!
//! 來源是 `far.rs` 的紀錄（種類寫在 `far::Event`），只有時間、第幾首、播到幾秒，本來就沒有歌名與位址。
//! 播放機只寫廠牌、型號與韌體，不寫使用者取的名字、序號。每一句都是固定的字加上數字，照介面的語言。
use crate::lang::Words;
use crate::player::far::Event;
use crate::report::local;
use crate::{health, library as lib, steady};
use regex::Regex;
use rusqlite::Connection;
use std::sync::LazyLock;

/// 最多列這麼多件，舊的不列；總結照全部的算。
const MOST: usize = 400;

/// 要寫進去的，除了資料庫裡的。
#[derive(Default)]
pub struct Facts {
    /// `far.log()`
    pub log: Vec<Event>,
    /// 在播放機上算過播放次數的時間
    pub played: Vec<f64>,
    /// 廠牌與型號、韌體
    pub model: Option<(String, Option<String>)>,
}

/// 播放機自己說的廠牌與型號，只留平常的字。
pub fn model(maker: &str, model: &str) -> String {
    let clean = |s: &str| s.chars().filter(|c| c.is_ascii_alphanumeric() || " -_.+".contains(*c)).take(40).collect::<String>().trim().to_string();
    let (maker, model) = (clean(maker), clean(model));
    if model.to_lowercase().contains(&maker.to_lowercase()) { model } else { format!("{maker} {model}").trim().into() }
}

/// 韌體的版本：只留數字與點。寫成別的樣子的當作不知道，不猜。
pub fn firmware(texts: &[&str]) -> Option<String> {
    static VERSION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|[^\d.])(\d{1,4}(?:\.\d{1,5}){1,2})(?:$|[^\d.])").expect("內建的規則"));
    texts.iter().find_map(|t| VERSION.captures(t).map(|c| c[1].to_string()))
}

fn clock(sec: f64) -> String {
    let s = sec.max(0.0) as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// 不到十秒的寫到小數一位。
fn secs(n: f64) -> String {
    if n < 9.95 { format!("{n:.1}").trim_end_matches(".0").into() } else { format!("{:.0}", n) }
}

/// 發生過的事，一件一句。斷線和接回來合成一句。
fn events(w: &Words, log: &[Event]) -> Vec<(f64, String)> {
    let mut out: Vec<(f64, String)> = Vec::new();
    for (i, e) in log.iter().enumerate() {
        let (nth, pos, n) = (&(e.nth + 1).to_string()[..], &clock(e.pos)[..], &format!("{:.0}", e.n)[..]);
        let text = match e.kind {
            "back" => continue,
            "lost" => match log[i + 1..].iter().find(|x| matches!(x.kind, "back" | "lost" | "on")).filter(|x| x.kind == "back") {
                Some(b) => w.say("第 {0} 首播到 {1}，播放機有 {2} 秒沒有回應，自己接回來了", &[nth, pos, &secs(b.n)]),
                None => w.say("第 {0} 首播到 {1}，播放機沒有回應，沒有接回來", &[nth, pos]),
            },
            "on" => w.say("連上播放機", &[]),
            // 記的時候已經換到下一首
            "kick" => w.say("播完一首停住，Rondo 自己接下第 {0} 首", &[nth]),
            "failed" => w.say("第 {0} 首播不了，跳過", &[nth]),
            "reject" => w.say("第 {0} 首播放機不收", &[nth]),
            "file" => w.say("第 {0} 首的檔案讀不到", &[nth]),
            "folder" => w.say("連不到音樂資料夾，停在第 {0} 首等它", &[nth]),
            "gaveup" => w.say("連續好幾首播不了，停下來", &[]),
            "timeout" => w.say("播放機太久沒有回答", &[]),
            "reboot" => w.say("播放機重新開過機", &[]),
            "resume" => w.say("從第 {0} 首的 {1} 自己接著播", &[nth, pos]),
            "taken" => w.say("播放清單被別的 App 換掉", &[]),
            "source" => w.say("播放機切到別的來源", &[]),
            "added" => w.say("別的 App 加了 {0} 首", &[n]),
            "removed" => w.say("別的 App 拿掉 {0} 首", &[n]),
            "moved" => w.say("別的 App 換到第 {0} 首", &[nth]),
            "paused" => w.say("別的 App 按了暫停", &[]),
            "resumed" => w.say("別的 App 按了繼續", &[]),
            "stopped" => w.say("第 {0} 首播到 {1}，在別的地方按了停止或待機", &[nth, pos]),
            "wake" => w.say("叫醒播放機", &[]),
            "rest" => w.say("睡眠定時到了，叫播放機待機", &[]),
            "odd" => w.say("播放機的回答看不懂", &[]),
            "base" => w.say("電腦的網路位址變了，換成新的", &[]),
            _ => continue,
        };
        out.push((e.at, text));
    }
    out
}

/// 最上面的一句。
fn summary(w: &Words, f: &Facts, now: f64, when: impl Fn(f64) -> String) -> String {
    let Some(first) = f.log.first().map(|e| e.at).into_iter().chain(f.played.first().copied()).reduce(f64::min) else {
        return w.say("這次開啟 Rondo 之後，還沒有播到播放機", &[]);
    };
    let count = |k: &[&str]| f.log.iter().filter(|e| k.contains(&e.kind)).count();
    // 播著的時候自己停下來的；別人按的不算
    let (stops, skips) = (count(&["kick", "folder", "gaveup", "reboot"]), count(&["failed"]));
    let open = f.log.iter().rev().find(|e| matches!(e.kind, "lost" | "back" | "on")).filter(|e| e.kind == "lost").map(|e| now - e.at);
    let quiet = f.log.iter().filter(|e| e.kind == "back").map(|e| e.n).chain(open).fold(0.0, f64::max);
    w.say("{0} 到 {1}：播了 {2} 首，停了 {3} 次，跳過 {4} 首，最久 {5} 秒沒有回應", &[&when(first), &when(now), &f.played.len().to_string(), &stops.to_string(), &skips.to_string(), &secs(quiet)])
}

fn device(w: &Words, f: &Facts) -> Option<String> {
    let (name, version) = f.model.as_ref().filter(|m| !m.0.is_empty())?;
    Some(version.as_ref().map_or_else(|| w.say("播放機：{0}", &[name]), |v| w.say("播放機：{0}，韌體 {1}", &[name, v])))
}

/// 整份內容。沒有歌名、路徑、位址與使用者取的名字。
pub fn write(db: &Connection, w: &Words, f: &Facts, now: f64) -> String {
    let mut out = vec![w.say("Rondo 播放體檢", &[]), local(db, now, "%Y-%m-%d %H:%M"), format!("Rondo {}", env!("CARGO_PKG_VERSION"))];
    out.extend(device(w, f));
    out.extend([String::new(), summary(w, f, now, |t| local(db, t, "%m-%d %H:%M"))]);
    let all = events(w, &f.log);
    if !all.is_empty() {
        out.push(String::new());
        out.extend(all[all.len().saturating_sub(MOST)..].iter().map(|(at, text)| format!("{}  {text}", local(db, *at, "%m-%d %H:%M:%S"))));
    }
    out.extend([String::new(), w.say("在電腦上播", &[])]);
    out.extend(health::recent(db).into_iter().map(|(days, hours, broke, back)| {
        w.say("最近 {0} 天：播放 {1} 小時，中斷 {2} 次，自己接回 {3} 次", &[&days.to_string(), &format!("{hours:.1}"), &broke.to_string(), &back.to_string()])
    }));
    let faults = steady::count();
    if faults > 0 {
        out.push(w.say("Rondo 的背景工作出錯 {0} 次", &[&faults.to_string()]));
    }
    out.join("\n") + "\n"
}

/// 問題報告裡的那一段：同樣的內容，不重複開頭。
pub fn lines(db: &Connection, f: &Facts, now: f64) -> Vec<String> {
    if f.log.is_empty() && f.played.is_empty() {
        return Vec::new();
    }
    let w = Words::default();
    let mut out = vec![summary(&w, f, now, |t| local(db, t, "%m-%d %H:%M"))];
    out.extend(device(&w, f));
    let all = events(&w, &f.log);
    out.extend(all[all.len().saturating_sub(MOST)..].iter().map(|(at, text)| format!("{} {text}", local(db, *at, "%Y-%m-%d %H:%M:%S"))));
    out
}

/// 給 `App` 用：從第一次用到現在算過幾首。
pub fn heard(list: &mut Vec<f64>) {
    if list.len() < 100_000 {
        list.push(lib::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(kind: &'static str, at: f64, nth: i64, pos: f64, n: f64) -> Event {
        Event { at, kind, nth, pos, n }
    }

    #[test]
    fn a_night_in_plain_words() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE kv(k TEXT PRIMARY KEY, v TEXT)").unwrap();
        let t = 1_798_000_000.0;
        let f = Facts {
            log: vec![at("on", t, 0, 0.0, 0.0), at("lost", t + 100.0, 2, 80.0, 0.0), at("timeout", t + 101.0, 2, 80.0, 0.0), at("back", t + 102.0, 2, 82.0, 2.04), at("kick", t + 300.0, 3, 240.0, 0.0),
                      at("failed", t + 400.0, 5, 0.0, 1.0), at("lost", t + 500.0, 7, 3700.0, 0.0), at("back", t + 512.0, 7, 3712.0, 12.4), at("以後才有的", t + 513.0, 7, 0.0, 0.0)],
            played: vec![t + 60.0, t + 200.0, t + 450.0],
            model: Some((model("LUMIN", "LUMIN U2"), firmware(&["Digital Transport", "Firmware 17.0.34 (S/N 123456)"]))),
        };
        let text = write(&db, &Words::default(), &f, t + 600.0);
        println!("{text}");
        for x in ["：播了 3 首，停了 1 次，跳過 1 首，最久 12 秒沒有回應\n", "第 3 首播到 1:20，播放機有 2 秒沒有回應，自己接回來了", "播完一首停住，Rondo 自己接下第 4 首", "第 6 首播不了，跳過", "第 8 首播到 1:01:40，播放機有 12 秒沒有回應，自己接回來了",
                  "播放機：LUMIN U2，韌體 17.0.34\n", concat!("Rondo ", env!("CARGO_PKG_VERSION")), "最近 7 天"] {
            assert!(text.contains(x), "{x}\n{text}");
        }
        assert!(!text.contains("123456") && !text.contains("以後才有的"));
        // 到現在還沒接回來的也算
        let f = Facts { log: vec![at("lost", t, 0, 5.0, 0.0)], ..Default::default() };
        assert!(write(&db, &Words::default(), &f, t + 90.0).contains("播了 0 首，停了 0 次，跳過 0 首，最久 90 秒沒有回應"));
        assert!(write(&db, &Words::default(), &Facts::default(), t).contains("還沒有播到播放機") && lines(&db, &Facts::default(), t).is_empty());
    }

    /// 每一種紀錄都有一句，每種語言都翻得到。
    #[test]
    fn every_kind_has_words() {
        let doc = include_str!("far.rs").split("/// 體檢紀錄的一筆").nth(1).unwrap().split("pub nth").next().unwrap().to_string();
        let kinds: Vec<String> = Regex::new(r"`([a-z]+)`").unwrap().captures_iter(&doc).map(|c| c[1].to_string()).filter(|k| !matches!(&k[..], "n" | "back")).collect();
        assert!(kinds.len() > 18, "{kinds:?}");
        for k in kinds {
            let e = at(k.leak(), 0.0, 0, 0.0, 1.0);
            let plain = events(&Words::default(), std::slice::from_ref(&e));
            assert_eq!(plain.len(), 1, "{} 沒有寫法", e.kind);
            for lang in ["zh-Hans", "ja", "en"] {
                let said = &events(&Words::load(lang), std::slice::from_ref(&e))[0].1;
                assert!(!said.contains('{') && (lang == "zh-Hans" || *said != plain[0].1), "{lang} {said}");
            }
        }
    }

    #[test]
    fn only_a_plain_model_and_version() {
        assert_eq!((model("Pixel Magic", "LUMIN U2 <b>客廳</b>"), model("", "U2")), ("Pixel Magic LUMIN U2 bb".into(), "U2".into()));
        for (text, want) in [("17.0", Some("17.0")), ("v8.0.16b", Some("8.0.16")), ("192.168.1.20", None), ("SN 20231234", None), ("", None)] {
            assert_eq!(firmware(&[text]).as_deref(), want, "{text}");
        }
    }
}
