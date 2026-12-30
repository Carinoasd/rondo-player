//! 與 Python 版一致的文字處理。資料庫裡的鍵由這些函式產生，改了就會對不上舊資料。
use caseless::Caseless;
use serde::Serialize;
use serde_json::{ser::Formatter, Serializer, Value};
use std::io;
use unicode_normalization::{is_nfkc_quick, IsNormalized, UnicodeNormalization};

/// Python 的 `str.isspace()`：比 Unicode White_Space 多了 U+001C 到 U+001F。
pub fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

/// 正規表示式裡對應 Python `\s` 的字元集合（放在方括號內使用）。
pub const S: &str = r"\s\x1c-\x1f";

pub fn strip(s: &str) -> &str {
    s.trim_matches(is_space)
}

/// NFKC、去空白、casefold。同一個名字的不同寫法會得到同一個鍵。
pub fn norm(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    // 大部分的名稱本來就是標準的寫法，不必拆開再合起來
    if s.is_ascii() || is_nfkc_quick(s.chars()) == IsNormalized::Yes { fold(s.chars(), &mut out) } else { fold(s.nfkc(), &mut out) }
    out
}

fn fold(s: impl Iterator<Item = char>, out: &mut String) {
    for c in s.filter(|c| !is_space(*c)) {
        match c {
            c if c.is_ascii() => out.push(c.to_ascii_lowercase()),
            // 假名與漢字沒有大小寫
            '\u{3000}'..='\u{a63f}' => out.push(c),
            c => out.extend(std::iter::once(c).default_case_fold()),
        }
    }
}

/// 半形與全形數字的值。
pub fn digit(c: char) -> Option<u32> {
    match c {
        '0'..='9' => Some(c as u32 - '0' as u32),
        '０'..='９' => Some(c as u32 - '０' as u32),
        _ => None,
    }
}

/// 只含數字的字串轉成整數；太大時回傳 None。
pub fn digits(s: &str) -> Option<i64> {
    if s.is_empty() {
        return None;
    }
    s.chars().try_fold(0i64, |n, c| n.checked_mul(10)?.checked_add(digit(c)? as i64))
}

/// Python 的 `round(x, 2)`：以實際的二進位值捨入，剛好在中間時取偶數。
pub fn round2(x: f64) -> f64 {
    if !x.is_finite() {
        return x;
    }
    let y = x * 8.0;
    // 小數三位的精確中點只可能是 x.125、x.375、x.625、x.875
    if y == y.trunc() && y % 2.0 != 0.0 && x.abs() < 1e12 {
        let low = (x * 100.0).floor();
        return if low % 2.0 == 0.0 { low / 100.0 } else { (low + 1.0) / 100.0 };
    }
    format!("{x:.2}").parse().unwrap_or(x)
}

struct Spaced;

impl Formatter for Spaced {
    fn begin_array_value<W: ?Sized + io::Write>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        if first { Ok(()) } else { w.write_all(b", ") }
    }
    fn begin_object_key<W: ?Sized + io::Write>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        if first { Ok(()) } else { w.write_all(b", ") }
    }
    fn begin_object_value<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        w.write_all(b": ")
    }
}

/// 與 `json.dumps(v, ensure_ascii=False)` 相同的格式；`cover_sig` 會逐字比對。
pub fn dumps(v: &Value) -> String {
    let mut out = Vec::new();
    v.serialize(&mut Serializer::with_formatter(&mut out, Spaced)).expect("寫入記憶體不會失敗");
    String::from_utf8(out).expect("JSON 一定是 UTF-8")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 走捷徑的結果要和照規則一步一步做的完全相同：每一個字，以及前後接著別的字的時候。
    #[test]
    fn norm_shortcuts_change_nothing() {
        let slow = |s: &str| caseless::default_case_fold_str(&s.nfkc().filter(|c| !is_space(*c)).collect::<String>());
        for c in (0..0x31400).chain(0xe0000..0xe0200).filter_map(char::from_u32) {
            for s in [c.to_string(), format!("か{c}"), format!("{c}\u{3099}"), format!("e\u{301}{c}\u{323} A")] {
                assert_eq!(norm(&s), slow(&s), "{s:?}");
            }
        }
    }

    #[test]
    fn matches_python_formatting() {
        assert_eq!(dumps(&json!([["D:\\音\"樂.flac", 1766480000.1234567], ["a\n", 1766480000.0]])),
                   r#"[["D:\\音\"樂.flac", 1766480000.1234567], ["a\n", 1766480000.0]]"#);
        assert_eq!(dumps(&json!({"a": [1, null]})), r#"{"a": [1, null]}"#);
    }

    #[test]
    fn rounds_like_python() {
        for (x, want) in [(0.125, 0.12), (0.375, 0.38), (2.675, 2.67), (1.005, 1.0), (0.2, 0.2), (180.0, 180.0), (3.625, 3.62), (241.4993, 241.5)] {
            assert_eq!(round2(x), want, "{x}");
        }
    }

    #[test]
    fn normalises_names() {
        assert_eq!(norm("Ｃｌａｒｉ Ｓ\u{3000}"), "claris");
        assert_eq!(norm("Straße"), "strasse");
        assert_eq!(digits("１２"), Some(12));
        assert_eq!(digits("99999999999999999999"), None);
    }
}
