//! 還缺哪些主題歌：`songs.db` 說這部動畫有哪些片頭、片尾、插入歌，拿音樂庫的標籤來對，每首說有、不確定、缺。
//! 只讀已經下載的資料，不連網，也不存任何東西。
//!
//! 說「缺」的人可能真的會去買，所以**只要有一點像就說不確定**：歌名像、寫成羅馬字、同一位歌手有看不懂的曲名、整張沒有分軌都算。
//! 說「有」只認已經對上的（`x_song`），不另外放寬。
use super::judge::tkey;
use super::songs::{self, nfkc, who, Known};
use super::{view, zh, Ext};
use crate::db::lock;
use crate::library::Result;
use crate::romaji;
use crate::works::Work;
use regex::Regex;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use unicode_normalization::UnicodeNormalization;

/// 超過這麼長的多半是整張一軌。
const LONG: f64 = 720.0;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

macro_rules! rule {
    ($name:ident, $pattern:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($pattern).expect("內建的規則"));
    };
}

// 看不出是哪一首的曲名
rule!(NAMELESS, r"(?i)^\W*(?:\d{1,3}\W+)?(?:(?:audio\s*)?track|トラック|曲目?|音軌|unknown(?:\s*title)?|未知(?:曲目|標題)?|不明|無題|untitled|no\s*title|タイトル(?:なし|不明)|title|cd|disc)?[\W_]*(?:cd|disc|track)?[\W_]*\d*[\W_]*$");
// 只說是哪部的片頭、片尾，沒有寫歌名。原聲帶裡的「○○のテーマ」「Main Theme」「Opening」是配樂的名稱，不算
rule!(USAGE, r"(?i)(?:^|[^a-z])(?:(?:nc)?(?:op|ed)\W*\d*|(?:opening|ending)\W*(?:\d+|theme(?:\s*song)?\W*\d*)|theme\s*song\W*\d*)\W*$|(?:(?:オープニング|エンディング)(?:[・\s]*(?:テーマ(?:ソング)?|主題歌|曲)|\W*\d+)|主題歌|挿入歌|片[头頭尾]曲|插[曲入]曲?|テーマソング)\W*\d*\W*$");
rule!(QUOTED, r"[「『][^」』]*[」』]");
rule!(NOBODY, r"(?i)^\W*(?:various(?:\s*artists?)?|v\.?\s?a\.?|unknown(?:\s*artist)?|不明|未知.*|群星|オムニバス|アーティスト(?:不明|情報なし)|情報なし|artist|<.*>)?\W*$");
rule!(NUMBER, r"^\s*(?:\d{1,2}[-.])?\d{1,3}[\s._\-、)）]+");

// ---------- 字的寫法 ----------

/// `zh::base` 的對照表沒有收成一種的。每一組的第一個是收成的字。
const SAME: &[&str] = &["辺邊邉边", "斎齋斉齊齐", "剣劍剑劔", "讃讚赞賛贊", "青靑", "島岛嶋嶌", "戯戲戏", "窓窗", "竪豎", "芸藝艺", "花華华", "頬頰", "鬱欝郁", "写寫写冩", "崎﨑嵜碕", "高髙", "吉𠮷", "鉱鑛矿", "館馆舘", "瑠琉", "篭籠"];
static ONE: LazyLock<HashMap<char, char>> = LazyLock::new(|| {
    let mut m = HashMap::new();
    for g in SAME {
        let to = g.chars().next().expect("有字");
        g.chars().skip(1).for_each(|c| { m.entry(zh::base(c)).or_insert(zh::base(to)); });
    }
    m
});

const GREEK: [(char, &str); 24] = [('α', "alpha"), ('β', "beta"), ('γ', "gamma"), ('δ', "delta"), ('ε', "epsilon"), ('ζ', "zeta"), ('η', "eta"), ('θ', "theta"), ('ι', "iota"), ('κ', "kappa"), ('λ', "lambda"), ('μ', "myu"), ('ν', "nu"), ('ξ', "xi"), ('ο', "o"), ('π', "pi"),
    ('ρ', "rho"), ('σ', "sigma"), ('τ', "tau"), ('υ', "upsilon"), ('φ', "phi"), ('χ', "chi"), ('ψ', "psi"), ('ω', "omega")];

/// 比歌名用的：只留文字與數字，片假名換成平假名，去掉長音與小字的差別，新舊字與簡體收成一種。
fn fold(s: &str) -> String {
    let mut out = String::new();
    let mut last = ' ';
    for c in tkey(&nfkc(s).replace('&', "and")).chars() {
        let was = std::mem::replace(&mut last, c);
        if let Some(g) = GREEK.iter().find(|g| g.0 == c) {
            out.push_str(g.1);
            continue;
        }
        // ヴァ 寫成 バ
        if let ('ヴ' | 'ゔ', Some(i)) = (was, ['ァ', 'ィ', 'ェ', 'ォ', 'ぁ', 'ぃ', 'ぇ', 'ぉ'].iter().position(|x| *x == c)) {
            out.pop();
            out.push(['ば', 'び', 'べ', 'ぼ'][i % 4]);
            continue;
        }
        if let Some(n) = ['〇', '一', '二', '三', '四', '五', '六', '七', '八', '九'].iter().position(|x| *x == c) {
            out.push(char::from(b'0' + n as u8));
            continue;
        }
        let c = match c { 'ァ'..='ヶ' => char::from_u32(c as u32 - 0x60).unwrap_or(c), c => { let c = zh::base(c); ONE.get(&c).copied().unwrap_or(c) } };
        match c {
            'ー' | '々' | 'ゝ' | 'ゞ' => {}
            'ぁ' | 'ぃ' | 'ぅ' | 'ぇ' | 'ぉ' | 'っ' | 'ゃ' | 'ゅ' | 'ょ' | 'ゎ' => out.push(char::from_u32(c as u32 + 1).unwrap_or(c)),
            'を' => out.push('お'),
            'づ' => out.push('ず'),
            'ぢ' => out.push('じ'),
            'ゔ' => out.push('ぶ'),
            'ゕ' => out.push('か'),
            'ゖ' => out.push('け'),
            c => out.push(c),
        }
    }
    out
}

fn cjk(c: char) -> bool {
    matches!(c, '\u{3041}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{ff66}'..='\u{ff9f}' | '々' | '〆' | '〇' | '\u{20000}'..='\u{2ffff}')
}

fn has_cjk(s: &str) -> bool {
    s.chars().any(cjk)
}

/// 用羅馬字或英文寫的：有字母，沒有假名與漢字。
fn western(s: &str) -> bool {
    !has_cjk(s) && s.chars().any(char::is_alphabetic)
}

/// 一個字一個字拆得成假名：Gurenge 可以，Click、Rising 不行。
fn romaji_like(s: &str) -> bool {
    rule!(MORA, r"(?i)^(?:(?:[kstnhmyrwgzdbpj]|sh|ch|ts|f|[knhmrgbp]y|sy|ty|zy|jy|dz|tch|(?:kk|ss|tt|pp|gg|dd|bb|zz)[hsy]?)?[aiueoāīūēōâîûêô]|n['’]?|m(?:[bpm]))+h?$");
    let mut n = 0;
    latin(s).split(|c: char| !c.is_alphabetic() && c != '\'' && c != '’').filter(|w| !w.is_empty()).all(|w| { n += 1; MORA.is_match(w) || w.chars().count() == 1 }) && n > 0
}

/// 亂碼：換過編碼的日文會變成一串少見的字。
fn garbled(s: &str) -> bool {
    let n = s.chars().filter(|c| !c.is_whitespace()).count();
    let odd = s.chars().filter(|c| matches!(c, '\u{80}'..='\u{ff}' | '\u{fffd}' | '\u{2500}'..='\u{25ff}') && !matches!(c, '★' | '☆' | '◆' | '●' | '■' | '▲' | '△' | '○' | '◎' | '×' | '·')).count();
    let half = s.chars().any(|c| matches!(c, '\u{ff61}'..='\u{ff9f}')) && s.chars().any(|c| matches!(c, '\u{4e00}'..='\u{9fff}')) && !s.chars().any(|c| matches!(c, 'ぁ'..='ヿ'));
    let asked = s.chars().filter(|c| matches!(c, '?' | '？')).count();
    s.contains('\u{fffd}') || odd >= 2 && odd * 3 >= n || half || asked >= 2 && asked * 2 >= n
}

/// 亂碼還原：日文的編碼被當成別種讀的，照原樣換回去。換得回一段有假名的才算。
fn mend(s: &str) -> Option<String> {
    use encoding_rs::{EUC_JP, GBK, SHIFT_JIS, UTF_8};
    let good = |t: &str| t.chars().filter(|c| matches!(c, 'ぁ'..='ヿ')).count() >= 2 && !t.contains('\u{fffd}');
    // 少一兩個字的（換不過去的位置會變成 ?）也算
    let near = |t: &str| { let bad = t.chars().filter(|c| *c == '\u{fffd}').count(); bad > 0 && bad * 3 <= t.chars().count() && t.chars().filter(|c| matches!(c, 'ぁ'..='ヿ')).count() >= 2 };
    let mut all: Vec<Vec<u8>> = Vec::new();
    if s.chars().all(|c| (c as u32) < 256) {
        all.push(s.chars().map(|c| c as u8).collect());
    } else if !s.chars().any(|c| matches!(c, 'ぁ'..='ヿ')) {
        all.extend([GBK, SHIFT_JIS, encoding_rs::BIG5, encoding_rs::WINDOWS_1252].iter().map(|e| {
            // 換不回去的字補一個位元組，後面的才不會全部錯開
            s.chars().flat_map(|c| { let t = c.to_string(); let (b, _, bad) = e.encode(&t); if bad { vec![0x80] } else { b.into_owned() } }).collect()
        }));
    }
    let tries = || all.iter().flat_map(|b| [UTF_8, SHIFT_JIS, EUC_JP].map(|e| e.decode_without_bom_handling(b).0.into_owned()));
    tries().find(|t| good(t)).or_else(|| tries().find(|t| near(t)))
}

fn nameless(s: &str) -> bool {
    NAMELESS.is_match(s) || garbled(s)
}

/// 只留子音的骨架，外來語寫成片假名或英文都差不多：コンプレックス 和 Complex 都是 knprks。h、f 常常不見，不算。
fn bones(word: &str) -> String {
    let b = word.as_bytes();
    let at = |i: usize| b.get(i).copied().unwrap_or(0);
    let mut out = String::new();
    let mut i = 0;
    while i < b.len() {
        let (c, d) = (at(i), at(i + 1));
        let (put, n) = match (c, d) {
            (b'c', b'h') if matches!(at(i + 2), b'r' | b'l') => ("k", 2),
            (b'c', b'h') | (b't', b'c') => ("t", 2),
            (b's' | b't', b'h') => ("s", 2),
            (b'p' | b'w', b'h') => ("", 2),
            // night 的 gh 不發音，「rising hope」連寫的要留著
            (b'g', b'h') if !matches!(at(i + 2), b'a' | b'i' | b'u' | b'e' | b'o') => ("", 2),
            (b't', b'z' | b's') => ("t", 2),
            (b't', b'i') if b[i..].starts_with(b"tion") => ("s", 2),
            (b'k', b'n') if i == 0 => ("", 1),
            (b'c', b'e' | b'i' | b'y') => ("s", 1),
            (b'c' | b'q' | b'k', _) => ("k", 1),
            (b'x', _) => ("ks", 1),
            (b'j' | b'z' | b's', _) => ("s", 1),
            (b'v' | b'b', _) => ("b", 1),
            (b'l', _) => ("r", 1),
            // 假名的「ル」：英文可能是寫成長音的 r
            (b'R', _) => ("R", 1),
            // 英文字尾與子音前的 r 寫成長音
            (b'r', x) if !matches!(x, b'a' | b'i' | b'u' | b'e' | b'o' | b'y') => ("Q", 1),
            (b'r', _) => ("r", 1),
            (b'm' | b'n', _) => ("n", 1),
            (b't', _) => ("t", 1),
            (b'd', _) => ("d", 1),
            (b'g', _) => ("g", 1),
            (b'p', _) => ("p", 1),
            (b'0'..=b'9', _) => (std::str::from_utf8(&b[i..i + 1]).unwrap_or_default(), 1),
            _ => ("", 1),
        };
        put.chars().for_each(|c| if !out.ends_with(c) { out.push(c) });
        i += n;
    }
    out
}

/// 拿掉字母上的符號：é、ō；假名的濁點留著。
fn latin(s: &str) -> String {
    nfkc(s).nfd().filter(|c| !matches!(c, '\u{300}'..='\u{36f}')).nfc().flat_map(char::to_lowercase).collect()
}

fn is_kana(c: char) -> bool {
    matches!(c, 'ぁ'..='ゟ' | 'ァ'..='ヿ')
}

/// 整個歌名的骨架，一個字一個字算；假名先寫成羅馬字。有漢字的那一段跳過。
fn frame(s: &str) -> String {
    let mut out = String::new();
    let mut put = |w: &str| bones(w).chars().filter(|c| *c != 'Q').map(|c| c.to_ascii_lowercase()).for_each(|c| if !out.ends_with(c) { out.push(c) });
    let (mut kana, mut word) = (String::new(), String::new());
    for c in latin(s).chars().chain([' ']) {
        if !is_kana(c) && !kana.is_empty() { put(&romaji::key(&std::mem::take(&mut kana)).replace("ru", "R")) }
        if !c.is_ascii_alphanumeric() && !word.is_empty() { put(&std::mem::take(&mut word)) }
        if is_kana(c) { kana.push(c) } else if c.is_ascii_alphanumeric() { word.push(c) }
    }
    out
}

/// 歌名換一種文字寫會是什麼樣子：假名照寫，漢字的讀音不知道。
struct Sound {
    /// 平假名照念、片假名可能寫回英文：「Kanashii Heart wa Moeteiru」；前面的數字是確定的字母
    mixed: Option<(usize, Regex)>,
    /// 羅馬字：假名每個字母都要有
    letters: Regex,
    /// 有兩個以上假名連著的，共有幾個字母；「の」「へ」這種單獨一個的不算數
    n: usize,
    /// 骨架，外來語用
    bones: Regex,
    /// 骨架裡確定的有幾個，最長的一段，漢字有幾個
    m: usize,
    core: String,
    /// 羅馬字裡一定有的最長一段
    lit: String,
    /// 同上，只看平假名
    hira: String,
    kanji: usize,
    /// 一個漢字平均兩個音，羅馬字大約最多這麼長
    long: usize,
}

fn sound(s: &str) -> Option<Sound> {
    let s: String = nfkc(s).chars().flat_map(|c| GREEK.iter().find(|g| g.0 == c || c.to_lowercase().eq([g.0])).map_or_else(|| c.to_string(), |g| format!(" {} ", g.1)).chars().collect::<Vec<_>>()).collect();
    // 「むーんらいと」：有長音的平假名是外來語
    let soft = s.contains('ー') && !s.chars().any(|c| matches!(c, 'ァ'..='ヺ') || kanji(c));
    // 0 是漢字、1 是平假名、2 是片假名、3 是英數；前面隔開的另外算一段
    let kind = |c: char| match c { 'ァ'..='ヿ' => 2, 'ぁ'..='ゟ' => if soft { 2 } else { 1 }, c if cjk(c) => 0, _ => 3 };
    let mut runs: Vec<(u8, String)> = Vec::new();
    let mut cut = false;
    for c in s.chars() {
        if !c.is_alphanumeric() && !is_kana(c) { cut = true; continue }
        let k = kind(c);
        match runs.last_mut().filter(|r| r.0 == k && !(cut && k == 3)) { Some(r) => r.1.push(c), None => runs.push((k, c.to_string())) }
        cut = false;
    }
    let mut me = Sound { mixed: None, letters: Regex::new("$^").ok()?, n: 0, bones: Regex::new("$^").ok()?, m: 0, core: String::new(), lit: String::new(), hira: String::new(), kanji: 0, long: 0 };
    let (mut letters, mut frame, mut mixed) = (String::from("^"), String::from("^"), String::from("^"));
    let (mut firm, mut loan) = (0, false);
    let mut last = None;
    for (k, x) in &runs {
        let len = x.chars().count();
        if *k == 0 {
            // 要比的都只有小寫英文與數字；用「.」會收所有的字，建起來慢幾十倍
            letters += &format!("[a-z0-9]{{{len},{}}}", len * 6);
            mixed += &format!("[a-z0-9]{{{len},{}}}", len * 6);
            frame += &format!("[a-z0-9]{{0,{}}}", len * 4);
            me.kanji += len;
            me.long += len * 4 + 1;
            last = None;
            continue;
        }
        let y = romaji::key(x);
        if len >= 2 { me.n += y.chars().filter(|c| !matches!(c, 'h' | 'o' | 'u' | 'n')).count() }
        me.long += y.len() + 1;
        let mut lit = String::new();
        let from = letters.len();
        for c in y.chars() {
            if matches!(c, 'h' | 'o' | 'u' | 'n' | 'z') { lit.clear() } else { lit.push(c) }
            if lit.len() > me.lit.len() { me.lit.clone_from(&lit) }
            if *k == 1 && lit.len() > me.hira.len() { me.hira.clone_from(&lit) }
            // 連在一起時會合併的字母，前後的漢字也可能是它；は、へ 當助詞時念成 wa、e
            letters += &match c { 'h' => "[hw]?".to_string(), 'o' | 'u' => "[ou]?".into(), 'n' => "n?".into(), 'z' => "[zd]?".into(), c => regex::escape(&c.to_string()) };
        }
        if *k == 2 {
            mixed += &format!("[a-z0-9]{{1,{}}}", len * 3 + 2);
            loan = true;
        } else {
            mixed += &letters[from..];
            if *k == 1 { firm += y.chars().filter(|c| !matches!(c, 'h' | 'o' | 'u' | 'n')).count() }
        }
        // 平假名不是外來語，譯成英文就不見了，寫成羅馬字的看唸法
        if *k == 1 {
            frame += &format!("[a-z0-9]{{0,{}}}", len * 2);
            last = None;
            continue;
        }
        let b = bones(&if *k == 3 { latin(x) } else { y.replace("ru", "R") });
        let mut core = String::new();
        for c in b.chars().skip(usize::from(b.chars().next() == last)) {
            let free = matches!(c, 'R' | 'Q');
            let c = if c == 'Q' { 'r' } else { c.to_ascii_lowercase() };
            frame += &if free { format!("{c}?") } else { c.to_string() };
            if free { core.clear() } else { me.m += 1; core.push(c) }
            if core.len() > me.core.len() { me.core.clone_from(&core) }
        }
        last = b.chars().last().or(last);
    }
    if loan { me.mixed = Some((firm, Regex::new(&(mixed + "$")).ok()?)) }
    me.letters = Regex::new(&(letters + "$")).ok()?;
    me.bones = Regex::new(&(frame + "$")).ok()?;
    Some(me)
}

/// 數字念成什麼：歌名「151」就是「ひゃくごじゅういち」。
fn count(s: &str) -> Option<String> {
    let n: usize = nfkc(s).trim().parse().ok().filter(|n| (1..10_000).contains(n))?;
    let one = ["", "いち", "に", "さん", "よん", "ご", "ろく", "なな", "はち", "きゅう"];
    let up = |d: usize, unit: &str, odd: &[(usize, &str)]| if d == 0 { String::new() } else { odd.iter().find(|o| o.0 == d).map_or_else(|| format!("{}{unit}", if d == 1 { "" } else { one[d] }), |o| o.1.into()) };
    Some(up(n / 1000, "せん", &[(3, "さんぜん"), (8, "はっせん")]) + &up(n / 100 % 10, "ひゃく", &[(3, "さんびゃく"), (6, "ろっぴゃく"), (8, "はっぴゃく")]) + &up(n / 10 % 10, "じゅう", &[]) + one[n % 10])
}

/// 去掉 `songs::base` 不認得的標示：「(TVサイズ)」、後面的 feat.。
fn plain(title: &str) -> String {
    rule!(EXTRA, r"(?i)\s*(?:[(\[<〈【]\s*(?:tv|アニメ|テレビ)[\s.\-]*(?:サイズ|size|ver\.?|version|edit)[^)\]>〉】]*[)\]>〉】]|(?:feat|ft)\.\s.*)\s*$");
    let t = nfkc(title);
    let t = EXTRA.replace(&t, "");
    tkey(&songs::base(&t).unwrap_or_default())
}

/// 副標題之前的歌名。
fn lead(title: &str) -> String {
    let t = nfkc(title);
    let t = t.split(['(', '[', '~', '〜', '～', '【', '<', '〈']).find(|x| !x.trim().is_empty()).unwrap_or_default().to_string();
    // 日文後面接英文的，後面多半是副標題或版本
    let cut = t.char_indices().find(|(i, c)| *i > 0 && c.is_ascii_alphanumeric() && t[..*i].chars().all(|c| !c.is_ascii_alphanumeric())).map_or(t.as_str(), |x| &t[..x.0]);
    let t = if tkey(cut).chars().count() >= 4 { cut } else { &t };
    if tkey(t).chars().count() >= 3 { t.trim().to_string() } else { String::new() }
}

/// 兩個歌名差幾個字。
fn far(a: &[char], b: &[char]) -> usize {
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut last = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let now = (last + usize::from(x != y)).min(row[j] + 1).min(row[j + 1] + 1);
            last = std::mem::replace(&mut row[j + 1], now);
        }
    }
    row[b.len()]
}

fn kanji(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{2ffff}') || c.is_ascii_digit()
}

/// 漢字和假名互換、送假名多寫少寫的，看成同一首：「かさなる影」「重なる影」、「貸出期限は永遠に」「貸し出し期限はとわに」。
/// 一個漢字可以對到最多四個假名；回傳照原樣相同的字數與差多少，差太多的是 `None`。
fn aligned(a: &[char], b: &[char]) -> Option<(usize, usize)> {
    let hira = |c: char| matches!(c, 'ぁ'..='ゟ');
    if !(a.iter().any(|c| hira(*c)) || b.iter().any(|c| hira(*c))) || a.len().max(b.len()) > 40 {
        return None;
    }
    // （差多少、相同幾個字），差的以十分之一個字計
    let worst = (9999usize, 0usize);
    let w = b.len() + 1;
    let mut t = vec![worst; w * (a.len() + 1)];
    t[0] = (0, 0);
    let (ka, kb, ha, hb): (Vec<bool>, Vec<bool>, Vec<bool>, Vec<bool>) = (a.iter().map(|c| kanji(*c)).collect(), b.iter().map(|c| kanji(*c)).collect(), a.iter().map(|c| hira(*c)).collect(), b.iter().map(|c| hira(*c)).collect());
    let most = a.len().min(b.len()) * 3 / 2 + 2;
    let less = |x: (usize, usize), y: (usize, usize)| if (x.0, usize::MAX - x.1) <= (y.0, usize::MAX - y.1) { x } else { y };
    for i in 0..=a.len() {
        let mut low = usize::MAX;
        for j in 0..=b.len() {
            let mut v = t[i * w + j];
            if i > 0 && j > 0 {
                let p = t[(i - 1) * w + j - 1];
                v = less(v, if a[i - 1] == b[j - 1] { (p.0, p.1 + 1) } else { (p.0 + 10, p.1) });
            }
            // 多一個假名在漢字旁邊的是送假名，便宜一點
            let next = |h: &[bool], x: &[bool], k: usize| h[k] && (k > 0 && x[k - 1] || x.get(k + 1).is_some_and(|c| *c));
            if i > 0 { let p = t[(i - 1) * w + j]; v = less(v, (p.0 + if next(&ha, &ka, i - 1) { 4 } else { 10 }, p.1)); }
            if j > 0 { let p = t[i * w + j - 1]; v = less(v, (p.0 + if next(&hb, &kb, j - 1) { 4 } else { 10 }, p.1)); }
            for n in 1..=4 {
                if i > 0 && j >= n && ka[i - 1] && hb[j - n..j].iter().all(|c| *c) { let p = t[(i - 1) * w + j - n]; v = less(v, (p.0 + if n > 3 { 3 } else { 1 }, p.1)); }
                if j > 0 && i >= n && kb[j - 1] && ha[i - n..i].iter().all(|c| *c) { let p = t[(i - n) * w + j - 1]; v = less(v, (p.0 + if n > 3 { 3 } else { 1 }, p.1)); }
            }
            t[i * w + j] = v;
            low = low.min(v.0);
        }
        // 四個字之內都已經差太多，後面只會更多
        if low > most && (1..=4).all(|n| i < n || t[(i - n) * w..(i - n + 1) * w].iter().all(|x| x.0 > most)) { return None }
    }
    let (cost, same) = t[a.len() * w + b.len()];
    (cost <= most).then_some((same, cost))
}

/// 中文寫的歌名：沒有假名，有日文歌名不會用的字。
fn chinese(s: &str) -> bool {
    !s.chars().any(is_kana) && s.chars().any(|c| "的之们們我你您妳他她它这這那哪谁吗嗎吧呢啊是在和与與让讓把被给給没沒爱见说时间风云飞龙乐凤鸟鱼马门问闻长东车转轻边过还进远连运选遗绯泪樱梦恋岛".contains(c))
}

// ---------- 音樂庫 ----------

struct Track {
    id: i64,
    album: i64,
    title: String,
    /// 去掉版本標示的比對鍵，和 `x_song` 對上的相同
    base: String,
    /// 歌名與檔名的各種樣子：整個、拿掉標示、副標題之前、檔名最後一段
    texts: Vec<(u64, usize, Vec<char>)>,
    /// 沒有漢字的才有：唸法與骨架
    reads: Vec<Name>,
    /// 只有羅馬字或英文、有假名、像中文
    west: bool,
    kana: bool,
    abc: bool,
    chinese: bool,
    /// 有漢字、全部是片假名
    solid: bool,
    /// 整個都是漢字的有幾個字，不是的是 0
    kanji: usize,
    kata: bool,
    /// 標籤上的演出者與專輯
    artist: String,
    album_title: String,
    year: i64,
    nameless: bool,
    /// 沒有寫是誰唱的
    nobody: bool,
    long: bool,
    dur: f64,
    /// 曲名拆得成假名
    spelled: bool,
    /// 英文有幾個字
    words: usize,
}

/// 一張專輯：名稱與資料夾，以及裡面的曲名是不是照日文寫。
struct Disc {
    text: String,
    title: String,
    /// 專輯名稱的骨架；專輯與資料夾念起來是什麼
    frame: String,
    roman: String,
    native: bool,
    /// 專輯名稱與資料夾都沒有日文字
    foreign: bool,
}

/// 音樂庫裡有一點像的一首，數字小的比較像。
struct Hint {
    rank: u32,
    at: u32,
    /// 已經看出整首是別的歌時，還要不要懷疑它
    free: bool,
}

/// 沒有漢字的歌名或名字。
struct Name {
    /// 第一個字怎麼念：姓可能在前面
    first: String,
    roman: String,
    frame: String,
    /// 拆得成假名；`soft` 連 l 也當成 r
    kana: bool,
    soft: bool,
}

impl Name {
    fn new(n: &str) -> Self {
        Self { first: romaji::key(n.split_whitespace().next().unwrap_or_default()), roman: romaji::key(n), frame: frame(n), kana: romaji_like(n) || !n.is_empty() && n.chars().filter(|c| c.is_alphanumeric()).all(|c| matches!(c, 'ぁ'..='ゟ')), soft: romaji_like(&n.replace(['l', 'L'], "r")) }
    }

    /// 姓名兩種順序都有。
    fn both(n: &str) -> impl Iterator<Item = Self> {
        let w: Vec<&str> = n.split_whitespace().collect();
        let turned = if let [a, b] = w[..] { Some(format!("{b} {a}")) } else { None };
        [Some(n.to_string()), turned].into_iter().flatten().map(|n| Self::new(&n))
    }
}

/// 確定是他們的、可能是的。
type Singers = (HashSet<u32>, HashSet<u32>);

/// 演出者 → 有哪些寫法、哪些沒有漢字。
type Seen = HashMap<(String, String), (Arc<HashSet<String>>, Arc<Vec<Name>>)>;

struct Shelf {
    tracks: Vec<Track>,
    discs: HashMap<i64, Disc>,
    /// 兩個字 → 哪幾首的歌名或檔名裡有
    pairs: HashMap<[char; 2], Vec<u32>>,
    /// 演出者的一個寫法 → 哪幾首
    by: HashMap<String, Vec<u32>>,
    /// 沒有漢字的曲名，唸起來是什麼
    kana: HashMap<String, Vec<u32>>,
    /// 唸得出來的、看不出是哪一首的
    read: Vec<u32>,
    odd: Vec<u32>,
    /// 用羅馬字寫、沒有寫是誰唱的
    lost: Vec<u32>,
    /// 像中文的曲名裡，哪一個漢字在哪幾首
    zh: HashMap<char, Vec<u32>>,
    /// 最後一個字 → 哪幾首
    ends: HashMap<char, Vec<u32>>,
    /// 唸法與骨架裡的三個字母 → 哪幾首
    threes: HashMap<[u8; 3], Vec<u32>>,
    /// 沒有漢字的演出者 → 哪幾首
    west: Vec<(Arc<Vec<Name>>, Vec<u32>)>,
    asked: Mutex<HashMap<String, Arc<Singers>>>,
    /// 用英文寫的專輯：骨架與編號
    abroad: Vec<(String, i64)>,
    /// 專輯 → 哪幾首
    on: HashMap<i64, Vec<u32>>,
}

fn pairs(s: &[char]) -> impl Iterator<Item = [char; 2]> + '_ {
    s.windows(2).map(|w| [w[0], w[1]])
}

/// 有哪些字，記成 64 格；共同的格數少於共同的字數就一定不像。
fn marks(s: &[char]) -> u64 {
    s.iter().fold(0, |m, c| m | 1 << (*c as u32 % 61))
}

fn chars(s: &str) -> Vec<char> {
    s.chars().collect()
}

/// 演出者一位一位分開，照原本的寫法。
fn split_names(artist: &str) -> impl Iterator<Item = String> {
    nfkc(artist).split([',', '、', '/', '&', ';', '(', ')', '[', ']', '×', '+']).map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect::<Vec<_>>().into_iter()
}

/// 演出者的每一種寫法，羅馬字的收成同一種。
fn people(artist: &str) -> HashSet<String> {
    let mut out: HashSet<String> = HashSet::new();
    for x in who(artist).into_iter().flatten() {
        out.insert(fold(&x));
        let r = romaji::key(&x);
        if r.len() >= 4 {
            out.insert(format!("~{r}"));
        }
    }
    // 團名的縮寫：AKFG
    for x in split_names(artist).filter(|x| western(x)) {
        let first: String = x.split(|c: char| !c.is_alphanumeric()).filter_map(|w| w.chars().next()).collect();
        if first.chars().count() >= 3 { out.insert(fold(&first)); }
    }
    // 英文姓名兩種順序
    for x in nfkc(artist).split([',', '、', '/', '&', ';', '(', ')', '[', ']']) {
        let w: Vec<&str> = x.split_whitespace().collect();
        if let [a, b] = w[..] {
            if western(x) { out.insert(format!("~{}", romaji::key(&format!("{b}{a}")))); }
        }
    }
    // 名字裡本來就有 & 的：「JUDY AND MARY」
    out.insert(fold(artist));
    out.retain(|x| !x.is_empty() && x != "~");
    out
}

/// 常見的姓與讀法：全部是漢字的名字讀不出來，看得出姓就不必亂猜。
const FAMILY: &[(&str, &str)] = &[
    ("鈴木", "suzuki"), ("佐藤", "satou"), ("高橋", "takahashi"), ("田中", "tanaka"), ("伊藤", "itou"), ("渡辺", "watanabe"), ("山本", "yamamoto"), ("中村", "nakamura"), ("小林", "kobayashi"), ("加藤", "katou"), ("吉田", "yoshida"), ("山田", "yamada"),
    ("佐々木", "sasaki"), ("山口", "yamaguchi"), ("松本", "matsumoto"), ("井上", "inoue"), ("木村", "kimura"), ("林", "hayashi"), ("斎藤", "saitou"), ("清水", "shimizu"), ("山崎", "yamazaki"), ("森", "mori"), ("池田", "ikeda"), ("橋本", "hashimoto"),
    ("阿部", "abe"), ("石川", "ishikawa"), ("山下", "yamashita"), ("中島", "nakajima"), ("石井", "ishii"), ("小川", "ogawa"), ("前田", "maeda"), ("岡田", "okada"), ("長谷川", "hasegawa"), ("藤田", "fujita"), ("後藤", "gotou"), ("近藤", "kondou"),
    ("村上", "murakami"), ("遠藤", "endou"), ("青木", "aoki"), ("坂本", "sakamoto"), ("福田", "fukuda"), ("太田", "oota"), ("西村", "nishimura"), ("藤井", "fujii"), ("岡本", "okamoto"), ("藤原", "fujiwara"), ("金子", "kaneko"), ("三浦", "miura"),
    ("中野", "nakano"), ("中川", "nakagawa"), ("原田", "harada"), ("松田", "matsuda"), ("竹内", "takeuchi"), ("小野", "ono"), ("田村", "tamura"), ("中山", "nakayama"), ("和田", "wada"), ("石田", "ishida"), ("森田", "morita"), ("上田", "ueda"),
    ("内田", "uchida"), ("原", "hara"), ("柴田", "shibata"), ("酒井", "sakai"), ("宮崎", "miyazaki"), ("横山", "yokoyama"), ("高木", "takagi"), ("安藤", "andou"), ("宮本", "miyamoto"), ("大野", "oono"), ("小島", "kojima"), ("谷口", "taniguchi"),
    ("工藤", "kudou"), ("今井", "imai"), ("高田", "takada"), ("丸山", "maruyama"), ("増田", "masuda"), ("杉山", "sugiyama"), ("村田", "murata"), ("大塚", "ootsuka"), ("新井", "arai"), ("小山", "koyama"), ("平野", "hirano"), ("河野", "kouno"),
    ("藤本", "fujimoto"), ("上野", "ueno"), ("武田", "takeda"), ("野口", "noguchi"), ("松井", "matsui"), ("菅原", "sugawara"), ("千葉", "chiba"), ("久保", "kubo"), ("岩崎", "iwasaki"), ("桜井", "sakurai"), ("野村", "nomura"), ("木下", "kinoshita"),
    ("菊地", "kikuchi"), ("菊池", "kikuchi"), ("佐野", "sano"), ("松尾", "matsuo"), ("市川", "ichikawa"), ("杉本", "sugimoto"), ("古川", "furukawa"), ("大西", "oonishi"), ("島田", "shimada"), ("水野", "mizuno"), ("高野", "takano"), ("吉川", "yoshikawa"),
    ("山内", "yamauchi"), ("西田", "nishida"), ("飯田", "iida"), ("西川", "nishikawa"), ("小松", "komatsu"), ("北村", "kitamura"), ("安田", "yasuda"), ("五十嵐", "igarashi"), ("川口", "kawaguchi"), ("平田", "hirata"), ("関", "seki"), ("中田", "nakata"),
    ("久保田", "kubota"), ("服部", "hattori"), ("東", "higashi"), ("岩田", "iwata"), ("土屋", "tsuchiya"), ("川崎", "kawasaki"), ("福島", "fukushima"), ("本田", "honda"), ("辻", "tsuji"), ("樋口", "higuchi"), ("秋山", "akiyama"), ("田口", "taguchi"),
    ("永井", "nagai"), ("中西", "nakanishi"), ("吉村", "yoshimura"), ("川上", "kawakami"), ("石原", "ishihara"), ("大橋", "oohashi"), ("松岡", "matsuoka"), ("馬場", "baba"), ("浜田", "hamada"), ("森本", "morimoto"), ("星野", "hoshino"), ("矢野", "yano"),
    ("浅野", "asano"), ("松下", "matsushita"), ("大久保", "ookubo"), ("吉岡", "yoshioka"), ("小池", "koike"), ("野田", "noda"), ("荒木", "araki"), ("熊谷", "kumagai"), ("松浦", "matsuura"), ("大谷", "ootani"), ("内藤", "naitou"), ("黒田", "kuroda"),
    ("尾崎", "ozaki"), ("川村", "kawamura"), ("永田", "nagata"), ("望月", "mochizuki"), ("堀", "hori"), ("田辺", "tanabe"), ("荒井", "arai"), ("大島", "ooshima"), ("菅野", "kanno"), ("坂上", "sakagami"), ("坂井", "sakai"), ("西尾", "nishio"),
    ("北島", "kitajima"), ("川田", "kawada"), ("大山", "ooyama"), ("岡崎", "okazaki"), ("小西", "konishi"), ("沢田", "sawada"), ("飯島", "iijima"), ("大杉", "oosugi"), ("水木", "mizuki"), ("水樹", "mizuki"), ("影山", "kageyama"), ("遠山", "tooyama"),
    ("林原", "hayashibara"), ("堀江", "horie"), ("花澤", "hanazawa"), ("茅原", "chihara"), ("川嶋", "kawashima"), ("新谷", "shintani"), ("釘宮", "kugimiya"), ("能登", "noto"), ("茅野", "kayano"), ("早見", "hayami"), ("雨宮", "amamiya"), ("東山", "touyama"),
    ("水瀬", "minase"), ("悠木", "yuuki"), ("竹達", "taketatsu"), ("豊崎", "toyosaki"), ("日笠", "hikasa"), ("寿", "kotobuki"), ("佐倉", "sakura"), ("小倉", "ogura"), ("上坂", "uesaka"), ("種田", "taneda"), ("沢城", "sawashiro"), ("戸松", "tomatsu"),
    ("高垣", "takagaki"), ("福山", "fukuyama"), ("神谷", "kamiya"), ("宮野", "miyano"), ("下野", "shimono"), ("梶", "kaji"), ("緑川", "midorikawa"), ("子安", "koyasu"), ("置鮎", "okiayu"), ("森口", "moriguchi"), ("岩男", "iwao"), ("椎名", "shiina"),
    ("笠原", "kasahara"), ("奥井", "okui"), ("米倉", "yonekura"), ("桃井", "momoi"), ("清浦", "kiyoura"), ("田所", "tadokoro"), ("牧野", "makino"), ("飛蘭", "faylan"), ("栗林", "kuribayashi"), ("南", "minami"), ("美郷", "misato"), ("下川", "shimokawa"),
    ("北谷", "kitadani"), ("谷山", "taniyama"), ("富永", "tominaga"), ("織田", "oda"), ("徳永", "tokunaga"), ("玉置", "tamaki"), ("中森", "nakamori"), ("斉藤", "saitou"), ("梶浦", "kajiura"), ("神前", "kousaki"), ("澤野", "sawano"), ("久石", "hisaishi"),
    ("米津", "yonezu"), ("宇多田", "utada"), ("浜崎", "hamasaki"), ("倉木", "kuraki"), ("大黒", "ooguro"), ("上杉", "uesugi"), ("真野", "mano"), ("鮎川", "ayukawa"), ("飯塚", "iizuka"), ("沖井", "okii"), ("大原", "oohara"), ("大槻", "ootsuki"),
    ("相沢", "aizawa"), ("相川", "aikawa"), ("相原", "aihara"), ("愛内", "aiuchi"), ("青葉", "aoba"), ("秋元", "akimoto"), ("浅川", "asakawa"), ("朝倉", "asakura"), ("天野", "amano"), ("有村", "arimura"), ("石塚", "ishizuka"), ("石橋", "ishibashi"),
    ("泉", "izumi"), ("磯村", "isomura"), ("稲垣", "inagaki"), ("今村", "imamura"), ("岩永", "iwanaga"), ("内山", "uchiyama"), ("江口", "eguchi"), ("榎本", "enomoto"), ("大沢", "oosawa"), ("岡村", "okamura"), ("小田", "oda"), ("小野寺", "onodera"),
    ("片山", "katayama"), ("片岡", "kataoka"), ("桂", "katsura"), ("加納", "kanou"), ("河合", "kawai"), ("川本", "kawamoto"), ("菅", "kan"), ("岸田", "kishida"), ("北川", "kitagawa"), ("北原", "kitahara"), ("桐谷", "kiritani"), ("黒崎", "kurosaki"),
    ("黒沢", "kurosawa"), ("小泉", "koizumi"), ("小清水", "koshimizu"), ("小杉", "kosugi"), ("小室", "komuro"), ("紺野", "konno"), ("斎賀", "saiga"), ("坂口", "sakaguchi"), ("桜庭", "sakuraba"), ("佐原", "sahara"), ("塩野", "shiono"), ("篠原", "shinohara"),
    ("白石", "shiraishi"), ("白鳥", "shiratori"), ("杉田", "sugita"), ("瀬戸", "seto"), ("園崎", "sonozaki"), ("高山", "takayama"), ("高井", "takai"), ("田島", "tajima"), ("立花", "tachibana"), ("谷", "tani"), ("津田", "tsuda"), ("寺島", "terashima"),
    ("富田", "tomita"), ("冨田", "tomita"), ("豊口", "toyoguchi"), ("永野", "nagano"), ("中原", "nakahara"), ("中尾", "nakao"), ("仲村", "nakamura"), ("成瀬", "naruse"), ("西野", "nishino"), ("野中", "nonaka"), ("野島", "nojima"), ("橘", "tachibana"),
    ("浜口", "hamaguchi"), ("早川", "hayakawa"), ("平井", "hirai"), ("平松", "hiramatsu"), ("広瀬", "hirose"), ("古谷", "furuya"), ("保志", "hoshi"), ("細川", "hosokawa"), ("本多", "honda"), ("松原", "matsubara"), ("松風", "matsukaze"), ("間島", "majima"),
    ("三木", "miki"), ("三石", "mitsuishi"), ("南里", "nanri"), ("水橋", "mizuhashi"), ("宮沢", "miyazawa"), ("宮村", "miyamura"), ("三宅", "miyake"), ("村川", "murakawa"), ("茂木", "motegi"), ("森川", "morikawa"), ("森久保", "morikubo"), ("門脇", "kadowaki"),
    ("矢島", "yajima"), ("安元", "yasumoto"), ("柳", "yanagi"), ("山寺", "yamadera"), ("結城", "yuuki"), ("雪野", "yukino"), ("吉野", "yoshino"), ("若本", "wakamoto"), ("渡部", "watanabe"),
];
static READ: LazyLock<HashMap<&str, String>> = LazyLock::new(|| FAMILY.iter().map(|x| (x.0, romaji::key(x.1))).collect());

/// 名字的姓怎麼讀；沒有列的是 `None`。
fn family(name: &str) -> Option<&'static str> {
    let n: String = nfkc(name).chars().filter(|c| !c.is_whitespace()).collect();
    // 「森友嵐士」的姓不是「森」：四個字以上的，只有一個字的姓不算
    let least = if n.chars().count() >= 4 { 2 } else { 1 };
    (least..=3).rev().filter_map(|i| n.char_indices().nth(i).map(|x| &n[..x.0])).find_map(|x| READ.get(x)).map(String::as_str)
}

/// 有漢字嗎；數字不算。
fn has_kanji(s: &str) -> bool {
    s.chars().any(|c| kanji(c) && !c.is_ascii_digit() || matches!(c, '々' | '〆'))
}

impl Shelf {
    fn read(db: &Connection) -> Result<Self> {
        let mut me = Self { tracks: Vec::new(), discs: HashMap::new(), pairs: HashMap::new(), by: HashMap::new(), kana: HashMap::new(), read: Vec::new(), odd: Vec::new(), lost: Vec::new(), zh: HashMap::new(), ends: HashMap::new(), threes: HashMap::new(), west: Vec::new(), asked: Mutex::default(), abroad: Vec::new(), on: HashMap::new() };
        let mut group: HashMap<*const Vec<Name>, usize> = HashMap::new();
        let mut q = db.prepare("SELECT t.id,t.album_id,t.title,COALESCE(t.artist,''),COALESCE(a.artist,''),COALESCE(a.title,''),COALESCE(a.year,0),COALESCE(t.dur,0),t.path FROM tracks t JOIN albums a ON a.id=t.album_id ORDER BY t.id").map_err(err)?;
        let mut rows = q.query([]).map_err(err)?;
        let mut seen: Seen = HashMap::new();
        while let Some(r) = rows.next().map_err(err)? {
            let s = |i: usize| r.get_ref(i).ok().and_then(|x| x.as_str().ok()).unwrap_or_default();
            let (id, album, year, dur): (i64, i64, i64, f64) = (r.get(0).map_err(err)?, r.get(1).map_err(err)?, r.get(6).map_err(err)?, r.get(7).map_err(err)?);
            let (raw, path) = (s(2), crate::cue::real(s(8)));
            // 亂碼先換回來；換不回來的留著，下面會當成看不懂
            let title = mend(raw).unwrap_or_else(|| raw.to_string());
            let mut dirs = path.rsplit(['/', '\\']);
            let file = dirs.next().unwrap_or_default();
            let stem = file.rsplit_once('.').map_or(file, |x| x.0);
            let stem = NUMBER.replace(stem, "").into_owned();
            // 五萬首裡只有幾千種寫法，算過的留著
            let (who, names) = seen.entry((s(3).to_string(), s(4).to_string())).or_insert_with(|| {
                let artist = mend(s(3)).unwrap_or_else(|| s(3).to_string());
                let mut who = people(&artist);
                if !NOBODY.is_match(s(4)) { who.extend(people(&mend(s(4)).unwrap_or_else(|| s(4).to_string()))) }
                (Arc::new(who), Arc::new(split_names(&artist).filter(|x| !has_kanji(x)).flat_map(|x| Name::both(&x).collect::<Vec<_>>()).collect()))
            }).clone();
            // 資料夾最多看兩層：再上去多半是歌手或整個音樂庫
            let (near, up) = (dirs.next().unwrap_or_default(), dirs.next().unwrap_or_default());
            let d = me.discs.entry(album).or_insert_with(|| Disc { text: String::new(), title: fold(s(5)), frame: frame(s(5)), roman: String::new(), native: false, foreign: !has_cjk(s(5)) });
            let text = format!("{}|{}|{}", d.title, fold(near), fold(up));
            if !d.text.contains(&text) { d.text += &text; d.text.push('|'); for x in [s(5), near, up] { d.roman += &romaji::key(x); d.roman.push('|') } }
            d.foreign &= !has_cjk(near);
            let bad = nameless(&title);
            let at = me.tracks.len() as u32;
            // 「歌手 - 歌名」的最後一段；檔名和歌名一樣的不必看兩次
            let last = stem.rsplit(" - ").next().unwrap_or_default().rsplit(['_', '-']).find(|x| tkey(x).chars().count() >= 3).unwrap_or_default().to_string();
            let mut forms: Vec<String> = if bad { vec![] } else { vec![title.clone(), lead(&title)] };
            if !nameless(&stem) && (bad || tkey(&stem) != tkey(&title)) { forms.extend([stem.clone(), last, lead(&stem)]) }
            // 檔名裡用括號夾著的補充
            forms.extend(stem.contains('[').then(|| stem.split('[').next().unwrap_or_default().rsplit(" - ").next().unwrap_or_default().to_string()));
            // 「歌名 / 歌手」「歌手 - 歌名」每一段都看
            for x in [&title, &stem] {
                if x.contains(" - ") || x.contains(['/', '／']) { forms.extend(x.split(['/', '／']).flat_map(|x| x.split(" - ")).map(str::to_string)) }
            }
            if bad { forms.retain(|x| !nameless(x)) }
            forms.retain(|x| !tkey(x).is_empty());
            let mut texts: Vec<Vec<char>> = forms.iter().map(|x| chars(&fold(x))).collect();
            if !bad { texts.push(chars(&fold(&plain(&title)))) }
            texts.retain(|x| !x.is_empty());
            texts.sort_unstable();
            texts.dedup();
            let mut reads: Vec<Name> = Vec::new();
            for x in forms.iter().filter(|x| !has_kanji(x) && x.chars().any(char::is_alphabetic)) {
                let n = Name::new(x);
                if reads.iter().all(|y| y.roman != n.roman) { reads.push(n) }
            }
            for p in texts.iter().flat_map(|t| pairs(t)).collect::<HashSet<_>>() { me.pairs.entry(p).or_default().push(at) }
            for c in texts.iter().filter_map(|t| t.last()).filter(|c| cjk(**c)).collect::<HashSet<_>>() { me.ends.entry(*c).or_default().push(at) }
            who.iter().for_each(|w| me.by.entry(w.clone()).or_default().push(at));
            for x in &reads { if x.roman.len() >= 4 { me.kana.entry(x.roman.clone()).or_default().push(at) } }
            if let Some(n) = count(&title) { me.kana.entry(romaji::key(&n)).or_default().push(at) }
            let odd = bad || title.contains(['「', '『']) && USAGE.is_match(&QUOTED.replace_all(&title, "")) || USAGE.is_match(title.split(['(', '（', '[', '［', '【', '<', '＜', '〈', '「', '『']).find(|x| !x.trim().is_empty()).unwrap_or_default());
            me.on.entry(album).or_default().push(at);
            if !reads.is_empty() { me.read.push(at) }
            for w in reads.iter().flat_map(|x| x.roman.as_bytes().windows(3).chain(x.frame.as_bytes().windows(3))).map(|w| [w[0], w[1], w[2]]).collect::<HashSet<_>>() { me.threes.entry(w).or_default().push(at) }
            if !names.is_empty() {
                let i = *group.entry(Arc::as_ptr(&names)).or_insert_with(|| { me.west.push((names.clone(), Vec::new())); me.west.len() - 1 });
                me.west[i].1.push(at);
            }
            if odd { me.odd.push(at) }
            if western(&title) && !bad && NOBODY.is_match(s(3)) { me.lost.push(at) }
            if chinese(&title) { texts.iter().flatten().filter(|c| kanji(**c)).collect::<HashSet<_>>().into_iter().for_each(|c| me.zh.entry(*c).or_default().push(at)) }
            me.tracks.push(Track { id, album, base: songs::base(raw).map(|b| tkey(&b)).unwrap_or_default(), texts: texts.into_iter().map(|t| (marks(&t), t.iter().filter(|c| kanji(**c)).count(), t)).collect(), reads, solid: has_kanji(&title), kanji: if title.chars().filter(|c| c.is_alphanumeric()).all(|c| kanji(c) && !c.is_ascii_digit()) { title.chars().filter(|c| kanji(*c)).count() } else { 0 }, kata: title.chars().filter(|c| c.is_alphanumeric()).all(|c| matches!(c, 'ァ'..='ヿ')), west: western(&title), kana: title.chars().any(is_kana), abc: nfkc(&title).chars().any(|c| c.is_ascii_alphabetic()), chinese: chinese(&title), artist: s(3).to_string(), album_title: s(5).to_string(), year, nameless: bad, nobody: NOBODY.is_match(s(3)), long: dur > LONG, dur, spelled: western(&title) && romaji_like(&title), words: title.split_whitespace().count(), title });
        }
        let mut n: HashMap<i64, usize> = HashMap::new();
        me.tracks.iter().filter(|t| has_cjk(&t.title) && !t.nameless).for_each(|t| *n.entry(t.album).or_default() += 1);
        for (id, n) in n { if n >= 3 { if let Some(d) = me.discs.get_mut(&id) { d.native = true } } }
        // 整張一軌的專輯只有一兩首；原聲帶裡的組曲、廣播劇的一集不是
        for (at, t) in me.tracks.iter_mut().enumerate().filter(|x| x.1.long) {
            t.long = me.on.get(&t.album).is_some_and(|l| l.len() <= 2);
            if t.long && !me.odd.contains(&(at as u32)) { me.odd.push(at as u32) }
        }
        me.abroad = me.discs.iter().filter(|d| d.1.foreign && !d.1.native && d.1.frame.len() >= 4).map(|d| (d.1.frame.clone(), *d.0)).collect();
        me.abroad.sort_unstable();
        me.abroad.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1);
        Ok(me)
    }

    /// 這幾位的歌，以及名字全是漢字、讀不出來但可能是的。同一位只算一次。
    fn singers(&self, k: &Known) -> Arc<Singers> {
        let of: Vec<String> = if k.artist.is_empty() { k.main().into_iter().map(str::to_string).collect() } else { split_names(&k.artist).collect() };
        let mut all: Vec<&str> = k.who().into_iter().collect();
        all.sort_unstable();
        let key = format!("{}|{}", k.artist, all.join("|"));
        if let Some(x) = lock(&self.asked).get(&key) {
            return x.clone();
        }
        let mut sung: HashSet<String> = all.iter().map(|x| fold(x)).collect();
        all.iter().map(|x| romaji::key(x)).filter(|r| r.len() >= 4).for_each(|r| { sung.insert(format!("~{r}")); });
        sung.extend(people(&k.artist));
        sung.retain(|x| !x.is_empty());
        let plain: Vec<(&String, usize, Vec<char>, bool)> = sung.iter().filter(|x| !x.starts_with('~')).map(|x| (x, x.chars().count(), chars(x), has_kanji(x))).collect();
        // 名字多寫或少寫了一點的也算同一位
        let one = |w: &str| {
            if sung.contains(w) { return true }
            if w.starts_with('~') { return false }
            let n = w.chars().count();
            // 英文的短名字常常只是別的字的一段：ALI 和 ALIVE
            let long = |x: &str, n: usize| n >= if x.is_ascii() { 6 } else { 3 };
            plain.iter().any(|(x, m, c, hard)| n > *m && long(x, *m) && w.contains(x.as_str()) || *m > n && long(w, n) && x.contains(w)
                || *m >= 3 && *hard && c.iter().filter(|c| w.contains(**c)).count() >= 2 && has_kanji(w) && aligned(c, &chars(w)).is_some_and(|n| n.0 >= 2))
        };
        let mut theirs: HashSet<u32> = self.by.iter().filter(|x| one(x.0)).flat_map(|x| x.1).copied().collect();
        let mut may: HashSet<u32> = HashSet::new();
        // 歌手的名字換一種文字寫，念得通；全部是漢字的讀不出來，另外看
        let singers: Vec<(Sound, Option<&str>)> = of.iter().filter_map(|x| Some((sound(x)?, family(x)))).collect();
        for (names, at) in &self.west {
            let any = |f: &dyn Fn(&Sound, Option<&str>, &Name) -> bool| singers.iter().any(|(s, f1)| names.iter().any(|n| f(s, *f1, n)));
            // 姓讀得出來的，羅馬字裡要有那個姓
            if any(&|s, f, n| match f {
                Some(f) => (n.first == f || n.first == n.roman && n.roman.starts_with(f)) && s.letters.is_match(&n.roman),
                None => (s.m >= 3 || s.m == 2 && s.kanji > 0 && n.frame.len() <= 4) && n.frame.contains(&s.core) && s.bones.is_match(&n.frame) || s.n >= 3 && n.soft && n.roman.contains(&s.lit) && s.letters.is_match(&n.roman),
            }) {
                theirs.extend(at);
            } else if any(&|s, f, n| s.m == 2 && s.kanji == 0 && s.bones.is_match(&n.frame) || f.is_none() && s.n < 3 && n.soft && (1..=5).contains(&s.kanji) && n.roman.len() * 2 >= s.kanji * 3 && s.letters.is_match(&n.roman)) {
                may.extend(at);
            }
        }
        let x = Arc::new((theirs, may));
        lock(&self.asked).insert(key, x.clone());
        x
    }

    /// 可能念得通的：有那一段的才需要細看。
    fn heard(&self, s: &Sound, theirs: &HashSet<u32>, near: &dyn Fn(&Track) -> bool) -> HashSet<u32> {
        let three = |x: &str| (x.len() >= 3).then(|| x.as_bytes().windows(3).map(|w| self.threes.get(&[w[0], w[1], w[2]]).map_or(&[][..], Vec::as_slice)).min_by_key(|l| l.len()).unwrap_or_default());
        let (core, lit) = (three(&s.core), three(&s.lit));
        let mut out: HashSet<u32> = theirs.iter().copied().filter(|at| !self.tracks[*at as usize].reads.is_empty()).collect();
        // 確定的字太少的，只看年份近的
        if core.is_none() && s.m >= 2 || lit.is_none() && s.n >= 2 || s.m < 2 && s.n < 2 {
            out.extend(self.read.iter().filter(|at| near(&self.tracks[**at as usize])));
        }
        out.extend(core.into_iter().chain(lit).chain(three(&s.hira)).flatten());
        out.extend(&self.lost);
        out
    }

    /// 音樂庫裡像這一首的，以及整首看起來就是它的那幾首（和有多像）。
    fn like(&self, k: &Known) -> (Vec<Hint>, Vec<(u32, usize)>) {
        let title = k.title.as_deref().unwrap_or(&k.keys[0]);
        let mut names: Vec<String> = k.keys.iter().map(|x| fold(x)).chain([fold(title), fold(&plain(title)), fold(&lead(title))]).filter(|x| !x.is_empty()).collect();
        names.sort_unstable();
        names.dedup();
        let near = |t: &Track| t.year == 0 || k.year == 0 || (t.year - k.year).abs() <= 1;
        let both = self.singers(k);
        let (theirs, may) = (&both.0, &both.1);

        let mut out: Vec<Hint> = Vec::new();
        let mut sure: Vec<(u32, usize)> = Vec::new();
        let mut say = |rank: u32, at: u32, free: bool| out.push(Hint { rank, at, free });

        // 用標點隔開的每一段：只寫了副標題的
        let parts: Vec<Vec<char>> = nfkc(title).split(|c: char| !c.is_alphanumeric() && !is_kana(c) && c != ' ').map(|x| chars(&fold(x))).filter(|x| x.len() >= 5).collect();
        // 一、歌名像：先數有幾個共同的兩個字，不夠的不必細看
        for name in &names {
            let a = chars(name);
            let (len, sign, solid) = (a.len(), marks(&a), a.iter().filter(|c| kanji(**c)).count());
            let mut count = vec![0u8; self.tracks.len()];
            let mut hits: Vec<u32> = Vec::new();
            for at in theirs { count[*at as usize] = 1; hits.push(*at) }
            let all: HashSet<[char; 2]> = pairs(&a).collect();
            for p in &all {
                for at in self.pairs.get(p).into_iter().flatten() {
                    let n = &mut count[*at as usize];
                    if *n == 0 { hits.push(*at); *n = 1 }
                    *n = n.saturating_add(1);
                }
            }
            // 漢字與假名互換後，常常只剩最後一個字相同
            if let Some(l) = a.last().filter(|c| len >= 5 && cjk(**c)).and_then(|c| self.ends.get(c)) {
                for at in l { if near(&self.tracks[*at as usize]) { let n = &mut count[*at as usize]; if *n == 0 { hits.push(*at); *n = 1 } } }
            }
            for at in hits {
                let shared = usize::from(count[at as usize]) - 1;
                let t = &self.tracks[at as usize];
                let mine = theirs.contains(&at);
                // 只有兩個字相同、年份又遠的，下面哪一條都不會成立
                if shared <= 1 && len > 4 && !mine && !near(t) { continue }
                if t.texts.iter().any(|x| x.2 == a) { if mine { sure.push((at, 100)); say(0, at, true) } else { say(2, at, true) } continue }
                for (m, hard, x) in &t.texts {
                    let n = x.len();
                    let common = (m & sign).count_ones() as usize;
                    if common == 0 { continue }
                    // 這一首的名稱裡有它：版本、作品、曲號、另一首寫在一起；太短的要是同一位
                    if n > len && (len >= 3 || mine) && shared == all.len() && x.windows(len).any(|w| w == a) && whole(&t.title, name, len) && (mine || t.nobody || t.nameless || !(western(title) && t.west) && apart(&t.title, name)) { say(3, at, mine); break }
                    if n < 3 && !(n == 2 && mine && a.starts_with(x)) { continue }
                    // 少寫了副標題
                    if n < len && (n * 2 >= len || mine || parts.contains(x)) && (a.starts_with(x) || parts.contains(x) || mine && a.windows(n).any(|w| w == x)) { say(4, at, mine); break }
                    if shared > 0 && shared * 3 + 1 >= n.min(len) || mine {
                        let most = if mine { len.max(n) * 2 / 5 } else if len >= 4 { (len.max(n) / 5).max(1) } else { 0 };
                        if most > 0 && n.abs_diff(len) <= most && common + most >= sign.count_ones() as usize && far(&a, x) <= most { say(5, at, mine); break }
                    }
                    // 漢字與假名互換的
let same = if len >= 3 && (common >= 2 || mine) && (mine || shared > 1 && common >= 3 || near(t) && *hard != solid) { aligned(&a, x) } else { None };
                    // 整首都念得通的，不必看歌手
                    if same.is_some_and(|(same, cost)| (same >= 3 && same * 2 >= len.max(n) || mine && same >= 2 && same * 3 >= len.min(n)) || same >= 2 && cost <= 5 && len >= 5 && near(t) || mine && same >= 1 && cost <= 6 && len >= 5) { if mine { sure.push((at, 80)) } say(5, at, true); break }
                    // 同一位，用的字大半相同：「お料理行進曲」「料理進行曲」
                    if mine && len >= 4 && a.iter().any(|c| cjk(*c)) && a.iter().filter(|c| x.contains(c)).count() * 5 >= len.max(n) * 3 { say(6, at, false); break }
                }
            }
            if len < 2 {
                for (i, t) in self.tracks.iter().enumerate() { if t.texts.iter().any(|x| x.2 == a) { say(2, i as u32, true) } }
            }
        }

        // 二、換一種文字寫的：日文寫成羅馬字、外來語寫回英文，或反過來
        let mine = romaji::key(title);
        if mine.len() >= 4 {
            for at in self.kana.get(&mine).into_iter().flatten() { if theirs.contains(at) { sure.push((*at, 90)) } say(1, *at, true) }
        }
        let (west, kana) = (western(title), title.chars().any(is_kana));
        let abc = |s: &str| s.chars().any(|c| c.is_ascii_alphabetic());
        let plain_ja = !abc(&nfkc(title));
        if let Some(s) = sound(title) {
            for at in &self.heard(&s, theirs, &near) {
                let t = &self.tracks[*at as usize];
                let (singer, close) = (theirs.contains(at), near(t));
                let mut best = 0;
                for x in &t.reads {
                    // 兩邊都是英文的，上面已經比過了
                    if west && t.west && x.frame != s.core { continue }
                    // 兩邊都沒有英文字母的，只看唸法；骨架是外來語用的
                    let (letters, bones) = (s.letters.is_match(&x.roman), !(plain_ja && t.kana && !t.abc) && s.m >= 2 && s.bones.is_match(&x.frame));
                    let letters = letters || s.mixed.as_ref().is_some_and(|m| m.0 >= 4 && m.1.is_match(&x.roman));
                    // 假名的部分全部念得通：不必看歌手
                    let strong = letters && (s.n >= 4 && s.n > s.kanji || s.n >= 3 && s.n >= s.kanji && x.kana) || bones && (s.m >= 4 || s.m >= 3 && s.kanji == 0 && close);
                    let part = !(plain_ja && t.kana && !t.abc) && s.core.len() >= 4 && x.frame.contains(&s.core);
                    best = best.max(if west && t.west { usize::from(bones && singer) } else if strong { 4 } else if part || bones && (s.kanji == 0 || singer && s.kanji <= s.m) { 3 } else if bones || letters && x.kana && x.roman.len() <= s.long { 2 } else { 0 });
                }
                match best {
                    4 => { if singer { sure.push((*at, 50 + s.m)) } say(if singer { 1 } else { 3 }, *at, true) }
                    3 if singer || close || t.nobody || may.contains(at) => { if singer && close { sure.push((*at, s.m)) } say(6, *at, false) }
                    2 if singer || t.nobody && t.west || close && t.year > 0 && may.contains(at) || s.n >= 2 && may.contains(at) => say(6, *at, false),
                    _ => {}
                }
            }
        }

        // 三、看不懂的：同一位歌手、寫成別種語言的，可能是譯名。同一張有好幾首照日文寫的，這一首本來就是這樣
        // 同一位、同樣幾個字，中間多了一個：「Magic∞world」「Magic Infinity World」
        if west {
            let split = |x: &str| latin(x).split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_string).collect::<Vec<_>>();
            let mine = split(title);
            for at in theirs.iter().filter(|_| mine.len() >= 2) {
                let t = &self.tracks[*at as usize];
                let mut rest = mine.iter().peekable();
                if t.west { split(&t.title).iter().for_each(|w| { rest.next_if_eq(&w); }) }
                if t.west && rest.peek().is_none() { say(6, *at, false) }
            }
        }
        let (disc, work) = (fold(&k.disc), fold(&songs::series(&k.work.1)));
        let heard = romaji::key(&songs::series(&k.work.1));
        let show = sound(&k.work.1).map(|x| x.core).filter(|x| x.len() >= 4);
        if west {
            let alike = romaji_like(title);
            for at in theirs {
                let t = &self.tracks[*at as usize];
                // 音樂庫寫的是漢字，念得通；或整個寫成片假名
                let f = || { let (a, b) = (chars(&frame(title)), chars(&frame(&t.title))); a.len() >= 2 && far(&a, &b) <= (a.len() / 3).max(1) };
                if t.kata && f() || alike && t.solid && sound(&t.title).is_some_and(|x| x.letters.is_match(&mine)) { say(7, *at, false) }
            }
        } else {
            for at in theirs {
                let t = &self.tracks[*at as usize];
                let d = self.discs.get(&t.album);
                // 歌手照日文寫、歌名是短的英文，本來就是英文歌名；念得成假名的，前面已經看過念得通不通
                // 歌名裡有片假名的，英文可能就是它：骨架大致相同才算
                let loan = title.chars().any(|c| matches!(c, 'ァ'..='ヺ')) && t.west && { let (a, b) = (chars(&frame(title)), chars(&frame(&t.title))); a.len() >= 2 && far(&a, &b) <= (a.len() / 3).max(1) };
                if loan { say(6, *at, false) }
                let other = t.spelled && romaji::key(&t.title).len() >= 7 || has_cjk(&t.artist) && !abc(&t.artist) && t.words < 3;
                if t.west && !other && (!d.is_some_and(|d| d.native) && (near(t) || d.is_some_and(|d| d.foreign) || t.words >= 3)) || t.kanji > 0 && kana && !abc(title) && (t.kanji..=t.kanji * 4 + 1).contains(&mine.len()) || (t.chinese || t.solid && !t.kana && near(t)) && kana { say(7, *at, false) }
            }
            for at in may {
                let t = &self.tracks[*at as usize];
                if t.west && t.year > 0 && near(t) && !t.spelled && !self.discs.get(&t.album).is_some_and(|d| d.native) { say(8, *at, false) }
            }
            // 專輯用英文寫著這部作品：「Macross Song Collection」
            if let Some(show) = &show {
                for t in self.abroad.iter().filter(|d| d.0.contains(show)).filter_map(|d| self.on.get(&d.1)).flatten() {
                    if self.tracks[*t as usize].west { say(8, *t, false) }
                }
            }
        }

        // 四、看不出是哪一首的：同一位，或專輯、資料夾、曲名提到這首、這張、這部
        for at in &self.odd {
            let t = &self.tracks[*at as usize];
            let text = self.discs.get(&t.album).map_or("", |d| d.text.as_str());
            let said = |x: &str| x.chars().count() >= 3 && (text.contains(x) || t.texts.iter().any(|(_, _, y)| y.windows(x.chars().count()).any(|w| w.iter().copied().eq(x.chars()))));
            let read = heard.len() >= 5 && self.discs.get(&t.album).is_some_and(|d| d.roman.contains(&heard));
            if theirs.contains(at) || read || said(&disc) || said(&work) || names.iter().any(|n| said(n)) { say(8, *at, t.long) }
        }
        // 專輯名稱是中文譯的：曲名和歌名共用漢字也算
        if kana {
            let mine: HashSet<char> = names.iter().flat_map(|x| x.chars()).filter(|c| kanji(*c)).collect();
            let mut n: HashMap<u32, usize> = HashMap::new();
            mine.iter().filter_map(|c| self.zh.get(c)).flatten().for_each(|at| *n.entry(*at).or_default() += 1);
            n.into_iter().filter(|(at, n)| n * 2 >= mine.len().max(2) && near(&self.tracks[*at as usize])).for_each(|(at, _)| say(7, at, false));
        }
        (out, sure)
    }
}

/// 歌名在曲名裡是分開的一段：「夜空 (TVアニメ…)」是，「ツキアカリのミチシルベ」裡的「ツキアカリ」不是。
fn apart(title: &str, name: &str) -> bool {
    let t = nfkc(title);
    let w: Vec<String> = t.split(|c: char| !c.is_alphanumeric() && !is_kana(c)).filter(|w| !w.is_empty()).map(fold).collect();
    (0..w.len()).any(|i| { let mut s = String::new(); w[i..].iter().any(|x| { s += x; s == name }) })
}

/// 英文的短歌名要是完整的字：again 不在 against 裡。
fn whole(title: &str, name: &str, len: usize) -> bool {
    if len >= 8 || !name.is_ascii() {
        return true;
    }
    let t = nfkc(title).to_lowercase();
    let w: Vec<String> = t.split(|c: char| !c.is_alphanumeric() || cjk(c)).filter(|w| !w.is_empty()).map(str::to_string).collect();
    (0..w.len()).any(|i| { let mut s = String::new(); w[i..].iter().any(|x| { s += x; s == name }) })
}

impl Ext {
    /// 用的是哪一份資料、有沒有原本的寫法、哪些作品不要配對；沒有下載、關掉時是 `None`。`scans` 是音樂庫變了幾次。
    /// 播歌、按最愛不在裡面，不會因此重算。
    pub fn gaps_mark(&self, scans: usize) -> Result<Option<String>> {
        // 正在換檔時不去開它：Windows 上會讓換檔失敗
        let _b = self.offline.reading();
        let Some(sum) = self.offline.songs().filter(|_| self.bangumi()).map(|x| x.1) else { return Ok(None) };
        let off: String = self.db.read(|db| db.query_row("SELECT COUNT(*)||' '||COALESCE(MAX(at),0) FROM x_item WHERE kind='work' AND state='off'", [], |r| r.get(0)).map_err(err))?;
        Ok(Some(format!("{scans} {sum} {} {off}", self.offline.named())))
    }

    /// 上次算好的，以及是不是照 `mark` 算的。
    pub fn gaps(&self, mark: &str) -> (Option<Arc<Value>>, bool) {
        lock(&self.gaps).as_ref().map_or((None, false), |x| (Some(x.1.clone()), x.0 == mark))
    }

    /// 音樂庫裡的每部動畫，知道的主題歌各是有、不確定、缺。`works` 是總覽的作品，不在裡面的不列。
    /// 五萬首要好幾秒，在背景叫；`stop` 說停就停。
    pub fn count_gaps(&self, mark: String, works: &[Work], stop: &(dyn Fn() -> bool + Sync)) -> Result<()> {
        let known = self.offline.known();
        let new = self.db.read(|db| look(db, &known, works, stop))?;
        if !stop() {
            *lock(&self.gaps) = Some((mark, Arc::new(new)));
        }
        Ok(())
    }

    /// 算到一半出錯：這一份就不再算，照上次的，免得每問一次又從頭算一次。
    pub fn give_up_gaps(&self, mark: String) {
        let mut g = lock(&self.gaps);
        let old = g.take().map_or_else(|| Arc::new(json!([])), |x| x.1);
        *g = Some((mark, old));
    }

    /// 歌名是不是只有比對用的簡寫：0.10 整理的檔案，更新一次就會完整。
    pub fn gaps_short(&self) -> bool {
        !self.offline.named()
    }
}

fn look(db: &Connection, known: &[Known], works: &[Work], stop: &(dyn Fn() -> bool + Sync)) -> Result<Value> {
    if known.is_empty() {
        return Ok(json!([]));
    }
    let own: HashSet<String> = view::works(db)?.into_iter().map(|w| w.0).collect();
    let pages: HashMap<&str, &Work> = works.iter().map(|w| (w.key.as_str(), w)).collect();
    let off = view::kept_works(db, &pages.keys().copied().collect::<Vec<_>>())?;
    // 和 `songs::refresh` 相同：有那一季的專輯就在那一頁，沒有的在整個系列
    let mut home: HashMap<i64, Option<String>> = HashMap::new();
    for k in known {
        home.entry(k.work.0).or_insert_with(|| {
            let all = tkey(&k.work.1);
            let key = if own.contains(&all) { all } else { tkey(&songs::series(&k.work.1)) };
            let w = pages.get(key.as_str())?;
            off.get(&key).is_none_or(|x| x.shown(&w.key, &w.name, &[]).is_some()).then_some(key)
        });
    }
    let mut have: HashMap<String, Vec<songs::Theme>> = HashMap::new();
    for t in songs::themes(db, "1", &[])? { have.entry(t.key.clone()).or_default().push(t) }
    let shelf = Shelf::read(db)?;
    let at: HashMap<i64, usize> = shelf.tracks.iter().enumerate().map(|x| (x.1.id, x.0)).collect();
    // 先看哪幾首歌已經知道是誰，再回頭看剩下的
    let mut taken: HashMap<u32, Vec<usize>> = HashMap::new();
    let mine: Vec<usize> = known.iter().enumerate().filter(|(_, k)| home.get(&k.work.0).is_some_and(Option::is_some)).map(|x| x.0).collect();
    // 同一頁裡同名的：重製版、別人唱的、多了副標題的
    let mut namesakes: HashMap<(&str, &str), Vec<usize>> = HashMap::new();
    for i in &mine {
        let Some(key) = home.get(&known[*i].work.0).and_then(Option::as_ref) else { continue };
        for x in &known[*i].keys { namesakes.entry((key, x)).or_default().push(*i) }
    }
    // 已經對上的主題歌。同名的不只一首時，是他們唱的那首才算有
    let hit = |i: usize| -> Option<i64> {
        let k = &known[i];
        let key = home.get(&k.work.0).and_then(Option::as_ref)?;
        have.get(key).into_iter().flatten().filter(|t| t.full == k.work.1 || t.full == t.name).find(|t| at.get(&t.id).map(|i| &shelf.tracks[*i]).is_some_and(|t| {
            k.keys.contains(&t.base) && (k.sung(&t.artist) || !namesakes.get(&(key.as_str(), t.base.as_str())).is_some_and(|l| l.iter().any(|j| *j != i && known[*j].sung(&t.artist))))
        })).map(|t| t.id)
    };
    // 使用者說不是這部的，不算有
    let gone = songs::dropped(db)?;
    // 一首一首各自算，分給幾個核心
    let some: Vec<usize> = mine.iter().copied().filter(|i| hit(*i).is_none()).collect();
    let cores = std::thread::available_parallelism().map_or(1, usize::from).div_ceil(2).clamp(1, 4);
    let (next, done) = (AtomicUsize::new(0), Mutex::new(HashMap::new()));
    std::thread::scope(|s| for _ in 0..cores {
        s.spawn(|| while let Some(i) = some.get(next.fetch_add(1, Ordering::Relaxed)).filter(|_| !stop()) {
            let x = shelf.like(&known[*i]);
            lock(&done).insert(*i, x);
        });
    });
    let mut done = done.into_inner().unwrap_or_else(|e| e.into_inner());
    let mut likely: HashMap<usize, Vec<Hint>> = HashMap::new();
    let mut claims: HashMap<u32, Vec<(usize, usize)>> = HashMap::new();
    let mut found: HashMap<usize, i64> = HashMap::new();
    for i in &mine {
        let k = &known[*i];
        if let Some(id) = hit(*i) {
            found.insert(*i, id);
            if let Some(n) = at.get(&id) { taken.entry(*n as u32).or_default().push(*i) }
            continue;
        }
        let (hints, sure) = done.remove(i).unwrap_or_default();
        // 標示的寫法 `songs::base` 不認得，歌名與歌手都相同的也是有
        let tail = plain(k.title.as_deref().unwrap_or(&k.keys[0]));
        let same = sure.iter().map(|n| &shelf.tracks[n.0 as usize]).find(|t| { let x = plain(&t.title); (songs::base(&t.title).is_some_and(|b| tkey(&b) != x) || k.keys[0] != tail || !k.sung(&t.artist) && !gone.contains_key(&super::local::song_key(&t.title, &t.artist, t.dur))) && x == tail && !x.is_empty() && k.on(&t.album_title, t.year) && (k.sung(&t.artist) || fold(&k.artist) == fold(&t.artist)) });
        if let Some(t) = same { found.insert(*i, t.id); }
        likely.insert(*i, hints);
        sure.into_iter().for_each(|(n, much)| claims.entry(n).or_default().push((much, *i)));
    }
    // 好幾首都說是它的，留最像的
    for (n, l) in claims {
        let most = l.iter().map(|x| x.0).max();
        taken.entry(n).or_insert_with(|| l.iter().filter(|x| Some(x.0) == most).map(|x| x.1).collect());
    }
    let mut out: Vec<Value> = Vec::new();
    let mut last = None;
    for i in mine {
        let k = &known[i];
        let Some(key) = home.get(&k.work.0).and_then(Option::as_ref) else { continue };
        if last != Some(k.work.0) {
            last = Some(k.work.0);
            out.push(json!({"key": key, "title": k.work.1, "year": k.work.2, "songs": []}));
        }
        let (state, id) = match found.get(&i) {
            Some(id) => ("have", Some(*id)),
            None => match likely.get(&i).into_iter().flatten().filter(|h| h.free || taken.get(&h.at).is_none_or(|l| l.contains(&i))).map(|h| (h.rank, h.at)).min() {
                Some((_, n)) => ("maybe", Some(shelf.tracks[n as usize].id)),
                None => ("none", None),
            },
        };
        let title = k.title.as_deref().unwrap_or(&k.keys[0]);
        let disc = Some(&k.disc).filter(|d| !d.is_empty() && !tkey(d).contains(&k.keys[0]));
        let near = id.and_then(|i| at.get(&i)).map(|i| &shelf.tracks[*i]).map(|t| json!({"id": t.id, "album": t.album, "title": t.title}));
        if let Some(l) = out.last_mut().and_then(|w| w["songs"].as_array_mut()) {
            l.push(json!({"title": title, "artist": k.artist, "disc": disc, "year": Some(k.year).filter(|y| *y > 0), "uses": k.uses, "state": state, "near": near}));
        }
    }
    Ok(json!(out))
}

#[cfg(test)]
mod exam;
