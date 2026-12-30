//! 照五十音排序用的讀音（平假名）。只用標籤與 MusicBrainz 寫好的，或名稱本來就是假名；沒有的不猜。
use crate::library::Result;
use crate::romaji::{pair, texts};
use rusqlite::Connection;
use serde_json::Value;
use std::collections::HashMap;
use unicode_normalization::UnicodeNormalization;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

const ROWS: [(&str, [&str; 5]); 37] = [
    ("", ["あ", "い", "う", "え", "お"]), ("k", ["か", "き", "く", "け", "こ"]), ("g", ["が", "ぎ", "ぐ", "げ", "ご"]), ("s", ["さ", "し", "す", "せ", "そ"]), ("z", ["ざ", "じ", "ず", "ぜ", "ぞ"]),
    ("t", ["た", "ち", "つ", "て", "と"]), ("d", ["だ", "ぢ", "づ", "で", "ど"]), ("n", ["な", "に", "ぬ", "ね", "の"]), ("h", ["は", "ひ", "ふ", "へ", "ほ"]), ("b", ["ば", "び", "ぶ", "べ", "ぼ"]),
    ("p", ["ぱ", "ぴ", "ぷ", "ぺ", "ぽ"]), ("m", ["ま", "み", "む", "め", "も"]), ("y", ["や", "", "ゆ", "", "よ"]), ("r", ["ら", "り", "る", "れ", "ろ"]), ("w", ["わ", "うぃ", "", "うぇ", "を"]),
    ("sh", ["しゃ", "し", "しゅ", "しぇ", "しょ"]), ("ch", ["ちゃ", "ち", "ちゅ", "ちぇ", "ちょ"]), ("ts", ["つぁ", "つぃ", "つ", "つぇ", "つぉ"]), ("j", ["じゃ", "じ", "じゅ", "じぇ", "じょ"]), ("f", ["ふぁ", "ふぃ", "ふ", "ふぇ", "ふぉ"]),
    ("v", ["ゔぁ", "ゔぃ", "ゔ", "ゔぇ", "ゔぉ"]), ("ky", ["きゃ", "", "きゅ", "", "きょ"]), ("gy", ["ぎゃ", "", "ぎゅ", "", "ぎょ"]), ("sy", ["しゃ", "", "しゅ", "", "しょ"]), ("zy", ["じゃ", "", "じゅ", "", "じょ"]),
    ("jy", ["じゃ", "", "じゅ", "", "じょ"]), ("ty", ["ちゃ", "", "ちゅ", "", "ちょ"]), ("cy", ["ちゃ", "", "ちゅ", "", "ちょ"]), ("ny", ["にゃ", "", "にゅ", "", "にょ"]), ("hy", ["ひゃ", "", "ひゅ", "", "ひょ"]),
    ("by", ["びゃ", "", "びゅ", "", "びょ"]), ("py", ["ぴゃ", "", "ぴゅ", "", "ぴょ"]), ("my", ["みゃ", "", "みゅ", "", "みょ"]), ("ry", ["りゃ", "", "りゅ", "", "りょ"]), ("dz", ["", "", "づ", "", ""]),
    ("dy", ["ぢゃ", "", "ぢゅ", "", "ぢょ"]), ("fy", ["", "", "ふゅ", "", ""]),
];

/// 羅馬字換成平假名；有一處換不了就整個不算（英文名字）。
fn from_latin(s: &str) -> Option<String> {
    let mut b = Vec::new();
    for c in s.nfkc().flat_map(char::to_lowercase) {
        match c {
            'a'..='z' => b.push(c as u8),
            'ā' | 'â' => b.extend(b"aa"),
            'ī' | 'î' => b.extend(b"ii"),
            'ū' | 'û' => b.extend(b"uu"),
            'ē' | 'ê' => b.extend(b"ee"),
            // 大野、大槻的「おお」都在開頭，其他多半是「おう」
            'ō' | 'ô' => b.extend(if b.last().is_none_or(|c| *c == b' ') { b"oo" } else { b"ou" }),
            // n' 後面不和母音連在一起
            '\'' | '’' => if b.last() == Some(&b'n') { b.push(b'\'') },
            c if c.is_alphabetic() || c.is_numeric() => return None,
            _ => { if b.last() == Some(&b'n') { b.push(b'\'') } b.push(b' ') }
        }
    }
    let vowel = |c: Option<&u8>| c.and_then(|c| b"aiueo".iter().position(|v| v == c));
    let (mut out, mut i) = (String::new(), 0);
    while i < b.len() {
        if matches!(b[i], b'\'' | b' ') {
            i += 1;
            continue;
        }
        let end = (i..b.len()).find(|j| vowel(b.get(*j)).is_some() || matches!(b[*j], b'\'' | b' ')).unwrap_or(b.len());
        // 撥音、促音與 Ohno 這種長音，後面還有子音
        if b[i] == b'n' && b.get(i + 1).is_none_or(|c| *c != b'y' && vowel(Some(c)).is_none()) || b[i] == b'm' && matches!(b.get(i + 1), Some(b'b' | b'p' | b'm')) {
            out.push('ん');
            i += 1;
        } else if end > i + 1 && (b[i] == b[i + 1] || b[i] == b't' && b[i + 1] == b'c') {
            out.push('っ');
            i += 1;
        } else if b[i] == b'h' && out.ends_with(['お', 'こ', 'そ', 'と', 'の', 'ほ', 'も', 'よ', 'ろ', 'ご', 'ぞ', 'ど', 'ぼ', 'ょ']) && vowel(b.get(i + 1)).is_none() {
            out.push('お');
            i += 1;
        } else {
            let row = ROWS.iter().find(|r| r.0.as_bytes() == &b[i..end])?;
            out += Some(row.1[vowel(b.get(end))?]).filter(|k| !k.is_empty())?;
            i = end + 1;
        }
    }
    Some(out)
}

/// 平假名的讀音；不是假名也不是羅馬字就沒有。
pub fn kana(s: &str) -> Option<String> {
    let mut out = String::new();
    let mut any = false;
    for c in s.nfkc() {
        match c {
            'ァ'..='ヶ' | 'ヽ' | 'ヾ' => out.push(char::from_u32(c as u32 - 0x60)?),
            'ぁ'..='ゖ' | 'ー' | 'ゝ' | 'ゞ' => out.push(c),
            c if c.is_alphabetic() || c.is_numeric() => { any = true; }
            _ => {}
        }
    }
    let out = if any { if out.is_empty() { from_latin(s)? } else { return None } } else { out };
    (!out.is_empty()).then_some(out)
}

fn japanese(s: &str) -> bool {
    s.chars().any(|c| matches!(c, 'ぁ'..='ヿ' | 'ｦ'..='ﾟ' | '々' | '㐀'..='鿿' | '豈'..='﫿'))
}

/// 好幾種寫法裡出現最多的；一樣多時假名優先，再不行就照字的順序，每次都一樣。
fn best(votes: &HashMap<String, usize>) -> Option<String> {
    votes.iter().filter_map(|(s, n)| Some((kana(s)?, *n, s.is_ascii()))).max_by(|a, b| a.1.cmp(&b.1).then(b.2.cmp(&a.2)).then_with(|| b.0.cmp(&a.0))).map(|x| x.0)
}

#[derive(Debug, Default)]
pub struct Order {
    pub people: HashMap<i64, String>,
    pub albums: HashMap<i64, String>,
}

/// 有讀音的人與專輯。`db` 要附加了外部資料。
pub fn order(db: &Connection) -> Result<Order> {
    let mut out = Order::default();
    let mut who: HashMap<String, HashMap<String, usize>> = HashMap::new();
    let mut album: HashMap<i64, HashMap<String, usize>> = HashMap::new();
    let mut q = db.prepare("SELECT t.album_id,y.data FROM yomi y JOIN files f ON f.path=y.path JOIN tracks t ON t.id=f.id WHERE y.data IS NOT NULL").map_err(err)?;
    let mut rows = q.query([]).map_err(err)?;
    while let Some(r) = rows.next().map_err(err)? {
        let (id, data): (i64, String) = (r.get(0).map_err(err)?, r.get(1).map_err(err)?);
        let Ok(Value::Object(m)) = serde_json::from_str(&data) else { continue };
        if let Some(s) = texts(&m, "album_sort").first() {
            *album.entry(id).or_default().entry(s.to_string()).or_default() += 1;
        }
        for (k, sort) in [("artist", "artist_sort"), ("albumartist", "albumartist_sort"), ("composer", "composer_sort")] {
            for (person, read) in pair(&texts(&m, k), &texts(&m, sort)) {
                *who.entry(person).or_default().entry(read).or_default() += 1;
            }
        }
    }
    // 正式的排序寫法，姓在前面
    let mut known: HashMap<String, String> = HashMap::new();
    let mut q = db.prepare("SELECT key,json_extract(data,'$.sort') FROM x_item WHERE kind='person' AND state='ok' AND json_valid(data)").map_err(err)?;
    let mut rows = q.query([]).map_err(err)?;
    while let Some(r) = rows.next().map_err(err)? {
        if let Ok(Some(s)) = r.get::<_, Option<String>>(1) {
            known.insert(r.get(0).map_err(err)?, s);
        }
    }
    let edits = crate::edit::Edits::load(db).map_err(err)?;
    let merged: Vec<(String, String)> = who.keys().filter_map(|k| Some((k.clone(), edits.target(k)?.0.to_string()))).collect();
    for (from, to) in merged {
        for (s, n) in who.remove(&from).unwrap_or_default() {
            *who.entry(to.clone()).or_default().entry(s).or_default() += n;
        }
    }
    let mut q = db.prepare("SELECT id,name,key FROM people WHERE n>0").map_err(err)?;
    let mut rows = q.query([]).map_err(err)?;
    while let Some(r) = rows.next().map_err(err)? {
        let (id, name, k): (i64, Option<String>, Option<String>) = (r.get(0).map_err(err)?, r.get(1).map_err(err)?, r.get(2).map_err(err)?);
        let (name, k) = (name.unwrap_or_default(), k.unwrap_or_default());
        // 英文名字照字母排，不換成假名
        if japanese(&name) {
            if let Some(s) = kana(&name).or_else(|| best(who.get(&k)?)).or_else(|| kana(known.get(&k)?)) {
                out.people.insert(id, s);
            }
        }
    }
    let mut q = db.prepare("SELECT id,title FROM albums WHERE n>0").map_err(err)?;
    let mut rows = q.query([]).map_err(err)?;
    while let Some(r) = rows.next().map_err(err)? {
        let (id, title): (i64, Option<String>) = (r.get(0).map_err(err)?, r.get(1).map_err(err)?);
        let title = title.unwrap_or_default();
        if japanese(&title) {
            if let Some(s) = kana(&title).or_else(|| best(album.get(&id)?)) {
                out.albums.insert(id, s);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_names_as_kana() {
        for (from, to) in [("Kajiura, Yuki", "かじうらゆき"), ("カジウラ ユキ", "かじうらゆき"), ("Hanazawa, Kana", "はなざわかな"), ("Ōtsuki, Kenji", "おおつきけんじ"), ("Ohno, Yūji", "おおのゆうじ"), ("Jun'ichi", "じゅんいち"), ("Kan'no, Yōko", "かんのようこ"),
            ("Kanno, Yoko", "かんのよこ"), ("Hattori", "はっとり"), ("Homma, Akemitsu", "ほんまあけみつ"), ("Shin, Aya", "しんあや"), ("ﾅﾅ", "なな")] {
            assert_eq!(kana(from).as_deref(), Some(to), "{from}");
        }
        for no in ["花澤香菜", "Kalafina", "LiSA3", "花澤カナ", "", "!!"] {
            assert_eq!(kana(no), None, "{no}");
        }
    }
}
