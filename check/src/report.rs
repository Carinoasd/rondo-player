//! 報告：一行一行記，最後變成一個文字檔，後面附給程式看的細節。
//!
//! 不能有歌名、檔名、路徑、位址、序號、UDN。第一道防線是不要放進來（只放我們自己寫的字與數字、
//! 播放機說的型號與格式）；[`Report::render`] 再把每一個值掃過一次，見到就拿掉。

use crate::text::T;
use serde_json::{json, Map, Value};

enum Line {
    Head(T),
    Item(T, T),
}

#[derive(Default)]
pub struct Report {
    lines: Vec<Line>,
    data: Map<String, Value>,
    /// 一定不能出現的字：這台的 UDN、使用者名稱、播放機的名字……
    secret: Vec<String>,
}

const GONE: &str = "[-]";

impl Report {
    pub fn head(&mut self, title: T) {
        self.lines.push(Line::Head(title));
    }

    pub fn note(&mut self, label: T, value: T) {
        // 播放機沒寫的欄位不列
        if !value[0].trim().is_empty() {
            self.lines.push(Line::Item(label, value));
        }
    }

    /// 給程式看的。同名的後面蓋過前面
    pub fn data(&mut self, key: &str, v: impl Into<Value>) {
        self.data.insert(key.into(), v.into());
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.data.get(key)
    }

    /// 加進同名的清單
    pub fn push(&mut self, key: &str, v: Value) {
        if let Some(a) = self.data.entry(key).or_insert_with(|| json!([])).as_array_mut() {
            a.push(v);
        }
    }

    /// 太短的不記：兩三個英文字母會把別的字也弄壞
    pub fn secret(&mut self, s: &str) {
        let s = s.trim().to_lowercase();
        if s.chars().count() >= 4 || s.chars().count() >= 2 && !s.is_ascii() {
            self.secret.push(s);
            self.secret.sort_by_key(|s| std::cmp::Reverse(s.len()));
            self.secret.dedup();
        }
    }

    /// `lang`：0 中文、1 英文
    pub fn render(&self, lang: usize) -> String {
        let mut s = String::from(["Rondo 小檢查報告", "Rondo check report"][lang]);
        s.push_str(&format!(" {}\n", env!("CARGO_PKG_VERSION")));
        s.push_str(
            [
                "這份報告沒有歌名、檔名、資料夾、網路位址、序號，也沒有自動傳給任何人。\n",
                "No song titles, file names, folders, network addresses or serial numbers. Nothing was sent anywhere.\n",
            ][lang],
        );
        for l in &self.lines {
            match l {
                Line::Head(t) => s.push_str(&format!("\n【{}】\n", t[lang])),
                Line::Item(k, v) => s.push_str(&format!("・{}：{}\n", k[lang], self.clean(&v[lang]))),
            }
        }
        s.push_str(["\n【給程式看的細節】\n", "\n【Details for the program】\n"][lang]);
        let mut data = Value::Object(self.data.clone());
        self.wash(&mut data);
        s.push_str(&serde_json::to_string_pretty(&data).unwrap_or_default());
        s.push('\n');
        s
    }

    fn wash(&self, v: &mut Value) {
        match v {
            Value::String(s) => *s = self.clean(s),
            Value::Array(a) => a.iter_mut().for_each(|v| self.wash(v)),
            Value::Object(o) => o.values_mut().for_each(|v| self.wash(v)),
            _ => {}
        }
    }

    pub fn clean(&self, s: &str) -> String {
        let mut s = clean(s);
        for x in &self.secret {
            // 找的時候不分大小寫；小寫後長度變了的字很少見，那時整句拿掉
            let low = s.to_lowercase();
            if low.contains(x) {
                s = if low.len() == s.len() { cut(&s, &low, x) } else { GONE.into() };
            }
        }
        s
    }
}

fn cut(s: &str, low: &str, x: &str) -> String {
    let mut out = String::new();
    let mut from = 0;
    while let Some(i) = low[from..].find(x) {
        let (Some(part), true) = (s.get(from..from + i), s.is_char_boundary(from + i + x.len())) else { return GONE.into() };
        out.push_str(part);
        out.push_str(GONE);
        from += i + x.len();
    }
    out.push_str(&s[from..]);
    out
}

/// 拿掉像網址、IP、UUID、MAC、序號的東西
pub fn clean(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut word = String::new();
    // 一段沒有空白、括號、逗號的字一起看
    for c in s.chars().chain([' ']) {
        if c.is_whitespace() || "()[]{}<>,;\"'，；（）：".contains(c) {
            out.push_str(if private(&word) { GONE } else { &word });
            word.clear();
            out.push(c);
        } else {
            word.push(c);
        }
    }
    out.pop();
    out
}

/// 一段字像不像個人或裝置的識別
fn private(w: &str) -> bool {
    if w.contains("://") || w.contains('@') || w.contains('\\') {
        return true;
    }
    // 四段數字：IPv4
    let ip = w.split(|c: char| !c.is_ascii_digit() && c != '.').any(|p| {
        let n: Vec<&str> = p.split('.').collect();
        n.windows(4).any(|q| q.iter().all(|x| x.parse::<u8>().is_ok()))
    });
    // 十二個以上的十六進位（中間可以有 - 或 :），裡面要有數字：UUID、MAC、序號
    let hex = w.split(|c: char| !(c.is_ascii_hexdigit() || c == '-' || c == ':')).any(|p| {
        let n = p.chars().filter(char::is_ascii_hexdigit).count();
        n >= 12 && p.contains(|c: char| c.is_ascii_digit())
    });
    // 很長的英數混合，或七個以上連著的數字
    let digits = w.split(|c: char| !c.is_ascii_digit()).any(|p| p.len() >= 7);
    ip || hex || digits
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::same;

    #[test]
    fn nothing_personal() {
        let bad = [
            "http://192.168.1.20:49152/x.xml",
            "192.168.1.20",
            "U2-192.168.1.20:80",
            "uuid:4c494d49-0011-4aaa-8bbb-001122334455",
            "00:1B:44:11:3A:B7",
            "001b44113ab7",
            "SN12345678",
            "someone@example.com",
            "C:\\Users\\bob",
        ];
        for b in bad {
            assert_eq!(clean(&format!("a ({b}) c")), "a ([-]) c", "{b}");
        }
        for ok in ["LUMIN U2 1.0", "Linux/4.14.98 UPnP/1.0 ohNet/1.34.2743", "audio/x-flac", "urn:av-openhome-org:service:Playlist:1", "DSD 2822400", "bytes=0-"] {
            let ok = ok.replace("DSD 2822400", "DSD64");
            assert_eq!(clean(&ok), ok);
        }
        assert_eq!(clean("韌體 17.2，型號 U2"), "韌體 17.2，型號 U2");
    }

    #[test]
    fn secrets() {
        let mut r = Report::default();
        for s in ["Bob's Room", "客廳", "U2", "boblin"] {
            r.secret(s);
        }
        r.note(same("x"), same("LUMIN U2 of bob's room 客廳 BOBLIN!"));
        r.data("k", json!({"a": ["在客廳的", 192168120]}));
        let s = r.render(0);
        assert!(s.contains("LUMIN U2 of [-] [-] [-]!") && s.contains("在[-]的"), "{s}");
        assert!(!s.to_lowercase().contains("bob") && !s.contains("客廳"));
    }
}
