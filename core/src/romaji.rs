//! 羅馬拼音：把假名與各種拼法的羅馬字收成同一種寫法，用來搜尋。
//!
//! 漢字的讀音不猜，只用檔案標籤的排序欄位與線上資料已有的寫法；都沒有就留空。
//! `key` 收得很寬（長音、促音、ん 都合併），只適合比對，不能拿來顯示。
use crate::library::{self as lib, Result};
use crate::{names, tags};
use rusqlite::{params, Connection};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use unicode_normalization::char::compose;
use unicode_normalization::UnicodeNormalization;

/// 讀過的檔案都有一列；沒有排序欄位的 `data` 是 NULL，就不必再讀。
pub const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS yomi(path TEXT PRIMARY KEY, mtime REAL, size INT, data TEXT) WITHOUT ROWID;";

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

const LONGEST: usize = 300;

/// 單獨一個假名的寫法；小字另外處理。片假名先換成平假名。
fn kana(c: char) -> Option<&'static str> {
    Some(match c {
        'あ' | 'ぁ' => "a", 'い' | 'ぃ' | 'ゐ' => "i", 'う' | 'ぅ' => "u", 'え' | 'ぇ' | 'ゑ' => "e", 'お' | 'ぉ' | 'を' => "o",
        'か' | 'ゕ' => "ka", 'き' => "ki", 'く' => "ku", 'け' => "ke", 'こ' => "ko", 'が' => "ga", 'ぎ' => "gi", 'ぐ' => "gu", 'げ' => "ge", 'ご' => "go",
        'さ' => "sa", 'し' => "si", 'す' => "su", 'せ' => "se", 'そ' => "so", 'ざ' => "za", 'じ' | 'ぢ' => "zi", 'ず' | 'づ' => "zu", 'ぜ' => "ze", 'ぞ' => "zo",
        'た' => "ta", 'ち' => "ti", 'つ' => "tu", 'て' => "te", 'と' => "to", 'だ' => "da", 'で' => "de", 'ど' => "do",
        'な' => "na", 'に' => "ni", 'ぬ' => "nu", 'ね' => "ne", 'の' => "no",
        'は' => "ha", 'ひ' => "hi", 'ふ' => "hu", 'へ' => "he", 'ほ' => "ho", 'ば' => "ba", 'び' => "bi", 'ぶ' | 'ゔ' => "bu", 'べ' => "be", 'ぼ' => "bo",
        'ぱ' => "pa", 'ぴ' => "pi", 'ぷ' => "pu", 'ぺ' => "pe", 'ぽ' => "po", 'ま' => "ma", 'み' => "mi", 'む' => "mu", 'め' => "me", 'も' => "mo",
        'や' | 'ゃ' => "ya", 'ゆ' | 'ゅ' => "yu", 'よ' | 'ょ' => "yo", 'ら' => "ra", 'り' => "ri", 'る' => "ru", 'れ' => "re", 'ろ' => "ro",
        'わ' | 'ゎ' => "wa", 'ん' => "n", 'っ' => "",
        _ => return None,
    })
}

/// 前一個假名接小字：きゃ、ふぁ、てぃ。
fn joined(prev: char, small: char) -> Option<String> {
    if !matches!(small, 'ゃ' | 'ゅ' | 'ょ' | 'ぁ' | 'ぃ' | 'ぅ' | 'ぇ' | 'ぉ' | 'ゎ') {
        return None;
    }
    let (first, tail) = (kana(prev)?, kana(small)?);
    let head = &first[..first.len().checked_sub(1)?];
    Some(match (small, prev) {
        ('ゃ' | 'ゅ' | 'ょ', _) if first.ends_with('i') && !head.is_empty() => format!("{head}{tail}"),
        ('ゃ' | 'ゅ' | 'ょ', 'て' | 'で' | 'ふ' | 'ゔ') => format!("{head}{tail}"),
        ('ぇ', 'し' | 'ち' | 'じ' | 'ぢ') => format!("{head}ye"),
        ('ぁ' | 'ぃ' | 'ぇ' | 'ぉ', 'ふ' | 'ゔ' | 'つ') => format!("{head}{tail}"),
        ('ぁ' | 'ぃ' | 'ぇ' | 'ぉ' | 'ゎ', 'く' | 'ぐ') => format!("{head}w{}", tail.trim_start_matches('w')),
        ('ぃ' | 'ぇ' | 'ぉ', 'う') => format!("w{tail}"),
        ('ぃ', 'て' | 'で') | ('ぅ', 'と' | 'ど') => format!("{head}{tail}"),
        ('ぇ', 'い') => "ye".into(),
        _ => return None,
    })
}

/// 收成同一種寫法的羅馬字：全部小寫，沒有空格與標點。含漢字或其他文字時是空的。
///
/// 查詢的字與資料都要先過這裡再比。
pub fn key(s: &str) -> String {
    let mut out = String::new();
    let mut last = None;
    for c in s.chars().take(LONGEST).nfkc() {
        let c = match c {
            'ァ'..='ヵ' | 'ヽ' | 'ヾ' => char::from_u32(c as u32 - 0x60).unwrap_or(c),
            c => c,
        };
        let c = match (c, last) {
            ('ゝ', Some(p)) => p,
            ('ゞ', Some(p)) => compose(p, '\u{3099}').unwrap_or(p),
            _ => c,
        };
        if let Some(mora) = kana(c) {
            match last.and_then(|p| Some((joined(p, c)?, kana(p)?))) {
                Some((new, old)) => {
                    out.truncate(out.len() - old.len());
                    out.push_str(&new);
                }
                None => out.push_str(mora),
            }
            last = Some(c);
            continue;
        }
        if c == 'ー' {
            continue; // 長音一律省略
        }
        last = None;
        for c in std::iter::once(c).nfkd().flat_map(char::to_lowercase) {
            match c {
                'a'..='z' | '0'..='9' => out.push(c),
                'ø' => out.push('o'),
                c if c.is_alphanumeric() => return String::new(),
                _ => {}
            }
        }
    }
    latin(&out)
}

/// 各種拼法收成一種：shi si、tsu tu、fu hu、ji zi、ou oo oh、連續的子音、b p m 前的 m。
fn latin(s: &str) -> String {
    let b = s.as_bytes();
    let at = |i: usize| b.get(i).copied().unwrap_or(0);
    let vowel = |c: u8| matches!(c, b'a' | b'i' | b'u' | b'e' | b'o');
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let (c, next) = (at(i), at(i + 1));
        let (put, n): (&[u8], usize) = match (c, next) {
            (b't' | b'c', b'c') if at(i + 2) == b'h' => (b"", 1),
            (b's', b'h') if at(i + 2) == b'i' => (b"s", 2),
            (b's', b'h') => (b"sy", 2),
            (b'c', b'h') if at(i + 2) == b'i' => (b"t", 2),
            (b'c', b'h') => (b"ty", 2),
            (b't', b's') => (b"t", 2),
            (b'd', b'z' | b'j') => (b"", 1),
            (b'd', b'i' | b'u' | b'y') => (b"z", 1),
            (b'j', b'i' | b'y') => (b"z", 1),
            (b'j', _) => (b"zy", 1),
            (b'f', _) => (b"h", 1),
            (b'v', _) => (b"b", 1),
            (b'l', _) => (b"r", 1),
            (b'w', b'o') => (b"", 1),
            (b'm', b'b' | b'p' | b'm') => (b"n", 1),
            (b'h', x) if matches!(out.last(), Some(b'o' | b'u')) && !vowel(x) && x != b'y' => (b"", 1), // Ohno、Yuhki
            _ => (&b[i..i + 1], 1),
        };
        for &x in put {
            // 連續的字母算一個；ou 是長音
            if out.last() == Some(&x) && !x.is_ascii_digit() || (x == b'u' && out.last() == Some(&b'o')) {
                continue;
            }
            if x == b'm' && out.last() == Some(&b'n') {
                out.pop(); // honma、homma
            }
            out.push(x);
        }
        i += n;
    }
    String::from_utf8(out).unwrap_or_default()
}

/// 名字的寫法：「Kajiura, Yuki」「Yuki Kajiura」都要能從姓或名開始找。
fn spellings(name: &str) -> Vec<String> {
    let mut out = vec![key(name)];
    let words: Vec<&str> = name.split([',', '，', ' ', '　']).map(str::trim).filter(|w| !w.is_empty()).collect();
    if let [a, b] = words[..] {
        out.push(key(&format!("{b}{a}")));
    }
    out.retain(|k| k.len() >= 2);
    out
}

/// 每一筆可以比對的羅馬字，都已經過 `key`。沒有讀音的不會出現在裡面。
#[derive(Debug, Default)]
pub struct Readings {
    pub people: HashMap<i64, Vec<String>>,
    pub tracks: HashMap<i64, Vec<String>>,
    pub albums: HashMap<i64, Vec<String>>,
}

fn put(to: &mut HashMap<i64, Vec<String>>, id: i64, all: impl IntoIterator<Item = String>) {
    for k in all {
        if k.len() >= 2 {
            let list = to.entry(id).or_default();
            if !list.contains(&k) {
                list.push(k);
            }
        }
    }
}

pub(crate) fn texts<'a>(m: &'a Map<String, Value>, k: &str) -> Vec<&'a str> {
    m.get(k).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect()
}

/// 把演出者與排序欄位一個一個對起來：(人名的鍵, 讀音)。人數對不上時整個不用，免得張冠李戴。
pub(crate) fn pair(from: &[&str], sort: &[&str]) -> Vec<(String, String)> {
    let who = names::parse(from, true);
    let mut out = Vec::new();
    // 一個欄位一個人，或整個欄位就是一個人
    if from.len() == sort.len() && who.len() == from.len() && who.iter().all(|c| c.character.is_none()) {
        out.extend(who.iter().zip(sort).map(|(c, s)| (names::key(&c.name), s.to_string())));
        return out;
    }
    let ascii = sort.iter().any(|s| s.contains([',', '，']) && s.chars().any(|c| c.is_ascii_alphabetic()));
    // 「Kajiura, Yuki, Kalafina」分不出逗號是姓名還是下一個人；改用其他分隔符號
    let read = if ascii {
        let parts: Vec<&str> = sort.iter().flat_map(|s| s.split([';', '/', '、', '&'])).map(str::trim).filter(|s| !s.is_empty()).collect();
        parts.into_iter().map(|s| (s.to_string(), None)).collect::<Vec<_>>()
    } else {
        names::parse(sort, true).into_iter().map(|c| (c.name, c.character)).collect()
    };
    if read.len() == who.len() && who.iter().zip(&read).all(|(c, r)| c.character.is_some() == r.1.is_some()) {
        for (c, (name, character)) in who.iter().zip(read) {
            out.push((names::key(&c.name), name));
            if let (Some(a), Some(b)) = (&c.character, character) {
                out.push((names::key(a), b));
            }
        }
    }
    out
}

/// 出現次數達到最多的那個一半以上才採用，免得少數標錯的檔案影響。
fn agreed(votes: HashMap<String, usize>) -> Vec<String> {
    let top = votes.values().copied().max().unwrap_or(0);
    let mut all: Vec<(String, usize)> = votes.into_iter().filter(|v| v.1 * 2 >= top).collect();
    all.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    all.into_iter().take(4).map(|v| v.0).collect()
}

/// 全部人名、曲名、專輯名的讀音。`db` 要附加了外部資料。建立搜尋索引時呼叫一次。
pub fn readings(db: &Connection) -> Result<Readings> {
    let mut out = Readings::default();
    let mut who: HashMap<String, HashMap<String, usize>> = HashMap::new();
    let mut album: HashMap<i64, HashMap<String, usize>> = HashMap::new();
    let mut q = db.prepare("SELECT t.id,t.album_id,y.data FROM yomi y CROSS JOIN files f ON f.path=y.path JOIN tracks t ON t.id=f.id WHERE y.data IS NOT NULL").map_err(err)?;
    let mut rows = q.query([]).map_err(err)?;
    while let Some(r) = rows.next().map_err(err)? {
        let (id, aid, data): (i64, i64, String) = (r.get(0).map_err(err)?, r.get(1).map_err(err)?, r.get(2).map_err(err)?);
        let Ok(Value::Object(m)) = serde_json::from_str(&data) else { continue };
        put(&mut out.tracks, id, texts(&m, "title_sort").into_iter().map(key));
        for k in texts(&m, "album_sort").into_iter().map(key).filter(|k| k.len() >= 2) {
            *album.entry(aid).or_default().entry(k).or_default() += 1;
        }
        for (k, sort) in [("artist", "artist_sort"), ("albumartist", "albumartist_sort"), ("composer", "composer_sort")] {
            for (person, read) in pair(&texts(&m, k), &texts(&m, sort)) {
                *who.entry(person).or_default().entry(read).or_default() += 1;
            }
        }
    }
    for (id, votes) in album {
        put(&mut out.albums, id, agreed(votes));
    }
    // 線上資料：正式的排序寫法與別名
    let mut known: HashMap<String, Vec<String>> = HashMap::new();
    let mut q = db.prepare("SELECT key,data FROM x_item WHERE kind='person' AND state='ok'").map_err(err)?;
    let mut rows = q.query([]).map_err(err)?;
    while let Some(r) = rows.next().map_err(err)? {
        let (k, data): (String, Option<String>) = (r.get(0).map_err(err)?, r.get(1).map_err(err)?);
        let Ok(v) = serde_json::from_str::<Value>(&data.unwrap_or_default()) else { continue };
        let names = [&v["sort"], &v["name"]].into_iter().chain(v["aliases"].as_array().into_iter().flatten());
        known.insert(k, names.filter_map(Value::as_str).flat_map(spellings).collect());
    }
    // 合併過的人物，原本那個名字的讀音也找得到
    let edits = crate::edit::Edits::load(db).map_err(err)?;
    let mut more: HashMap<String, Vec<String>> = HashMap::new();
    let merged: Vec<(String, String)> = who.keys().chain(known.keys()).filter_map(|k| Some((k.clone(), edits.target(k)?.0.to_string()))).collect();
    for (from, to) in merged {
        let all = more.entry(to).or_default();
        all.extend(who.remove(&from).map(agreed).unwrap_or_default().iter().flat_map(|s| spellings(s)));
        all.extend(known.remove(&from).unwrap_or_default());
    }
    let mut named = |sql: &str, to: &mut HashMap<i64, Vec<String>>, people: bool| -> Result<()> {
        let mut q = db.prepare(sql).map_err(err)?;
        let mut rows = q.query([]).map_err(err)?;
        while let Some(r) = rows.next().map_err(err)? {
            let (id, name, k): (i64, String, Option<String>) = (r.get(0).map_err(err)?, r.get::<_, Option<String>>(1).map_err(err)?.unwrap_or_default(), r.get(2).map_err(err)?);
            if people {
                put(to, id, spellings(&name));
                if let Some(k) = k {
                    put(to, id, who.remove(&k).map(agreed).unwrap_or_default().iter().flat_map(|s| spellings(s)));
                    put(to, id, known.remove(&k).unwrap_or_default());
                    put(to, id, more.remove(&k).unwrap_or_default());
                }
            } else if name.chars().any(|c| matches!(c, 'ぁ'..='ヿ' | 'ｦ'..='ﾟ')) {
                put(to, id, [key(&name)]);
            }
        }
        Ok(())
    };
    named("SELECT id,name,key FROM people WHERE n>0", &mut out.people, true)?;
    named("SELECT id,title,NULL FROM tracks", &mut out.tracks, false)?;
    named("SELECT id,title,NULL FROM albums WHERE n>0", &mut out.albums, false)?;
    Ok(out)
}

/// 補讀還沒讀過、或改過的檔案的排序欄位。只讀不寫音檔。一次一個檔案，不和播放搶硬碟。
///
/// 回傳讀了幾個檔案。磁碟不在時停下，下次再補。`stop` 為真時提早結束。
pub fn fill(path: &Path, stop: &dyn Fn() -> bool) -> Result<usize> {
    fill_by(path, stop, &|| ())
}

/// 同上；每存好一批就叫一次 `saved`。全部讀完可能要十幾分鐘。
pub(crate) fn fill_by(path: &Path, stop: &dyn Fn() -> bool, saved: &dyn Fn()) -> Result<usize> {
    let mut db = lib::open(path)?;
    db.execute("DELETE FROM yomi WHERE path NOT IN (SELECT path FROM files)", []).map_err(err)?;
    let todo: Vec<(String, f64, i64)> = db.prepare("SELECT f.path,f.mtime,f.size FROM files f LEFT JOIN yomi y ON y.path=f.path
            WHERE y.path IS NULL OR y.mtime IS NOT f.mtime OR y.size IS NOT f.size ORDER BY f.id").map_err(err)?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
    let (mut n, mut missed, mut lost) = (0, 0, HashSet::new());
    // 整軌的每一首都在同一個音檔裡，只讀一次
    let mut last = (String::new(), None);
    for part in todo.chunks(200) {
        let mut got = Vec::new();
        for f in part {
            if stop() || missed >= 20 {
                break;
            }
            let file = crate::cue::real(&f.0);
            let folder = Path::new(file).parent().map(Path::to_path_buf).unwrap_or_default();
            if lost.contains(&folder) {
                continue;
            }
            if last.0 != file {
                last = (file.to_string(), tags::sorts(Path::new(file)));
            }
            match last.1.clone() {
                Some(mut m) => {
                    if file.len() < f.0.len() {
                        m.remove("title_sort"); // 那是整張的
                    }
                    missed = 0;
                    got.push((f, (!m.is_empty()).then(|| lib::dumps(&Value::Object(m)))));
                }
                None => {
                    missed += 1;
                    if !folder.is_dir() {
                        lost.insert(folder);
                    }
                }
            }
        }
        n += got.len();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(err)?;
        for (f, data) in &got {
            tx.prepare_cached("INSERT INTO yomi VALUES(?,?,?,?) ON CONFLICT(path) DO UPDATE SET mtime=excluded.mtime,size=excluded.size,data=excluded.data").map_err(err)?
                .execute(params![f.0, f.1, f.2, data]).map_err(err)?;
        }
        tx.commit().map_err(err)?;
        saved();
        if stop() || missed >= 20 {
            break;
        }
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 同一列的寫法都要得到同一個鍵。
    #[test]
    fn one_key_for_every_spelling() {
        for all in [
            &["かじうら", "カジウラ", "ｶｼﾞｳﾗ", "kajiura", "Kaziura", "KAJIURA"][..],
            &["おおの", "オーノ", "ohno", "oono", "ono", "Ōno", "Ôno"],
            &["さとう", "satou", "satoh", "sato", "Satō"],
            &["ゆうき", "yuuki", "yuki", "yuhki", "Yūki"],
            &["いっしょ", "issho", "isyo", "issyo"],
            &["まっちゃ", "matcha", "maccha", "mattya"],
            &["しんいち", "shin'ichi", "shinichi", "sin-iti"],
            &["しんぶん", "shinbun", "shimbun", "sinbun"],
            &["ほんま", "honma", "homma"],
            &["こんな", "konna", "ko n na"],
            &["つづき", "tsuzuki", "tuduki", "tsudzuki"],
            &["ふじ", "fuji", "huzi"],
            &["ファイト", "faito"],
            &["ヴァイオリン", "vaiorin", "baiorin"],
            &["パーティー", "paatii", "pa-ti-"],
            &["ジェット", "jetto", "zyetto"],
            &["チェック", "chekku", "tyekku"],
            &["きょう", "kyou", "kyo", "kyō"],
            &["ウィンク", "winku"],
            &["いすゞ", "いすず", "isuzu"],
            &["ラブライブ!", "raburaibu"],
            &["お花".replace('花', "はな").leak(), "ohana"],
            &["を", "wo", "o"],
        ] {
            let want = key(all[0]);
            assert!(!want.is_empty(), "{all:?}");
            for x in all {
                assert_eq!(key(x), want, "{x} 和 {}", all[0]);
            }
        }
    }

    #[test]
    fn different_words_stay_apart() {
        for (a, b) in [("かじ", "かし"), ("おはな", "おな"), ("さか", "さが"), ("けい", "け"), ("ゆき", "ゆい"), ("きや", "きゃ"), ("1100", "10"), ("ohana", "ona")] {
            assert_ne!(key(a), key(b), "{a} {b}");
        }
    }

    #[test]
    fn kanji_is_never_guessed() {
        for x in ["梶浦由記", "由記 kajiura", "々", "μ's", "Привет", "", "♪", "霞ヶ関"] {
            assert_eq!(key(x), "", "{x}");
        }
        assert!(key(&"あ".repeat(100_000)).len() < 1000);
    }

    #[test]
    fn people_are_paired_only_when_sure() {
        let p = |a: &[&str], b: &[&str]| pair(a, b).into_iter().map(|x| format!("{}={}", x.0, x.1)).collect::<Vec<_>>();
        assert_eq!(p(&["梶浦由記"], &["Kajiura, Yuki"]), ["梶浦由記=Kajiura, Yuki"]);
        assert_eq!(p(&["甲野", "乙川"], &["こうの", "おつかわ"]), ["甲野=こうの", "乙川=おつかわ"]);
        assert_eq!(p(&["甲野, 乙川"], &["こうの, おつかわ"]), ["甲野=こうの", "乙川=おつかわ"]);
        assert_eq!(p(&["甲野, 乙川"], &["Kono, A; Otsukawa, B"]), ["甲野=Kono, A", "乙川=Otsukawa, B"]);
        assert_eq!(p(&["角子(CV.甲野)"], &["かどこ(CV.こうの)"]), ["甲野=こうの", "角子=かどこ"]);
        // 對不上人數就不用
        assert!(p(&["甲野, 乙川"], &["Kono, Taro, Otsukawa"]).is_empty());
        assert!(p(&["甲野, 乙川"], &["こうの"]).is_empty());
    }
}
