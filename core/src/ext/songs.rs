//! 單曲是哪一部動畫的片頭曲、片尾曲或插入歌：和角色資料同一份 Bangumi 官方匯出，挑出來存成 `songs.db`。
//! 和 `cast.db` 分開，舊版照樣用得到角色資料。對到的結果另外記在 `external.db` 的 `x_song`，頁面只讀那裡。
//!
//! 寧可留白：
//! - 匯出說的是「這張單曲」和動畫的關係，沒有說是哪一首。同一張的另一首才是主題歌的不少，所以要有旁證才算主打的那首。
//! - 歌名與演出者都要對得上；只有歌名相同的一律不算。
use super::judge::tkey;
use super::offline::{ids, lines, rows, Stop};
use crate::library::Result;
use crate::text::{is_space, norm};
use regex::Regex;
use rusqlite::{params, Connection, OpenFlags};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

/// 內容、存法或比對的規則改了就加一。
pub const VERSION: i64 = 1;
/// 關聯種類，見 <https://github.com/bangumi/common> 的 `subject_relations.yml`。
const OP: i64 = 3003;
const ED: i64 = 3004;
const IN: i64 = 3005;
/// 匯出裡的用途寫錯的：單曲、動畫、寫錯的種類。都和日文維基百科的條目對過；對方改好了就不再符合，照改好的用。
const WRONG: &[(i64, i64, i64)] = &[
    (8004, 1529, ED), (113024, 3422, ED), (192280, 2912, ED), (472207, 78049, OP), (112266, 212221, ED), (497577, 469400, ED), (497577, 469401, ED), (503951, 490824, ED), (112644, 97945, ED), (107894, 99116, ED), (140729, 132829, ED), (138840, 27780, ED), (339647, 302373, ED),
    (735839, 567936, ED), (130545, 26266, ED), (68107, 3828, ED), (133267, 9352, ED), (7552, 3806, ED), (7552, 10613, ED),
    (12761, 12433, OP), (661628, 454083, OP), (515497, 4024, OP), (50758, 35345, OP), (11763, 13406, OP), (588895, 529694, OP), (364477, 354247, OP), (74842, 1879, OP), (451672, 18047, OP),
    (130394, 120369, OP), (530327, 427568, ED), (69657, 38436, ED),
    (363204, 311310, ED), (40849, 24158, ED), (514947, 18041, ED), (3077, 805, ED), (568526, 481745, OP), (508087, 88421, OP), (42148, 2097, OP), (10939, 5658, OP),
    (559612, 518090, IN), (338639, 316264, IN), (108491, 93865, IN), (263993, 182406, IN), (505676, 416320, IN),
    (49620, 10392, IN), (69072, 49119, IN), (73498, 45213, IN), (145753, 124615, IN), (1532, 276, IN), (610585, 564421, IN), (493425, 365952, IN), (394976, 359985, IN),
    (533649, 447954, IN), (549642, 447954, IN), (542689, 447954, IN), (535901, 447954, IN), (554012, 447954, IN),
];

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

macro_rules! rule {
    ($name:ident, $pattern:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($pattern).expect("內建的規則"));
    };
}

// ---------- 歌名與演出者 ----------

// 括號裡只說是什麼版本或用在哪裡，還是同一首
rule!(SAME, r"(?i)^\W*(?:.*(?:\btv\b|tv.?(?:size|ver|edit)|テレビ|アニメ|anime|オープニング|エンディング|主題歌|挿入歌|劇中歌|テーマ|opening|ending|\bop\b|\bed\b|theme|劇場版|映画|放送).*|(?:full|フル|single|シングル|album|アルバム|original|オリジナル|long|short|ショート)?[\s.\-]*(?:size|サイズ|ver\.?|version|バージョン|ヴァージョン|edit|mix)|.*remaster.*|.*リマスター.*|(?:feat|ft)\b.*|cv.*|bonus.*|ボーナス.*|\d+[:分]\d+.*|歌[:：].*|vocal)\W*$");
// 伴奏、現場、混音、翻唱：不是動畫裡的那個錄音
rule!(OTHER, r"(?i)inst|off.?vocal|vocal.?off|カラオケ|karaoke|remix|リミックス|\blive\b|ライ[ブヴ]|acoustic|アコースティック|piano|ピアノ|without|w/o|less|off.?ver|オルゴール|music.?box|orchestra|arrange|アレンジ|cover|カバー|カヴァー|ドラマ|セリフ|コメント|\bmix\b|\bbgm\b|弾き語り|english|英語|chinese|korean|ソロ|\bsolo\b|デュエット|duet|自己紹介|予告|\btalk|トーク");
// 專輯整張都是這種錄音，曲名上不會寫
rule!(OTHER_ALBUM, r"(?i)\blive\b|ライ[ブヴ]|inst(?:rumental|\b)|off.?vocal|カラオケ|karaoke|remix|リミックス|オルゴール|ピアノ・?(?:アレンジ|ソロ)");
rule!(MIX, r"(?i)^\W*(?:single|album|original|tv)[\s.\-]*mix\W*$");
rule!(TAIL, r"(?s)^(.*\S)\s*(?:[(\[【<〈《]([^()\[\]【】]*(?:[(][^()]*[)][^()\[\]【】]*)*)[)\]】>〉》]|[-~〜―]([^-~〜―]+)[-~〜―])\s*$");
rule!(BARE, r"(?i)^(.*\S)\s+(?:tv|anime|アニメ|full|short|ショート|フル|テレビ|single|album)[\s.\-]*(?:size|サイズ|ver\.?|version|バージョン|edit)\s*$");
rule!(BACKING, r"(?i)(?:instrumental|off vocal|カラオケ|karaoke|\binst\.?)\W*$");
rule!(KANA, r"^[ァ-ヿ・ー\s]+$");
rule!(VERSION_OF, r"(?i)ver\b|ver\.|version|バージョン|mix|版");
rule!(JOIN, r"(?i)\s+from\s+|\s(?:feat|ft|featuring|with|starring)\b\.?");
rule!(CV, r"(?i)^\s*(?:c\.?\s?v|歌|vo|vocal)\s*[.:]+\s*");
rule!(CV_GLUED, r"(?i)^\s*c\.?v\.?\s*([^\x00-\x7f])");

pub(super) fn nfkc(s: &str) -> String {
    s.nfkc().collect::<String>().trim().to_string()
}

/// 去掉版本標示的歌名。看得出是別種錄音的是 `None`。
pub(crate) fn base(title: &str) -> Option<String> {
    let mut t = nfkc(title);
    loop {
        // 沒有以括號或破折號結尾的不必比對：五萬首都要看
        if let Some(c) = t.ends_with(|c| ")]】>〉》-~〜―".contains(c)).then(|| TAIL.captures(&t)).flatten() {
            let x = c.get(2).or(c.get(3)).map_or("", |m| m.as_str());
            if OTHER.is_match(x) && !MIX.is_match(x) {
                return None;
            }
            // 「INVOKE -インヴォーク-」後面只是讀音
            if SAME.is_match(x) || (c[1].is_ascii() && KANA.is_match(x)) {
                t = c[1].trim().to_string();
                continue;
            }
        }
        match BARE.captures(&t).map(|c| c[1].trim().to_string()) {
            Some(x) => t = x,
            None => break,
        }
    }
    (!BACKING.is_match(&t)).then_some(t)
}

/// 存進 `songs.db` 的比對鍵（考題用）。
#[cfg(test)]
pub(super) fn key_of(title: &str) -> String {
    tkey(&base(title).unwrap_or_else(|| title.to_string()))
}

/// 去掉最後的副標題，例如「Rainbow Notes♪ ～…～」。只用在匯出這一邊。
fn short(title: &str) -> Option<String> {
    let t = nfkc(title);
    let c = TAIL.captures(&t)?;
    let x = c.get(2).or(c.get(3)).map_or("", |m| m.as_str());
    (!VERSION_OF.is_match(x) && tkey(&c[1]).chars().count() >= 3).then(|| c[1].to_string())
}

/// 名字只留文字與數字；全是符號的留著原樣。
fn soft(name: &str) -> String {
    let (n, k) = (norm(name), tkey(name));
    if k.is_empty() { n } else { k }
}

/// 演出者拆成名字：括號外面的（歌手、團體、角色）與裡面的（聲優、成員）。名字本身有「・」的，整個和拆開的都留著。
pub(super) fn who(artist: &str) -> [BTreeSet<String>; 2] {
    let s = nfkc(artist);
    let s = JOIN.replace_all(&s, ",");
    let mut out = [BTreeSet::new(), BTreeSet::new()];
    let (mut depth, mut buf) = (0usize, String::new());
    let mut put = |buf: &mut String, depth: usize| {
        let x = CV.replace(buf, "");
        let x = norm(&CV_GLUED.replace(&x, "$1"));
        if x.chars().any(|c| c.is_alphanumeric() || c == '_') {
            let parts = x.split(['・', '=']).filter(|p| p.chars().count() >= 2 && p.len() < x.len());
            out[depth.min(1)].extend(parts.chain([x.as_str()]).map(soft));
        }
        buf.clear();
    };
    for c in s.chars() {
        match c {
            '(' | '[' | '【' | '〔' | '<' | '「' | '『' => { put(&mut buf, depth); depth += 1 }
            ')' | ']' | '】' | '〕' | '>' | '」' | '』' => { put(&mut buf, depth); depth = depth.saturating_sub(1) }
            ',' | '、' | ';' | '/' | '&' | '×' | '\n' | '|' | '+' => put(&mut buf, depth),
            c => buf.push(c),
        }
    }
    put(&mut buf, depth);
    out
}

/// 匯出裡一張單曲的演出者。
#[derive(Default, Clone)]
struct Cast {
    year: i64,
    out: BTreeSet<String>,
    inner: BTreeSet<String>,
    /// 每個人的各種寫法
    people: Vec<BTreeSet<String>>,
}

impl Cast {
    fn all(&self) -> HashSet<&str> {
        self.out.iter().chain(&self.inner).chain(self.people.iter().flatten()).map(String::as_str).collect()
    }

    /// 標籤寫的是不是他們。並列好幾個人時要過半：成員自己另外唱的不是同一首。
    fn is(&self, tag: &[BTreeSet<String>; 2]) -> bool {
        let main: Vec<&String> = self.out.iter().filter(|x| x.chars().count() >= 2 || !x.is_ascii()).collect();
        let hit = |t: &BTreeSet<String>| main.iter().filter(|x| t.contains(**x)).count();
        let (a, b) = (hit(&tag[0]), hit(&tag[1]));
        let any = |x: &String| tag[0].contains(x) || tag[1].contains(x);
        a > 0 && (main.len() <= 2 || a * 2 >= main.len()) || a == 0 && b > 0 && main.len() <= 2
            || { let n = self.people.iter().filter(|p| p.iter().any(any)).count(); n > 0 && n * 2 >= self.people.len() }
            || { let n = self.inner.iter().filter(|x| any(x)).count(); n > 0 && n * 2 >= self.inner.len() }
    }
}

// ---------- 從匯出挑出來 ----------

// 「主題歌&エンディング」是片頭和片尾
rule!(IS_OP, r"オープニング|主題歌\s*(?:[&と・、]|および)\s*(?:エンディング|(?-u:\b)ED)|(?-u:\b)OP\d?(?:[^A-Za-z]|$)|OP主|片头|(?i:opening)");
rule!(IS_ED, r"エンディング|(?-u:\b)ED\d?(?:[^A-Za-z]|$)|ED主|片尾|(?i:ending)");
rule!(IS_IN, r"挿入歌|劇中歌|插入|(?i:insert song)");
rule!(THEME, r"主題歌|テーマ");
rule!(QUOTED, r#"[「『"“]([^「」『』"“”]*)[」』"”]"#);
// 引號前後說是什麼歌：「オープニングテーマ「…」」「「…」(EDテーマ)」
rule!(LEADS, r"(?:オープニング|(?-u:\b)OP\d?(?:[^A-Za-z]|$)|OP主|片头|(?i:opening)|エンディング|(?-u:\b)ED\d?(?:[^A-Za-z]|$)|ED主|片尾|(?i:ending)|挿入歌|劇中歌|插入|(?i:insert song))[^「」『』、。,!?\n]{0,14}$");
rule!(FOLLOWS, r"^[^\S\n]*[(【\[]?([^「」『』“”、。,\n]{0,6}?(?:オープニング|(?-u:\b)OP\d?(?:[^A-Za-z]|$)|OP主|片头|(?i:opening)|エンディング|(?-u:\b)ED\d?(?:[^A-Za-z]|$)|ED主|片尾|(?i:ending)|挿入歌|劇中歌|插入|(?i:insert song)))");
// 說的是別的作品：「ドラマ『…』の挿入歌「…」」
rule!(NOT_ANIME, r"(?i)ゲーム|アプリ|ソフト|PS\d|PSP|ドラマ|実写|CMソング|\bCM\b|舞台|ミュージカル|劇団|番組|ラジオ");
// 曲名裡說明是電視版的
rule!(ON_AIR, r"(?i)tv.?(?:size|ver|edit|サイズ|バージョン)|アニメ.?(?:サイズ|size|ver)|テレビ.?(?:サイズ|ver)|anime.?(?:size|ver)|オンエア|オープニング|エンディング|ノンテロップ|ノンクレジット|non.?credit");
rule!(COUPLING, r"(?i)カップリング|C/W|coupling|両A|併録|カップル");
// 「エンディングテーマ他を収録」「収録曲がエンディングテーマに決定」：沒有說是標題那一首
rule!(OTHERS, r"(?:他|ほか|など)[^「」『』]{0,3}を?収録|収録曲|収録楽曲");
rule!(HOLDS, r"(?:主題歌|テーマ|曲|ソング)を(?:収録|含む)");
rule!(NOT_SONG, r"(?i)instrumental|off.?vocal|カラオケ|karaoke|\binst\b|ドラマ|トーク|ボイス");
rule!(PARTS, r"\s*[/／|]\s*|\s+c/w\s+");
rule!(ALIASES, r"(?s)\|别名=\s*\{(.*?)\}");
rule!(ALIAS, r"\[(?:[^\]|]*\|)?([^\[\]]*)\]");
rule!(ARTIST, r"\|艺术家= *([^\r\n]*)");
rule!(ENDED, r"(?:播放结束|放送结束|放送終了|结束)= *([^\r\n]*)");
rule!(EPISODES, r"话数= *(\d+)");
rule!(DAY, r"(\d{4})\D(\d{1,2})(?:\D(\d{1,2}))?");
rule!(NOTE, r"[(（].*?[)）]");

fn uses(text: &str) -> BTreeSet<i64> {
    [(OP, &IS_OP), (ED, &IS_ED), (IN, &IS_IN)].into_iter().filter(|x| x.1.is_match(text)).map(|x| x.0).collect()
}

fn aliases(infobox: &str) -> Vec<String> {
    ALIASES.captures(infobox).map(|c| ALIAS.captures_iter(&c[1]).map(|a| a[1].to_string()).filter(|a| !a.trim().is_empty()).collect()).unwrap_or_default()
}

fn day(s: &str) -> Option<i64> {
    let c = DAY.captures(s)?;
    let n = |i: usize| c.get(i).and_then(|m| m.as_str().parse::<f64>().ok());
    Some((n(1)? * 365.25 + n(2)? * 30.44 + n(3).unwrap_or(1.0)) as i64)
}

/// `2010-04-06` → `20100406`；沒寫幾號的當成 1 號，沒寫幾月的不算。
fn date(s: &str) -> Option<i64> {
    let c = DAY.captures(s)?;
    let n = |i: usize| c.get(i).and_then(|m| m.as_str().parse::<i64>().ok());
    let (y, m, d) = (n(1)?, n(2)?, n(3).unwrap_or(1));
    ((1..=12).contains(&m) && (1..=31).contains(&d)).then_some(y * 10_000 + m * 100 + d)
}

/// 一個人的各種寫法。
fn spelled(name: &str, infobox: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::from([soft(name)]);
    // 羅馬字的姓名兩種順序都有人寫
    let turned = |x: &str| { let w: Vec<&str> = x.split_whitespace().collect(); (x.is_ascii() && w.len() == 2).then(|| soft(&format!("{}{}", w[1], w[0]))) };
    out.extend(turned(name));
    for a in aliases(infobox) {
        let a = NOTE.replace_all(&a, "");
        out.extend(turned(&a));
        out.extend(a.split(['、', ',', '，', '/']).map(soft));
    }
    out.retain(|x| x.chars().count() >= 2);
    out
}

struct Subject {
    name: String,
    date: String,
    platform: i64,
    infobox: String,
    summary: String,
    /// 日本以外的動畫：中國、美國的那些沒有別處可以查證，Bangumi 寫錯了看不出來，一律留白
    abroad: bool,
}

/// 一句一句分開；名稱裡的句號與驚嘆號不算。
fn sentences(text: &str) -> Vec<&str> {
    let (mut out, mut from, mut depth) = (Vec::new(), 0, 0usize);
    for (i, c) in text.char_indices() {
        match c {
            '「' | '『' => depth += 1,
            '」' | '』' => depth = depth.saturating_sub(1),
            '\n' => depth = 0,
            _ => {}
        }
        if c == '\n' || depth == 0 && matches!(c, '。' | '!' | '♪') {
            out.push(&text[from..i]);
            from = i + c.len_utf8();
        }
    }
    out.push(&text[from..]);
    out
}

/// 動畫名稱的前半，說明裡常常只寫到這裡。
fn head_of(name: &str) -> String {
    name.chars().take(4.max(name.chars().count() / 2)).collect()
}

/// 名稱看得出是同一個系列。
fn kin(a: &str, b: &str) -> bool {
    let (a, b) = (tkey(a), tkey(b));
    a.contains(&b) || b.contains(&a) || a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count() >= 4
}

/// 一張單曲裡認出來的一首。
#[derive(Clone, Copy, PartialEq)]
enum How {
    /// 整張只有這一首，或說明寫明了這一首
    Sure,
    /// 單曲的標題就是它
    Title,
    /// 同上，但是曲目多，可能是專輯
    Album,
    /// 標題和曲目的寫法不同
    Unlisted,
}

struct Dump {
    subjects: HashMap<i64, Subject>,
    /// 碟號、曲序、曲名、是不是本篇
    tracks: HashMap<i64, Vec<(f64, f64, String, bool)>>,
    /// 動畫有哪些音樂
    linked: HashMap<i64, Vec<i64>>,
    /// 動畫有哪些角色
    chars: HashMap<i64, HashSet<String>>,
}

type Row = (String, i64, i64, i64);
/// （單曲、比對鍵）→ 原本的寫法
type Names = HashMap<(i64, String), String>;
type Told = HashMap<String, BTreeSet<i64>>;
type Listed = BTreeMap<(String, i64, i64), Vec<(i64, BTreeSet<String>)>>;

impl Dump {
    fn song_keys(&self, id: i64) -> impl Iterator<Item = String> + '_ {
        self.tracks.get(&id).into_iter().flatten().filter_map(|t| base(&t.2)).map(|t| tkey(&t))
    }

    /// 說明、別名與曲名裡，寫明是什麼歌的：曲名（去空白）→ 種類。後一份連說的是不是這部動畫都不管，只用來懷疑標題那一首。
    fn told(&self, id: i64, text: &str, keys: &HashSet<String>, heads: &[String]) -> (Told, Told) {
        let (mut out, mut hint): (Told, Told) = Default::default();
        let mut last = 0;
        for c in QUOTED.captures_iter(text) {
            let all = c.get(0).expect("有內容");
            let key = tkey(&c[1]);
            if !keys.contains(&key) {
                continue;
            }
            let near = text[..all.start()].char_indices().rev().nth(39).map_or(0, |x| x.0);
            // 從上一首歌或上一句開始
            let since = last.max(text[..all.start()].char_indices().rev().find(|x| matches!(x.1, '。' | '\n')).map_or(0, |x| x.0 + x.1.len_utf8()));
            last = all.end();
            let say = &text[since..all.start()];
            let mut u = LEADS.find(&text[near.max(since)..all.start()]).map(|m| uses(m.as_str())).unwrap_or_default();
            if let Some(m) = FOLLOWS.captures(&text[all.end()..]).filter(|m| !m[1].starts_with(['と', '・', '&', 'や', '/']) && !NOT_ANIME.is_match(&m[1])) {
                u.extend(uses(&m[1]));
            }
            hint.entry(key.clone()).or_default().extend(&u);
            // 緊接在前面的名稱要是這部動畫，前後也沒說是遊戲、戲劇
            let name = say.rfind(['」', '』', '”']).map(|x| (say[..x].rfind(['「', '『', '“']).unwrap_or(x), x));
            let from = say[..name.map_or(say.len(), |x| x.0)].char_indices().rev().find(|x| "!、,」』".contains(x.1)).map_or(0, |x| x.0 + x.1.len_utf8());
            let other = name.is_some_and(|(a, b)| { let k = tkey(&say[a..b]); !heads.iter().any(|h| k.contains(h)) });
            if !other && !NOT_ANIME.is_match(&say[from..]) {
                out.entry(key).or_default().extend(u);
            }
        }
        for t in self.tracks.get(&id).into_iter().flatten().map(|t| nfkc(&t.2)).filter(|t| !t.contains('/')) {
            let Some(b) = base(&t) else { continue };
            let rest = t.replace(&b, "");
            let u = uses(&rest);
            // 「〈FINAL FANTASY XIII 挿入歌〉」說的是別的作品
            if !u.is_empty() && (rest.chars().count() <= 16 || { let k = tkey(&rest); heads.iter().any(|h| k.contains(h)) }) {
                out.entry(tkey(&b)).or_default().extend(u);
            }
        }
        out.retain(|_, u| u.len() == 1); // 說了兩種的分不出來
        (out, hint)
    }

    /// 哪一天開始播、哪一天播完。
    fn aired(&self, anime: i64) -> Option<(i64, i64)> {
        let s = &self.subjects[&anime];
        let from = day(&s.date)?;
        let to = ENDED.captures(&s.infobox).and_then(|c| day(&c[1])).unwrap_or_else(|| match s.platform {
            // 沒寫哪一天播完：照集數算，不知道集數的當成還在播
            1 => EPISODES.captures(&s.infobox).and_then(|c| c[1].parse::<i64>().ok()).filter(|n| (1..10_000).contains(n)).map_or(i64::MAX / 2, |n| from + 7 * n),
            _ => from,
        });
        Some((from, to.max(from)))
    }

    /// 發行前後正在播的那幾部；有一部不知道日期就不判斷。
    fn airing(&self, single: i64, all: &BTreeMap<i64, i64>) -> Option<Vec<i64>> {
        let at = day(&self.subjects[&single].date)?;
        let mut out = Vec::new();
        for a in all.keys() {
            let (from, to) = self.aired(*a)?;
            if (from - 183..=to + 274).contains(&at) {
                out.push(*a);
            }
        }
        Some(out)
    }

    /// 這張和動畫的關係，說的真的是標題那一首嗎。`text` 是說明與別名。
    fn proved(&self, how: How, key: &str, (single, anime, u): (i64, i64, i64), text: &str, cast: &Cast) -> bool {
        let (early, late) = day(&self.subjects[&single].date).zip(self.aired(anime)).map_or((false, false), |(at, (from, to))| (at < from - 183, at > to + 366));
        // 播完很久才出的，多半是重錄或小鋼珠機台用的
        let how = match how { How::Sure if !late => return true, How::Sure => How::Title, x => x };
        let names: Vec<(String, String)> = self.tracks.get(&single).into_iter().flatten().map(|t| { let n = nfkc(&t.2); (base(&n).map(|b| tkey(&b)).unwrap_or_default(), n) }).collect();
        let plain: HashSet<&str> = names.iter().filter(|x| !ON_AIR.is_match(&x.1)).map(|x| x.0.as_str()).filter(|k| !k.is_empty() && *k != key).collect();
        // 電視版是哪一首
        let (mut own, mut other) = (false, false);
        for (k, n) in names.iter().filter(|x| ON_AIR.is_match(&x.1)) {
            if k == key || tkey(n).contains(key) { own = true } else { other |= plain.contains(k.as_str()) }
        }
        let name = tkey(&self.subjects[&anime].name);
        let head = head_of(&tkey(&series(&self.subjects[&anime].name)));
        // 動畫的別張（原聲集、精選）也收了它；同一張單曲的另一種盤、別的單曲的副歌曲不算
        let again = |o: &i64| *o == single || self.subjects.get(o).is_some_and(|s| tkey(&s.name).contains(key));
        let also = || self.linked.get(&anime).into_iter().flatten().any(|o| !again(o) && { let all: HashSet<String> = self.song_keys(*o).collect(); all.len() > 4 && all.contains(key) });
        // 說明裡有一句說是主題歌，而且那句說的不是另一首、不是別的作品，也不只是說「收錄了主題歌」
        let told = || {
            let theme = |x: &str| THEME.is_match(x) || uses(x).contains(&u);
            let all: Vec<&str> = sentences(text).into_iter().filter(|x| theme(x)).collect();
            let here = |x: &&str| tkey(x).contains(&head);
            let about = |x: &str| { let k = tkey(&x.replace(&self.subjects[&anime].name, "")); plain.iter().any(|p| p.chars().count() > 1 && k.contains(p)) };
            let good = |x: &&str| !COUPLING.is_match(x) && !NOT_ANIME.is_match(x) && !OTHERS.is_match(x) && !(plain.len() > 1 && HOLDS.is_match(x)) && !about(x);
            // 比動畫早半年以上的，說的是別部；別句說的是別的作品的，不知道哪一首是哪一部的
            !early && tkey(text).contains(&head) && all.iter().any(good) && all.iter().all(|x| if here(x) { !about(x) } else { !NOT_ANIME.is_match(x) && !x.contains(['「', '『']) })
        };
        let own_name = || {
            let t = nfkc(&self.subjects[&single].name);
            names.len() <= 4 || ["表題", "タイトル曲", "タイトルチューン"].iter().any(|x| text.contains(x)) || QUOTED.captures_iter(text).any(|c| c[1].trim() == t)
        };
        let album = || text.contains("アルバム") || text.to_lowercase().contains("album");
        match how {
            How::Sure => true,
            How::Title => own || also() || !other && (told() || name.contains(key) || key.contains(&name) || self.chars.get(&anime).is_some_and(|c| cast.out.iter().any(|x| x != key && c.contains(x)))),
            How::Album => own && !other || also() || !other && told() && own_name() && !album(),
            How::Unlisted => own && !other || also(),
        }
    }

    /// 每一首：比對鍵、動畫、種類、單曲。
    fn songs(&self, all: &BTreeMap<i64, BTreeMap<i64, i64>>, cast: &HashMap<i64, Cast>, stop: Stop) -> Result<(Vec<Row>, Names)> {
        let mut out: Vec<Row> = Vec::new();
        let mut names: Names = HashMap::new();
        // （曲名、動畫、種類）→ 標題並列好幾首的單曲，以及並列的另外幾首
        let mut listed: Listed = BTreeMap::new();
        for (single, anime) in all {
            stop()?;
            let s = &self.subjects[single];
            let mut songs: Vec<(String, String)> = Vec::new();
            for t in self.tracks.get(single).into_iter().flatten().filter(|t| t.3 && !NOT_SONG.is_match(&t.2)) {
                if let Some(b) = base(&t.2).map(|b| (tkey(&b), b)).filter(|b| songs.iter().all(|x| x.0 != b.0)) {
                    songs.push(b);
                }
            }
            let title = base(&s.name).unwrap_or_else(|| nfkc(&s.name));
            let more = || self.tracks.get(single).into_iter().flatten().any(|t| t.3 && !tkey(&t.2).contains(&tkey(&title)));
            let is = |k: &str| songs.iter().any(|x| x.0 == k);
            let hit = Some(title.clone()).into_iter().chain(short(&title)).find(|x| is(&tkey(x)));
            let parts: Vec<String> = PARTS.split(&s.name).filter(|x| !x.trim().is_empty()).map(|x| base(x).unwrap_or_else(|| nfkc(x))).collect();
            let mut found: Vec<(String, How, Option<i64>)> = Vec::new();
            if let Some(x) = &hit {
                found.push((x.clone(), match songs.len() { 1 if !more() => How::Sure, 1..=4 => How::Title, _ => How::Album }, None));
            } else if let [(k, x)] = &songs[..] {
                // 「A / B」只登錄了一首的，不知道說的是哪一首
                if parts.len() < 2 && (tkey(&s.name).contains(k.as_str()) || k.contains(&tkey(&title))) {
                    found.push((x.clone(), How::Title, None));
                }
            } else if songs.is_empty() && !title.contains('/') {
                found.push((title.clone(), How::Title, None));
            }
            let text = nfkc(&aliases(&s.infobox).into_iter().chain([s.summary.clone(), s.name.clone()]).collect::<Vec<_>>().join("\n"));
            let lead = hit.as_deref().map(tkey);
            let named: Vec<(String, String)> = if songs.is_empty() && parts.len() > 1 { parts.iter().map(|x| (tkey(x), x.clone())).collect() } else { songs.clone() };
            let heads: Vec<String> = anime.keys().map(|a| head_of(&tkey(&series(&self.subjects[a].name)))).filter(|h| !h.is_empty()).collect();
            // 歌名和動畫同名的，引號裡說的是動畫
            let (told, hint) = self.told(*single, &text, &named.iter().map(|x| x.0.clone()).filter(|k| anime.keys().all(|a| tkey(&self.subjects[a].name) != *k)).collect(), &heads);
            let clear = lead.as_ref().is_some_and(|k| told.contains_key(k));
            let said: BTreeSet<i64> = uses(&text).into_iter().filter(|u| *u != IN).collect();
            // 一張有片頭也有片尾，或說的和關聯不同：不知道標題那一首是哪一種
            let doubt = !clear && !said.is_empty() && (said.len() == 2 && more() || said.len() == 1 && anime.values().all(|v| *v != IN && !said.contains(v)))
                // 或是說明把這個用途寫在另一首上
                || !clear && hint.iter().any(|(k, u)| lead.as_ref() != Some(k) && anime.values().any(|v| u.contains(v)));
            if doubt {
                found.clear();
            }
            for (k, x) in &named {
                let Some(u) = told.get(k).and_then(|u| u.first().copied()) else { continue };
                if lead.as_ref() == Some(k) {
                    // 說明和關聯說的不同
                    if anime.values().all(|v| *v != u) { found.retain(|f| f.2.is_some()) }
                    // 說明就寫著是這一首
                    else { found.iter_mut().filter(|f| f.2.is_none()).for_each(|f| f.1 = How::Sure) }
                } else if songs.len() <= 4 {
                    found.push((x.clone(), How::Sure, Some(u)));
                }
            }
            if found.is_empty() && !doubt && parts.len() > 1 {
                let keys: Vec<String> = parts.iter().map(|x| tkey(x)).collect();
                for (a, u) in anime {
                    for (k, x) in keys.iter().zip(&parts) {
                        names.entry((*single, k.clone())).or_insert_with(|| x.clone());
                        listed.entry((k.clone(), *a, *u)).or_default().push((*single, keys.iter().filter(|x| *x != k).cloned().collect()));
                    }
                }
            }
            if found.is_empty() && !doubt && songs.len() == 2 && parts.len() == 1 {
                found.push((title.clone(), How::Unlisted, None));
            }
            let Some(who) = cast.get(single).filter(|c| !c.out.is_empty() || !c.people.is_empty()) else { continue };
            // 和好幾部動畫有關時，同一張裡的另一首可能才是別部的：只有發行前後剛好在播一部，才認那一部與同系列用途也相同的
            let same = |a: i64, b: i64| anime[&a] == anime[&b] && kin(&self.subjects[&a].name, &self.subjects[&b].name);
            let first = *anime.keys().next().expect("至少一部");
            let mine: HashSet<i64> = if anime.keys().all(|a| same(*a, first)) { anime.keys().copied().collect() } else {
                match self.airing(*single, anime).as_deref() { Some([one]) => anime.keys().copied().filter(|a| same(*a, *one)).collect(), _ => HashSet::new() }
            };
            for (a, u) in anime {
                for (x, how, said) in &found {
                    let u = match said {
                        None if mine.contains(a) => *u,
                        Some(t) if anime.len() == 1 || t == u && anime.values().filter(|v| *v == t).count() == 1 => *t,
                        _ => continue,
                    };
                    for k in BTreeSet::from([tkey(x), tkey(&short(x).unwrap_or_else(|| x.clone()))]).into_iter().filter(|k| !k.is_empty()) {
                        if !WRONG.contains(&(*single, *a, u)) && self.proved(*how, &k, (*single, *a, u), &text, who) {
                            names.insert((*single, k.clone()), x.clone());
                            out.push((k, *a, u, *single));
                        }
                    }
                }
            }
        }
        // 「A / B」和「A / C」兩張都說和同一部動畫有關、用途相同：說的是 A
        for ((k, a, u), l) in listed {
            for (single, rest) in &l {
                let who = |id: &i64| cast.get(id).map(Cast::all).unwrap_or_default();
                if !k.is_empty() && !rest.is_empty() && l.iter().any(|(b, r)| !r.is_empty() && r.is_disjoint(rest) && !who(b).is_disjoint(&who(single))) {
                    out.push((k.clone(), a, u, *single));
                }
            }
        }
        // 兩張說法不同的都不要
        let mut by: HashMap<(&str, i64), Vec<(i64, i64)>> = HashMap::new();
        out.iter().for_each(|r| by.entry((&r.0, r.1)).or_default().push((r.2, r.3)));
        let bad: HashSet<Row> = out.iter().filter(|r| by[&(r.0.as_str(), r.1)].iter().any(|x| x.0 != r.2 && !cast[&x.1].all().is_disjoint(&cast[&r.3].all()))).cloned().collect();
        out.retain(|r| !bad.contains(r) && !self.subjects[&r.1].abroad);
        out.sort_unstable();
        out.dedup();
        Ok((out, names))
    }
}

fn text(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or_default().to_string()
}

/// 標了國家卻沒有日本，或大家標成「国产」的。沒有標的多半是日本的，照算。
fn abroad(v: &Value) -> bool {
    let list = |k: &str| v[k].as_array().into_iter().flatten().filter_map(|t| t.as_str().or(t["name"].as_str())).map(str::to_string).collect::<Vec<_>>();
    let (meta, tags) = (list("meta_tags"), list("tags"));
    let has = |l: &[String], names: &[&str]| l.iter().any(|t| names.contains(&t.as_str()));
    !has(&meta, &["日本"]) && (has(&meta, &["中国", "中国香港", "中国台湾", "韩国", "欧美", "美国", "英国", "法国", "加拿大", "俄罗斯"]) || has(&tags, &["国产", "国产动画", "中国", "中国动画", "国漫"]))
}

/// 還沒有歌的 `to`。
pub(crate) fn blank(to: &Path) -> Result<Connection> {
    let _ = std::fs::remove_file(to);
    let db = Connection::open(to).map_err(err)?;
    db.execute_batch(&format!("PRAGMA journal_mode=OFF; PRAGMA synchronous=OFF; PRAGMA user_version={VERSION};
        CREATE TABLE meta(k TEXT PRIMARY KEY, v TEXT);
        CREATE TABLE work(id INTEGER PRIMARY KEY, title TEXT NOT NULL, year INTEGER);
        CREATE TABLE single(id INTEGER PRIMARY KEY, year INTEGER NOT NULL, who TEXT NOT NULL);
        CREATE TABLE song(key TEXT NOT NULL, work INTEGER NOT NULL, use INTEGER NOT NULL, single INTEGER NOT NULL);
        CREATE TABLE label(single INTEGER NOT NULL, key TEXT NOT NULL, title TEXT NOT NULL, artist TEXT NOT NULL, disc TEXT NOT NULL, PRIMARY KEY(single,key)) WITHOUT ROWID;
        CREATE TABLE air(work INTEGER PRIMARY KEY, day INTEGER NOT NULL);")).map_err(err)?;
    Ok(db)
}

/// 從下載的整包做出 `to`，回傳有幾首。
pub fn build(zip: &Path, to: &Path, stop: &dyn Fn() -> Result<()>) -> Result<usize> {
    let mut n = 0usize;
    let mut halt = || { n += 1; if n.is_multiple_of(4096) { stop() } else { Ok(()) } };
    let mut links: Vec<(i64, i64, i64)> = Vec::new();
    for r in rows(zip, "subject-relations.jsonlines")? {
        let r = r?;
        halt()?;
        let n = |k: &str| r[k].as_i64().ok_or("匯出的格式不同");
        if let t @ 3000..=3999 = n("relation_type")? {
            links.push((n("subject_id")?, t, n("related_subject_id")?));
        }
    }
    let songs: HashSet<i64> = links.iter().filter(|l| (OP..=IN).contains(&l.1)).flat_map(|l| [l.0, l.2]).collect();
    let near: HashSet<i64> = links.iter().filter(|l| songs.contains(&l.0) || songs.contains(&l.2)).flat_map(|l| [l.0, l.2]).collect();
    let (mut anime, mut music): (HashSet<i64>, HashSet<i64>) = Default::default();
    let mut d = Dump { subjects: HashMap::new(), tracks: HashMap::new(), linked: HashMap::new(), chars: HashMap::new() };
    for l in lines(zip, "subject.jsonlines")? {
        let l = l?;
        halt()?;
        let Some((id, kind)) = ids(&l).filter(|x| near.contains(&x.0) && matches!(x.1, 2 | 3)) else { continue };
        if kind == 2 { anime.insert(id) } else { music.insert(id) };
        if songs.contains(&id) {
            let v: Value = serde_json::from_str(&l).map_err(err)?;
            d.subjects.insert(id, Subject { name: text(&v, "name").trim().to_string(), date: text(&v, "date"), platform: v["platform"].as_i64().unwrap_or(0), infobox: text(&v, "infobox"), summary: if kind == 3 { text(&v, "summary") } else { String::new() }, abroad: kind == 2 && abroad(&v) });
        }
    }
    // 單曲 → 動畫 → 種類。兩個方向都有寫，說法不同的不要
    let mut all: BTreeMap<i64, BTreeMap<i64, i64>> = BTreeMap::new();
    let mut odd: HashSet<(i64, i64)> = HashSet::new();
    let mut linked: HashMap<i64, BTreeSet<i64>> = HashMap::new();
    for (a, t, b) in links {
        let (a, b) = if anime.contains(&a) && music.contains(&b) { (a, b) } else if anime.contains(&b) && music.contains(&a) { (b, a) } else { continue };
        linked.entry(a).or_default().insert(b);
        if (OP..=IN).contains(&t) && *all.entry(b).or_default().entry(a).or_insert(t) != t {
            odd.insert((b, a));
        }
    }
    all.iter_mut().for_each(|(b, l)| l.retain(|a, _| !odd.contains(&(*b, *a))));
    all.retain(|_, l| !l.is_empty());
    d.linked = linked.into_iter().filter(|x| songs.contains(&x.0)).map(|(a, l)| (a, l.into_iter().collect())).collect();
    let want: HashSet<i64> = d.linked.values().flatten().copied().collect();
    for l in lines(zip, "episode.jsonlines")? {
        let l = l?;
        halt()?;
        // 引號在內容裡會寫成 \"，所以找得到的一定是欄位
        let id = l.rsplit_once("\"subject_id\":").map(|x| x.1.bytes().take_while(u8::is_ascii_digit).fold(0i64, |n, b| n.saturating_mul(10).saturating_add(i64::from(b - b'0'))));
        if id.is_some_and(|i| want.contains(&i)) {
            let v: Value = serde_json::from_str(&l).map_err(err)?;
            d.tracks.entry(id.unwrap_or_default()).or_default().push((v["disc"].as_f64().unwrap_or(0.0), v["sort"].as_f64().unwrap_or(0.0), text(&v, "name"), v["type"] == 0));
        }
    }
    d.tracks.values_mut().for_each(|t| t.sort_by(|a, b| (a.0, a.1).partial_cmp(&(b.0, b.1)).unwrap_or(std::cmp::Ordering::Equal)));
    // 演出的人：艺术家、声乐、客串
    let mut sung: HashMap<i64, Vec<i64>> = HashMap::new();
    for r in rows(zip, "subject-persons.jsonlines")? {
        let r = r?;
        halt()?;
        if let (Some(p), Some(s), Some(3001 | 3015 | 3019)) = (r["person_id"].as_i64(), r["subject_id"].as_i64(), r["position"].as_i64()) {
            if all.contains_key(&s) {
                let l = sung.entry(s).or_default();
                if !l.contains(&p) { l.push(p) }
            }
        }
    }
    let singers: HashSet<i64> = sung.values().flatten().copied().collect();
    let mut people: HashMap<i64, BTreeSet<String>> = HashMap::new();
    for l in lines(zip, "person.jsonlines")? {
        let l = l?;
        halt()?;
        if let Some((id, _)) = ids(&l).filter(|x| singers.contains(&x.0)) {
            let v: Value = serde_json::from_str(&l).map_err(err)?;
            people.insert(id, spelled(&text(&v, "name"), &text(&v, "infobox")));
        }
    }
    let mut roles: HashMap<i64, Vec<i64>> = HashMap::new();
    for r in rows(zip, "person-characters.jsonlines")? {
        let r = r?;
        halt()?;
        if let (Some(c), Some(s)) = (r["character_id"].as_i64(), r["subject_id"].as_i64().filter(|s| songs.contains(s) && anime.contains(s))) {
            roles.entry(c).or_default().push(s);
        }
    }
    for l in lines(zip, "character.jsonlines")? {
        let l = l?;
        halt()?;
        let Some(on) = ids(&l).and_then(|x| roles.get(&x.0)) else { continue };
        let name = soft(&text(&serde_json::from_str(&l).map_err(err)?, "name"));
        on.iter().for_each(|a| { d.chars.entry(*a).or_default().insert(name.clone()); });
    }
    let cast: HashMap<i64, Cast> = all.keys().map(|id| {
        let s = &d.subjects[id];
        let [out, inner] = ARTIST.captures(&s.infobox).map(|c| who(&c[1])).unwrap_or_default();
        (*id, Cast { year: s.date.get(..4).and_then(|y| y.parse().ok()).unwrap_or(0), out, inner, people: sung.get(id).into_iter().flatten().filter_map(|p| people.get(p).cloned()).collect() })
    }).collect();
    let (found, names) = d.songs(&all, &cast, stop)?;

    let mut db = blank(to)?;
    let tx = db.transaction().map_err(err)?;
    for (k, a, u, s) in &found {
        let w = &d.subjects[a];
        let c = &cast[s];
        tx.prepare_cached("INSERT INTO song VALUES(?,?,?,?)").and_then(|mut q| q.execute(params![k, a, u - OP, s])).map_err(err)?;
        tx.prepare_cached("INSERT OR IGNORE INTO work VALUES(?,?,?)").and_then(|mut q| q.execute(params![a, w.name, w.date.get(..4).and_then(|y| y.parse::<i64>().ok())])).map_err(err)?;
        if let Some(d) = date(&w.date) {
            tx.prepare_cached("INSERT OR IGNORE INTO air VALUES(?,?)").and_then(|mut q| q.execute(params![a, d])).map_err(err)?;
        }
        tx.prepare_cached("INSERT OR IGNORE INTO single VALUES(?,?,?)").and_then(|mut q| q.execute(params![s, c.year, json!([c.out, c.inner, c.people]).to_string()])).map_err(err)?;
        let one = &d.subjects[s];
        let artist = ARTIST.captures(&one.infobox).map(|c| c[1].trim().to_string()).unwrap_or_default();
        tx.prepare_cached("INSERT OR IGNORE INTO label VALUES(?,?,?,?,?)").and_then(|mut q| q.execute(params![s, k, names.get(&(*s, k.clone())).unwrap_or(k), artist, one.name])).map_err(err)?;
    }
    tx.commit().map_err(err)?;
    db.close().map_err(|e| err(e.1))?;
    Ok(found.iter().map(|r| (&r.0, r.3)).collect::<HashSet<_>>().len())
}

// ---------- 對到音樂庫 ----------

/// 讀進記憶體的 `songs.db`，對完就丟。
pub struct Book {
    songs: HashMap<String, Vec<(i64, i64, i64)>>,
    works: HashMap<i64, (String, Option<i64>)>,
    singles: HashMap<i64, Cast>,
    /// 每個歌名的前兩個字：五萬首大多看到這裡就知道不是
    heads: HashSet<String>,
}

/// 比對鍵的前兩個字。標示只會在後面，拿掉了也不影響；看不夠的是 `None`。
fn head(title: &str) -> Option<String> {
    let k = tkey(&title.chars().take(12).collect::<String>());
    (k.chars().count() >= 4).then(|| k.chars().take(2).collect())
}

/// 一首歌屬於哪部：名稱、年份、種類（0 片頭、1 片尾、2 插入）。
pub type Use<'a> = (&'a str, Option<i64>, i64);

fn open(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    let v: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if v == VERSION { Ok(db) } else { Err(rusqlite::Error::InvalidQuery) }
}

/// 有幾首，以及是哪一份匯出做的。舊版、壞掉的當成沒有。
pub(crate) fn about(path: &Path) -> Option<(i64, String)> {
    if !path.exists() {
        return None;
    }
    open(path).and_then(|db| db.query_row("SELECT (SELECT COUNT(DISTINCT key||single) FROM song),(SELECT v FROM meta WHERE k='sum')", [], |r| Ok((r.get(0)?, r.get(1)?)))).ok()
}

/// 有沒有歌名原本的寫法：0.11 以前整理的只有比對鍵，照用；再下載一次就會補上。
pub(crate) fn named(path: &Path) -> bool {
    open(path).is_ok_and(|db| db.query_row("SELECT 1 FROM sqlite_master WHERE name='label'", [], |_| Ok(())).is_ok())
}

/// 每部動畫的名稱、年份、哪一天開播。0.11 以前整理的沒有，是 `None`；再下載一次就會補上。
pub(crate) fn aired(path: &Path) -> Result<Option<Vec<(String, i64, i64)>>> {
    if !path.exists() {
        return Ok(None);
    }
    let Ok(db) = open(path) else { return Ok(None) };
    let Ok(mut q) = db.prepare("SELECT w.title,w.year,a.day FROM air a JOIN work w ON w.id=a.work WHERE w.year IS NOT NULL") else { return Ok(None) };
    let r = q.query_map([], |r| r.try_into()).map_err(err)?.collect::<rusqlite::Result<_>>();
    r.map(Some).map_err(err)
}

pub(crate) fn seal(path: &Path, sum: &str) -> Result<()> {
    let db = Connection::open(path).map_err(err)?;
    db.execute("INSERT INTO meta VALUES('sum',?)", [sum]).map_err(err)?;
    db.close().map_err(|e| err(e.1))
}

impl Book {
    pub fn read(path: &Path) -> Result<Self> {
        let db = open(path).map_err(err)?;
        let mut me = Self { songs: HashMap::new(), works: HashMap::new(), singles: HashMap::new(), heads: HashSet::new() };
        let mut q = db.prepare("SELECT key,work,use,single FROM song").map_err(err)?;
        for r in q.query_map([], |r| Ok((r.get::<_, String>(0)?, (r.get(1)?, r.get(2)?, r.get(3)?)))).map_err(err)? {
            let (k, x) = r.map_err(err)?;
            me.heads.insert(k.chars().take(2).collect());
            me.songs.entry(k).or_default().push(x);
        }
        let mut q = db.prepare("SELECT id,title,year FROM work").map_err(err)?;
        me.works = q.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?)))).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
        let mut q = db.prepare("SELECT id,year,who FROM single").map_err(err)?;
        for r in q.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?))).map_err(err)? {
            let (id, year, cast) = r.map_err(err)?;
            let (out, inner, people) = serde_json::from_str(&cast).map_err(err)?;
            me.singles.insert(id, Cast { year, out, inner, people });
        }
        Ok(me)
    }

    /// `year` 是專輯的年份：比那張單曲早一年以上的是別首。現場、伴奏專輯裡的不算。
    pub fn find(&self, title: &str, artist: &str, album: &str, year: Option<i64>) -> Vec<Use<'_>> {
        if head(title).is_some_and(|h| !self.heads.contains(&h)) {
            return Vec::new();
        }
        let Some(all) = base(title).and_then(|t| self.songs.get(&tkey(&t))) else { return Vec::new() };
        if OTHER_ALBUM.is_match(&nfkc(album).replace("ラブライブ", "")) {
            return Vec::new();
        }
        let tag = who(artist);
        // 「A & B」裡有一個不認得的，是 A 和別人另外合唱的；「A、B」「A/B」與兩個值（A, B）也一樣
        let duet = artist.contains(['&', '＆', '×', '、', '，', ',', '/', '／', ';', '+', '＋']) && tag[0].len() > 1;
        let mut out: Vec<Use> = Vec::new();
        for (work, u, single) in all {
            let Some((c, w)) = self.singles.get(single).zip(self.works.get(work)) else { continue };
            let x = (w.0.as_str(), w.1, *u);
            if duet && c.out.len() == 1 && c.inner.is_empty() && { let all = c.all(); tag[0].iter().any(|x| !all.contains(x.as_str())) } {
                continue;
            }
            if c.is(&tag) && !year.is_some_and(|y| y > 1900 && c.year > 0 && y < c.year - 1) && !out.contains(&x) {
                out.push(x);
            }
        }
        out
    }
}

/// 一部動畫的一首主題歌，好幾張單曲都收的算同一首。
pub(crate) struct Known {
    /// 哪一部：編號、名稱、年份
    pub work: (i64, String, Option<i64>),
    /// 比對鍵，有副標題的兩種都有
    pub keys: Vec<String>,
    /// 原本的寫法、演出者、收錄在哪一張；舊的檔案沒有
    pub title: Option<String>,
    pub artist: String,
    pub disc: String,
    /// 最早那一張的年份，不知道的是 0
    pub year: i64,
    pub uses: Vec<i64>,
    casts: Vec<Cast>,
}

impl Known {
    /// 演出的人的各種寫法。
    pub fn who(&self) -> HashSet<&str> {
        self.casts.iter().flat_map(Cast::all).collect()
    }

    /// 寫在前面的那幾位。
    pub fn main(&self) -> BTreeSet<&str> {
        self.casts.iter().flat_map(|c| &c.out).map(String::as_str).collect()
    }

    /// 標籤寫的是不是他們，規則和對主題歌的相同。
    pub fn sung(&self, artist: &str) -> bool {
        let tag = who(artist);
        self.casts.iter().any(|c| c.is(&tag))
    }

    /// 這張專輯裡的會不會是動畫用的那個錄音：現場、伴奏，與比單曲早一年以上的都不是。
    pub fn on(&self, album: &str, year: i64) -> bool {
        !OTHER_ALBUM.is_match(&nfkc(album).replace("ラブライブ", "")) && !(year > 1900 && self.year > 0 && year < self.year - 1)
    }
}

/// `songs.db` 裡的每一首，照作品、用途排。
pub(crate) fn known(path: &Path) -> Result<Vec<Known>> {
    let book = Book::read(path)?;
    let mut labels: HashMap<(i64, String), (String, String, String)> = HashMap::new();
    if named(path) {
        let db = open(path).map_err(err)?;
        let mut q = db.prepare("SELECT single,key,title,artist,disc FROM label").map_err(err)?;
        for r in q.query_map([], |r| Ok(((r.get(0)?, r.get(1)?), (r.get(2)?, r.get(3)?, r.get(4)?)))).map_err(err)? {
            let (k, v) = r.map_err(err)?;
            labels.insert(k, v);
        }
    }
    // 作品 → （比對鍵、單曲、種類）；長的在前，去掉副標題的才接得上
    let mut by: BTreeMap<i64, Vec<(&String, i64, i64)>> = BTreeMap::new();
    for (k, l) in &book.songs {
        l.iter().for_each(|(w, u, s)| by.entry(*w).or_default().push((k, *s, *u)));
    }
    // 有原本寫法的，歌名相同才是同一首的兩種鍵；同名但唱的人不同的分開
    let alike = |s: i64, a: &str, b: &str| match (labels.get(&(s, a.to_string())), labels.get(&(s, b.to_string()))) { (Some(a), Some(b)) => a.0 == b.0, _ => true };
    let shared = |a: &BTreeSet<i64>, b: i64| book.singles.get(&b).is_none_or(|b| { let b = b.all(); b.is_empty() || a.iter().filter_map(|a| book.singles.get(a)).any(|a| { let a = a.all(); a.is_empty() || !a.is_disjoint(&b) }) });
    let mut out = Vec::new();
    for (w, mut l) in by {
        let Some((title, year)) = book.works.get(&w) else { continue };
        l.sort_by_key(|x| (std::cmp::Reverse(x.0.chars().count()), x.0, x.1, x.2));
        let mut mine: Vec<(Vec<String>, BTreeSet<i64>, BTreeSet<i64>)> = Vec::new();
        for (k, s, u) in l {
            let at = mine.iter().position(|m| m.0.contains(k) && shared(&m.1, s) || m.1.contains(&s) && m.2.contains(&u) && m.0.iter().any(|x| x.starts_with(k.as_str()) && alike(s, x, k)));
            let i = at.unwrap_or_else(|| { mine.push(Default::default()); mine.len() - 1 });
            if !mine[i].0.contains(k) { mine[i].0.push(k.clone()) }
            mine[i].1.insert(s);
            mine[i].2.insert(u);
        }
        for (keys, singles, uses) in mine {
            let of = |s: &i64| book.singles.get(s).map_or(0, |c| c.year);
            let first = singles.iter().copied().min_by_key(|s| (of(s) == 0, of(s), *s)).unwrap_or_default();
            let (title_of, artist, disc) = keys.iter().find_map(|k| labels.get(&(first, k.clone()))).cloned().map_or((None, String::new(), String::new()), |x| (Some(x.0), x.1, x.2));
            out.push(Known { work: (w, title.clone(), *year), keys, title: title_of, artist, disc, year: of(&first), uses: uses.into_iter().collect(), casts: singles.iter().filter_map(|s| book.singles.get(s).cloned()).collect() });
        }
    }
    out.sort_by(|a, b| (a.work.2.unwrap_or(9999), a.work.0, &a.uses, a.year, &a.keys).cmp(&(b.work.2.unwrap_or(9999), b.work.0, &b.uses, b.year, &b.keys)));
    Ok(out)
}

/// 第幾季的字樣拿掉，才會和專輯認出來的是同一部。「劇場版 X」也一樣。
pub(crate) fn series(title: &str) -> String {
    rule!(SEASON, r"(?i)^(.*\S)[\s(（~～]*(?:第\s*[0-9０-９一二三四五六七八九十]+\s*(?:期|シーズン|クール|季|シリーズ)|[0-9０-９]+(?:st|nd|rd|th)\s*season|(?:the\s+)?final\s*season|season\s*[0-9]+|シーズン\s*[0-9０-９]+|\s[0-9０-９]+期|(?:first|second|third)\s+season)[\s)）~～]*$");
    rule!(LEAD, r"^(?:劇場版|映画|TVアニメ)\s+");
    let mut t = LEAD.replace(title.trim(), "").trim().to_string();
    while let Some(x) = SEASON.captures(&t).map(|c| c[1].trim_matches(|c: char| is_space(c) || "(（".contains(c)).to_string()).filter(|x| tkey(x).chars().count() >= 2) {
        t = x;
    }
    if tkey(&t).chars().count() >= 2 { t } else { title.trim().to_string() }
}

/// 重新對一次音樂庫，把結果寫進 `x_song`；`path` 沒有檔案就是清空。使用者拿掉的不列。回傳有沒有變。
pub(crate) fn refresh(path: &Path, on: bool, db: &crate::db::Db, store: &super::store::Store) -> Result<bool> {
    let book = if on && path.exists() {
        Book::read(path).map_err(|e| crate::log(&format!("離線的歌曲資料壞了，不再使用：{e}"))).ok()
    } else {
        None
    };
    // 路徑、歌名、演出者、作品的鍵、名稱、年份、種類、那一季的全名
    type New = (String, String, String, String, String, Option<i64>, i64, String);
    let mut new: Vec<New> = Vec::new();
    if let Some(book) = &book {
        db.read(|db| {
            let own: HashMap<String, String> = super::view::works(db)?.into_iter().map(|w| (w.0, w.1)).collect();
            let gone = dropped(db)?;
            // 五萬首裡只有幾百種歌名對得上，先看歌名
            let mut q = db.prepare("SELECT t.path,t.title,COALESCE(t.artist,''),a.year,COALESCE(t.dur,0),a.title FROM tracks t JOIN albums a ON a.id=t.album_id").map_err(err)?;
            let mut rows = q.query([]).map_err(err)?;
            while let Some(r) = rows.next().map_err(err)? {
                let s = |i: usize| r.get_ref(i).ok().and_then(|x| x.as_str().ok()).unwrap_or_default();
                let (title, artist) = (s(1), s(2));
                let mut mine: Vec<New> = Vec::new();
                for (name, year, u) in book.find(title, artist, s(5), r.get(3).map_err(err)?) {
                    let (all, full) = (tkey(name), name.to_string());
                    let (key, name) = match own.get(&all) {
                        Some(n) => (all, n.clone()),
                        None => { let n = series(name); let k = tkey(&n); let n = own.get(&k).cloned().unwrap_or(n); (k, n) }
                    };
                    if let Some(x) = mine.iter_mut().find(|x| x.3 == key && x.6 == u) {
                        x.5 = x.5.into_iter().chain(year).min();
                        // 好幾季都用，就只寫系列的名稱
                        if x.7 != full { x.7 = x.4.clone() }
                    } else {
                        mine.push((s(0).to_string(), title.to_string(), artist.to_string(), key, name, year, u, full));
                    }
                }
                if !mine.is_empty() {
                    if let Some(no) = gone.get(&super::local::song_key(title, artist, r.get(4).map_err(err)?)) {
                        // 後來有了那一季的專輯，鍵會換，名稱還是同一個；拿掉時只寫系列名稱的，每一季都算
                        mine.retain(|x| !no.iter().any(|w| w.0 == x.3 || w.1 == x.7 || w.0 == tkey(&series(&x.7))));
                    }
                    new.append(&mut mine);
                }
            }
            Ok(())
        })?;
    }
    new.sort_unstable();
    store.with(|x| {
        let old: Vec<New> = x.prepare("SELECT path,title,artist,key,name,year,use,whole FROM x_song ORDER BY 1,2,3,4,5,6,7,8")?.query_map([], |r| r.try_into())?.collect::<rusqlite::Result<_>>()?;
        if old == new {
            return Ok(false);
        }
        let tx = rusqlite::Transaction::new_unchecked(x, rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM x_song", [])?;
        let mut q = tx.prepare("INSERT OR IGNORE INTO x_song(path,title,artist,key,name,year,use,whole) VALUES(?,?,?,?,?,?,?,?)")?;
        for n in &new {
            q.execute(params![n.0, n.1, n.2, n.3, n.4, n.5, n.6, n.7])?;
        }
        drop(q);
        tx.commit()?;
        Ok(true)
    })
}

/// 上次對的時候：規則、哪一份資料、有幾首歌、對到幾筆，以及拿來比對的標籤與使用者拿掉的。都沒變就不必在每次開啟時重新對。
/// 只看數量不夠：在別的版本更正過、還原了備份，數量常常一樣。
pub(crate) fn stamp(path: &Path, on: bool, db: &crate::db::Db) -> Result<String> {
    let sum = about(path).filter(|_| on).map(|x| x.1).unwrap_or_default();
    db.read(|db| {
        let n: String = db.query_row("SELECT (SELECT COUNT(*) FROM tracks)||' '||(SELECT COUNT(*) FROM x_song)", [], |r| r.get(0)).map_err(err)?;
        let mut h = DefaultHasher::new();
        // 沒有資料可以對的不必看
        if !sum.is_empty() {
            for (sql, n) in [("SELECT t.path,t.title,t.artist,a.title,a.year||'' FROM tracks t JOIN albums a ON a.id=t.album_id ORDER BY t.id", 5), ("SELECT key,data FROM x_item WHERE kind='song' ORDER BY key", 2)] {
                let mut q = db.prepare(sql).map_err(err)?;
                let mut rows = q.query([]).map_err(err)?;
                while let Some(r) = rows.next().map_err(err)? {
                    (0..n).for_each(|i| r.get_ref(i).ok().and_then(|x| x.as_str().ok()).hash(&mut h));
                }
            }
        }
        Ok(format!("{VERSION} {sum} {n} {:x}", h.finish()))
    })
}

/// 使用者拿掉的：歌的鍵 → 作品的鍵與名稱。
pub(super) fn dropped(db: &Connection) -> Result<HashMap<String, Vec<(String, String)>>> {
    let mut q = db.prepare_cached("SELECT key,data FROM x_item WHERE kind='song' AND by='user'").map_err(err)?;
    let r = q.query_map([], |r| Ok((r.get(0)?, serde_json::from_str(&r.get::<_, String>(1)?).unwrap_or_default()))).map_err(err)?.collect::<rusqlite::Result<_>>();
    r.map_err(err)
}

/// 一首歌和一部作品。標籤改過、還沒重新對的不算。
pub struct Theme {
    pub id: i64,
    pub album: i64,
    pub key: String,
    pub name: String,
    /// 哪一季、是不是劇場版都寫出來的名稱；好幾季都用的是系列的名稱
    pub full: String,
    pub year: Option<i64>,
    pub uses: Vec<i64>,
}

/// 對到的每一首；`of` 限定條件，例如 `t.album_id=?`。
pub fn themes(db: &Connection, of: &str, arg: &[&dyn rusqlite::ToSql]) -> Result<Vec<Theme>> {
    let mut q = db.prepare_cached(&format!("SELECT t.id,t.album_id,x.key,x.name,x.year,x.use,x.whole FROM x_song x JOIN tracks t ON t.path=x.path AND t.title=x.title AND COALESCE(t.artist,'')=x.artist WHERE {of} ORDER BY t.id,x.key,x.use")).map_err(err)?;
    let mut rows = q.query(arg).map_err(err)?;
    let mut out: Vec<Theme> = Vec::new();
    while let Some(r) = rows.next().map_err(err)? {
        let (id, album, key, name, year, u, full): (i64, i64, String, String, Option<i64>, i64, String) = r.try_into().map_err(err)?;
        match out.last_mut().filter(|x| x.id == id && x.key == key) {
            Some(x) => { x.uses.push(u); x.year = x.year.into_iter().chain(year).min(); if x.full != full { x.full = x.name.clone() } }
            None => out.push(Theme { id, album, key, name, full, year, uses: vec![u] }),
        }
    }
    Ok(out)
}

/// 給畫面的：歌 → 作品與種類，以及使用者拿掉的。使用者說不要配對的作品不列。
pub(crate) fn marks(db: &Connection, of: &str, arg: &[&dyn rusqlite::ToSql]) -> Result<Value> {
    let mut out: Vec<Value> = Vec::new();
    for t in themes(db, of, arg)? {
        if super::store::get(db, "work", &t.key)?.is_none_or(|x| x.state != "off") {
            out.push(json!({"id": t.id, "key": t.key, "title": t.full, "uses": t.uses}));
        }
    }
    Ok(json!(out))
}

/// 這幾張專輯（JSON）裡使用者拿掉過配對的歌。
pub(crate) fn taken(db: &Connection, albums: &str) -> Result<Value> {
    let gone = dropped(db)?;
    if gone.is_empty() {
        return Ok(json!([]));
    }
    let mut q = db.prepare_cached("SELECT id,title,COALESCE(artist,''),COALESCE(dur,0) FROM tracks WHERE album_id IN (SELECT value FROM json_each(?))").map_err(err)?;
    let all: Vec<(i64, String, String, f64)> = q.query_map([albums], |r| r.try_into()).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
    Ok(all.into_iter().flat_map(|(id, t, a, d)| gone.get(&super::local::song_key(&t, &a, d)).into_iter().flatten().map(move |w| json!({"id": id, "key": w.0, "title": w.1}))).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 沒標國家的照算；標了別國、沒標日本的不算。
    #[test]
    fn only_japanese_shows_count() {
        let is = |meta: &[&str], tag: &[&str]| abroad(&json!({"meta_tags": meta, "tags": tag.iter().map(|t| json!({"name": t, "count": 9})).collect::<Vec<_>>()}));
        assert!(!is(&["TV", "日本"], &[]) && !is(&["TV"], &["2001"]) && !is(&["欧美", "日本"], &[]) && !is(&["日本"], &["中国"]) && !abroad(&json!({})));
        assert!(is(&["TV", "中国"], &[]) && is(&["美国"], &["2015"]) && is(&["奇幻"], &["国产"]));
    }
}
