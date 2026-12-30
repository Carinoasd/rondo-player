//! 網頁以外的字（系統匣、選檔案的視窗、開不起來時的訊息）也跟著介面的語言。翻譯和網頁用同一份：`web/lang-*.js` 的第二段。
//!
//! 後端說的話、紀錄檔、問題報告一律寫繁體中文，要給人看時才換：網頁用 `T.said`，這裡用 `said`，規則相同。
use regex::Regex;
use std::collections::HashMap;
use std::path::Path;
use std::sync::LazyLock;

/// 選的語言另外放在一個小檔案，不放資料庫：資料庫打不開時的說明，也要用對的語言。
const FILE: &str = "lang";
pub const BASE: &str = "zh-Hant";

fn source(lang: &str) -> Option<&'static str> {
    Some(match lang {
        "zh-Hans" => include_str!("../../web/lang-zh-Hans.js"),
        "ja" => include_str!("../../web/lang-ja.js"),
        "en" => include_str!("../../web/lang-en.js"),
        _ => return None,
    })
}

/// 上次選的語言；沒選過、讀不到都是繁體中文。
pub fn read(data: &Path) -> String {
    std::fs::read_to_string(data.join(FILE)).ok().filter(|l| source(l).is_some()).unwrap_or_else(|| BASE.into())
}

/// 記下來；不認得的語言是 `Ok(false)`。
pub fn write(data: &Path, lang: &str) -> std::io::Result<bool> {
    if lang != BASE && source(lang).is_none() {
        return Ok(false);
    }
    std::fs::write(data.join(FILE), lang).map(|()| true)
}

fn table(lang: &str) -> Option<HashMap<String, String>> {
    // Windows 上取出的檔案，換行是 `\r\n`
    let text = source(lang)?.replace("\r\n", "\n");
    let body = text.split("\n}, {\n").nth(1)?.rsplit_once("\n})")?.0;
    let body: String = body.lines().filter(|l| !l.starts_with("//")).collect();
    serde_json::from_str(&format!("{{{body}}}")).ok()
}

/// 換成這種語言：先找整句，再找帶變數的，變數裡可能又是一句。沒有翻譯的照原文。
pub fn said(lang: &str, text: &str) -> String {
    table(lang).map_or_else(|| text.into(), |t| find(&t, text))
}

/// 一次要換很多句時用：句子和變數分開給，不必先接好再拆開。沒有翻譯的照原文。
#[derive(Default)]
pub struct Words(Option<HashMap<String, String>>);

impl Words {
    pub fn load(lang: &str) -> Self {
        Self(table(lang))
    }

    pub fn say(&self, text: &str, v: &[&str]) -> String {
        let to = self.0.as_ref().and_then(|t| t.get(text)).map_or(text, String::as_str);
        BLANK.replace_all(to, |c: &regex::Captures| {
            let x = c[1].parse::<usize>().ok().and_then(|i| v.get(i).copied()).unwrap_or_default();
            match (c.get(2), c.get(3)) {
                (Some(one), Some(many)) => if x == "1" { one } else { many }.as_str().to_string(),
                _ => x.to_string(),
            }
        }).into_owned()
    }
}

static BLANK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{(\d)(?:\|(.*?)\|(.*?))?\}").expect("內建的規則"));

fn find(table: &HashMap<String, String>, text: &str) -> String {
    if let Some(to) = table.get(text) {
        return to.clone();
    }
    let mut shapes: Vec<(usize, &str, &str)> = table.iter().filter(|(k, _)| k.contains('{')).map(|(k, to)| (BLANK.replace_all(k, "").chars().count(), &k[..], &to[..])).collect();
    shapes.sort_unstable_by(|a, b| b.cmp(a));
    for (_, k, to) in shapes {
        let shape = BLANK.split(k).map(regex::escape).collect::<Vec<_>>().join("(.+?)");
        if let Some(m) = Regex::new(&format!("(?s)^{shape}$")).ok().and_then(|r| r.captures(text)) {
            return BLANK.replace_all(to, |c: &regex::Captures| {
                let x = c[1].parse::<usize>().ok().and_then(|i| m.get(i + 1)).map_or("", |x| x.as_str());
                match (c.get(2), c.get(3)) {
                    (Some(one), Some(many)) => if x == "1" { one } else { many }.as_str().to_string(),
                    _ => find(table, x),
                }
            }).into_owned();
        }
    }
    text.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sentences_are_found_with_what_is_inside() {
        assert_eq!(said("ja", "播放"), "再生");
        assert_eq!(said("en", "無法開啟音樂庫：database is locked"), "Couldn’t open the music library: database is locked");
        // 變數裡又是一句；不認得的照原文
        assert_eq!(said("en", "無法啟動：無法開啟音樂庫：x"), "Couldn’t start: Couldn’t open the music library: x");
        assert_eq!(said("en", "以後才有的說法"), "以後才有的說法");
        for lang in [BASE, "fr", ""] {
            assert_eq!(said(lang, "播放"), "播放");
        }
    }

    /// 開不起來時的說明是好幾段接在一起的。
    #[test]
    fn startup_troubles_are_translated() {
        let e = "無法開啟音樂庫：file is not a database";
        let all = crate::trouble::start(e, Path::new(r"C:\資料"));
        for lang in ["zh-Hans", "ja", "en"] {
            let t = said(lang, &all);
            assert!(t.contains("library.db") && t.contains(r"C:\資料") && t.ends_with("file is not a database") && t.lines().count() == all.lines().count(), "{t}");
            assert!(!t.contains("音樂庫") && !t.contains("資料的位置"), "{t}");
        }
    }

    #[test]
    fn the_choice_is_kept_beside_the_library() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(read(tmp.path()), BASE);
        assert!(write(tmp.path(), "ja").unwrap() && !write(tmp.path(), "xx").unwrap());
        assert_eq!(read(tmp.path()), "ja");
        assert!(write(tmp.path(), BASE).unwrap());
        assert_eq!(read(tmp.path()), BASE);
        std::fs::write(tmp.path().join(FILE), "壞掉的").unwrap();
        assert_eq!(read(tmp.path()), BASE);
        assert_eq!(read(&tmp.path().join("沒有這個資料夾")), BASE);
    }
}
