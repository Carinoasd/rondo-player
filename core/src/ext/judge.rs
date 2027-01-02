//! 保守的比對：寧可不套用，也不要配錯。全部是純函式，不連線也不碰資料庫。
use crate::names;
use crate::text::norm;
use regex::Regex;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;

/// 比對用的鍵：只留文字與數字，`「けいおん！」` 和 `けいおん` 相同。
pub fn tkey(s: &str) -> String {
    if s.chars().all(easy) {
        return s.chars().filter(|c| c.is_alphanumeric()).map(|c| c.to_ascii_lowercase()).collect();
    }
    norm(s).chars().filter(|c| c.is_alphanumeric()).collect()
}

/// 統一寫法時（NFKC、NFKD、不分大小寫）只有英文字母會變，或是一定會被丟掉的符號。整串都是這種字時不必一個一個查表，快好幾倍。
pub(crate) fn easy(c: char) -> bool {
    c.is_ascii() || matches!(c, '\u{3041}'..='\u{3096}' | '\u{30a1}'..='\u{30fc}' | '\u{4e00}'..='\u{9fff}' | '々' | '\u{3000}'..='\u{3002}' | '「'..='】' | '〜' | '！' | '？' | '（' | '）' | '～' | '♪' | '☆' | '★')
}

/// 名稱裡可不可能有這個鍵：只看其中一個字，比整串換成鍵再找快幾十倍。有的時候不一定真的有，沒有就一定沒有。
pub fn may_have(title: &str, key: &str) -> bool {
    let Some(one) = key.chars().find(|c| !c.is_ascii()).or(key.chars().next()) else { return true };
    title.chars().any(|c| match c {
        'A'..='Z' | 'a'..='z' | '0'..='9' => c.to_ascii_lowercase() == one,
        // 全形的英文與數字
        '\u{ff01}'..='\u{ff5e}' => char::from_u32(c as u32 - 0xfee0).is_some_and(|c| c.to_ascii_lowercase() == one),
        '\u{3041}'..='\u{3096}' | '\u{30a1}'..='\u{30fe}' | '\u{3400}'..='\u{9fff}' | '々' | '〆' | '〇' => c == one,
        // 其他的字換成鍵可能變成別的字（Ⅱ、㈱、半形的片假名、分開寫的濁點），當作可能有
        c => !c.is_ascii() && !matches!(c, '\u{3000}'..='\u{3020}' | '\u{2010}'..='\u{2027}' | '・'),
    })
}

/// 品番：去掉連字號與空白；`LACA-9001~2` 取第一個。號碼裡的點留著，`8.550844` 不是 `8`；`HMC 901234.35` 的點後面是第二片，不算。
pub fn catalog(s: &str) -> String {
    static FIRST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z]+[a-z0-9]*-?\d+(?:\.\d{3,})*|^[a-z]+\.\d+|^\d+(?:\.\d{3,})+|^[a-z0-9-]+").expect("內建的規則"));
    let s = norm(s);
    let t = FIRST.find(&s).map(|m| m.as_str().replace('-', "")).unwrap_or_default();
    match t.split_once('.') {
        // 前後一樣長的是範圍：「SRCL-11234.11235」；「HMU 907.123」是一個號碼
        Some((a, b)) if b.len() > 3 && a.bytes().rev().take_while(u8::is_ascii_digit).count() == b.len() => a.into(),
        _ => t,
    }
}

/// 0 到 1 的相似度。
pub fn alike(a: &str, b: &str) -> f64 {
    let (a, b): (Vec<char>, Vec<char>) = (tkey(a).chars().collect(), tkey(b).chars().collect());
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    if a == b {
        return 1.0;
    }
    let pairs = |x: &[char]| x.windows(2).map(|w| (w[0], w[1])).collect::<Vec<_>>();
    let (x, mut y) = (pairs(&a), pairs(&b));
    let total = x.len() + y.len();
    if total == 0 {
        return 0.0;
    }
    let same = x.iter().filter(|p| y.iter().position(|q| q == *p).map(|i| y.swap_remove(i)).is_some()).count();
    2.0 * same as f64 / total as f64
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

pub fn list<'a>(v: &'a Value, k: &str) -> impl Iterator<Item = &'a Value> {
    v[k].as_array().into_iter().flatten()
}

// ---------- 專輯 ----------

#[derive(Clone, Debug, Default)]
pub struct Album {
    pub id: i64,
    pub key: String,
    pub title: String,
    /// 名稱來自 tag，不是資料夾名
    pub named: bool,
    pub artist: String,
    /// 專輯與曲目上所有人名的鍵
    pub names: HashSet<String>,
    /// 其中掛名演出的
    pub players: HashSet<String>,
    pub year: Option<i64>,
    pub catalog: String,
    /// tag 裡的 MusicBrainz 發行編號（各曲一致時才有）
    pub mbid: Option<String>,
    pub tracks: Vec<(String, f64)>,
    /// 分成幾片
    pub discs: usize,
    /// 最大的曲目號碼；只有其中幾首時，看得出本來是一整張
    pub last: i64,
    pub cover: bool,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Verdict {
    pub ok: bool,
    /// 確定就是這個版本；否則只有「同一張專輯」是確定的
    pub edition: bool,
    pub score: f64,
    /// 名稱都相同，只是不知道是誰演奏的，也看不出是別人。以前配到的這種不要丟掉
    pub unsure: bool,
}

/// 影像光碟：DVD、藍光這些。
pub(super) fn is_video(m: &Value) -> bool {
    let f = s(m, "format").to_ascii_lowercase();
    f != "dvd-audio" && ["dvd", "blu-ray", "hd-dvd", "vhs", "vcd", "svcd", "laserdisc"].iter().any(|x| f.starts_with(x))
}

/// 要拿來比的光碟。附 DVD 或藍光的版本，轉成音檔的通常只有 CD，曲數不合時不算影像光碟。
fn discs(r: &Value, n: usize) -> Vec<&Value> {
    let all: Vec<&Value> = list(r, "media").collect();
    let count = |l: &[&Value]| l.iter().map(|m| m["track-count"].as_u64().unwrap_or_else(|| list(m, "tracks").count() as u64)).sum::<u64>() as usize;
    if count(&all) != n {
        let audio: Vec<&Value> = all.iter().copied().filter(|m| !is_video(m)).collect();
        if count(&audio) == n {
            return audio;
        }
    }
    all
}

/// 每一軌：曲名、秒數（0 表示不知道）。
fn release_tracks(r: &Value, n: usize) -> Vec<(&str, f64)> {
    discs(r, n).into_iter().flat_map(|m| list(m, "tracks")).map(|t| (s(t, "title"), t["length"].as_f64().or(t["recording"]["length"].as_f64()).unwrap_or(0.0) / 1000.0)).collect()
}

pub fn track_count(r: &Value) -> usize {
    r["track-count"].as_u64().unwrap_or_else(|| list(r, "media").filter_map(|m| m["track-count"].as_u64()).sum()) as usize
}

fn same_count(r: &Value, n: usize) -> bool {
    track_count(r) == n || discs(r, n).iter().filter_map(|m| m["track-count"].as_u64()).sum::<u64>() as usize == n
}

/// 搜尋結果裡和這張專輯沾得上邊的；留給使用者選。
pub fn near(a: &Album, r: &Value) -> bool {
    same_catalog(a, r) || alike(&a.title, s(r, "title")) >= 0.5
}

fn same_catalog(a: &Album, r: &Value) -> bool {
    let mine = a.catalog.replace('.', "");
    !mine.is_empty() && list(r, "label-info").any(|l| catalog(s(l, "catalog-number")).replace('.', "") == mine)
}

/// 只看搜尋結果的欄位，決定值不值得查完整內容。
pub fn worth(a: &Album, r: &Value) -> f64 {
    let (cat, t) = (same_catalog(a, r), alike(&a.title, s(r, "title")));
    if !same_count(r, a.tracks.len()) || (t < 0.5 && !cat) {
        return 0.0;
    }
    let year = s(r, "date").get(..4).and_then(|y| y.parse::<i64>().ok());
    t + cat as i32 as f64 * 2.0 + (year.is_some() && year == a.year) as i32 as f64 * 0.3 + (s(r, "country") == "JP") as i32 as f64 * 0.05
}

/// 古典的作曲家，寫成「Beethoven, Ludwig van」或「Ludwig van Beethoven」。同一首曲子有很多人演奏，曲名又都一樣，他們對得上不代表是同一次錄音。
pub fn classic(name: &str) -> bool {
    static NAMES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(r"^(?:albinoni,t|bach,(?:joh|carl|wilh)|bart[oó]k,b|beethoven,l|bellini,v|berlioz,h|bizet,g|boccherini,l|borodin,a|brahms,j|bruch,m|bruckner,a|chopin,f|clementi,m|corelli,a|couperin,f|czerny,c|debussy,c|donizetti,g|dvo[rř][aá]k,a|elgar,e|",
            r"faur[eé],g|franck,c[eé]s|gershwin,g|glinka,m|gluck,ch|grieg,e|h[aä]ndel,g|haydn,[jm]|holst,g|jan[aá][cč]ek,l|khachaturian,a|liszt,f|mahler,g|mendelssohn(?:bartholdy)?,f|monteverdi,c|mozart,[wl]|mussorgsky,m|offenbach,j|",
            r"orff,c|pachelbel,j|paganini,n|prokofiev,s|puccini,g|purcell,h|rachmanino(?:v|ff),s|rameau,j|ravel,m|respighi,o|rimsky.korsakov,n|rodrigo,joa|rossini,g|saint.sa[eë]ns,c|satie,e|scarlatti,[ad]|",
            r"schubert,fran|schumann,(?:rob|cla)|shostakovich,d|sibelius,j|smetana,b|strauss,(?:joh|jos|rich)|stravinsky,i|tchaikovsky,p|telemann,g|vaughanwilliams,r|verdi,g|vivaldi,a|wagner,rich|weber,carlm)")).expect("內建的規則")
    });
    let turned = name.rsplit_once(' ').map(|(first, last)| format!("{last},{first}")).unwrap_or_default();
    [name, &turned].iter().any(|x| NAMES.is_match(&names::key(x)))
}

fn composer(who: &Value) -> bool {
    classic(s(who, "sort-name")) || classic(s(who, "name"))
}

/// 掛名的人裡有沒有這張專輯上的人。`heard` 是只看可能真的有演奏的。
fn by_artist(a: &Album, r: &Value, heard: bool) -> bool {
    list(r, "artist-credit").map(|c| (c, &c["artist"])).filter(|(_, who)| !(heard && composer(who))).any(|(c, who)| {
        [s(c, "name"), s(who, "name")].into_iter().chain(other_names(who)).any(|x| a.names.contains(&names::key(x)))
    })
}

/// 看得出是別人演奏的：兩邊都寫了演奏的人，卻沒有一個沾得上邊。寫成不同文字的、一邊寫樂團一邊寫指揮的，都比不出來。
fn others(a: &Album, r: &Value) -> bool {
    static GROUP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"orchest|philharm|symphon|quart|trio|ensemble|cho[ir]|consort|academ|オーケストラ|フィル|アンサンブル|[楽樂乐][団團团]|[合重]奏|合唱").expect("內建的規則"));
    let group = |who: &Value| ["Group", "Orchestra", "Choir"].contains(&s(who, "type")) || GROUP.is_match(&names::key(s(who, "name")));
    let kin = |x: &str, y: &str| x == y || [(x, y), (y, x)].iter().any(|(x, y)| y.chars().count() >= 3 && x.contains(*y));
    let ascii = |x: &str| x.chars().any(|c| c.is_ascii_alphabetic());
    // 姓也算：「H.v. Karajan」和「Karajan, Herbert von」
    let called = |who: &Value| {
        let sort = s(who, "sort-name");
        [s(who, "name"), sort, sort.split(',').next().unwrap_or_default()].into_iter().chain(other_names(who)).map(names::key).filter(|x| !x.is_empty()).collect::<Vec<_>>()
    };
    let (old, theirs): (Vec<&Value>, Vec<&Value>) = list(r, "artist-credit").map(|c| &c["artist"]).partition(|who| composer(who));
    let old: Vec<String> = old.into_iter().flat_map(called).collect();
    let mine: Vec<&String> = a.players.iter().filter(|p| !old.iter().any(|x| kin(p, x))).collect();
    // 每一首的錄音與作品上提到的人也看
    let all: Vec<String> = credited(r).into_iter().flat_map(|x| x.1).chain(theirs.iter().flat_map(|who| called(who))).collect();
    !mine.iter().any(|p| all.iter().any(|x| kin(p, x)))
        && mine.iter().any(|p| theirs.iter().any(|who| group(who) == GROUP.is_match(p) && called(who).iter().any(|x| ascii(x) == ascii(p))))
}

/// 名稱不像，但同一位演出者、曲數相同、年份不衝突：值得拿曲長來比。
pub fn maybe(a: &Album, r: &Value) -> bool {
    let year = s(r, "date").get(..4).and_then(|y| y.parse::<i64>().ok());
    a.tracks.len() >= SHAPE && same_count(r, a.tracks.len()) && by_artist(a, r, false) && !a.year.zip(year).is_some_and(|(x, y)| (x - y).abs() > 1)
}

/// 曲數夠多時，每一首的長短就像指紋。
const SHAPE: usize = 8;

/// 專輯名、演出者、曲數、曲長、品番交叉確認。
pub fn album(a: &Album, r: &Value) -> Verdict {
    let n = a.tracks.len();
    let theirs = release_tracks(r, n);
    if n == 0 || theirs.len() != n {
        return Verdict::default();
    }
    let cat = same_catalog(a, r);
    let title = alike(&a.title, s(r, "title"));
    let artist = by_artist(a, r, false);
    let songs = a.tracks.iter().zip(&theirs).filter(|(x, y)| alike(&x.0, y.0) >= 0.6).count() as f64 / n as f64;
    let known: Vec<bool> = a.tracks.iter().zip(&theirs).filter(|(x, y)| x.1 > 0.0 && y.1 > 0.0).map(|(x, y)| (x.1 - y.1).abs() <= 3.0).collect();
    let near = (known.len() as f64 >= n as f64 * 0.8).then(|| known.iter().filter(|x| **x).count() as f64 / known.len() as f64);
    let by_catalog = cat && title >= 0.5 && near.map_or(songs >= 0.6, |x| x >= 0.6);
    let by_length = near.is_some_and(|x| {
        if n >= 4 { x >= 0.85 && (title >= 0.75 || songs >= 0.7) && (artist || songs >= 0.5) } else { x == 1.0 && title >= 0.85 && artist && songs >= 0.6 }
    });
    // 名稱是羅馬字、翻譯或有副標題時，靠整張的曲長；伴奏版的曲長會一樣，所以要同樣是有唱或沒唱的
    let quiet = |l: &mut dyn Iterator<Item = &str>| l.filter(|t| super::fetch::no_vocal(t)).count();
    let by_shape = n >= SHAPE && artist && known.len() == n && near == Some(1.0)
        && a.tracks.iter().zip(&theirs).filter(|(x, y)| (x.1 - y.1).abs() <= 1.5).count() * 10 >= n * 9
        && a.tracks.iter().map(|t| t.1.round() as i64).collect::<HashSet<_>>().len() * 2 > n
        && quiet(&mut a.tracks.iter().map(|t| t.0.as_str())) == quiet(&mut theirs.iter().map(|t| t.0)) && super::fetch::no_vocal(&a.title) == super::fetch::no_vocal(s(r, "title"));
    // 對方沒有登記曲長時，每一首的曲名都要對得上，還要有演奏的人
    let same = known.is_empty() && n >= 4 && artist && title >= 0.85 && a.tracks.iter().zip(&theirs).all(|(x, y)| alike(&x.0, y.0) >= 0.8);
    let by_songs = same && by_artist(a, r, true);
    Verdict {
        ok: by_catalog || by_length || by_shape || by_songs,
        edition: cat && by_catalog,
        score: title + songs + near.unwrap_or(0.0) + artist as i32 as f64 + cat as i32 as f64 * 2.0,
        unsure: same && !by_songs && !others(a, r),
    }
}

// ---------- 人物 ----------

#[derive(Clone, Debug, Default)]
pub struct Person {
    pub id: i64,
    pub key: String,
    pub name: String,
    pub is_char: bool,
    pub mbid: Option<String>,
    /// 參與的專輯名稱（比對鍵）
    pub albums: HashSet<String>,
    /// 飾演的角色，或替這個角色配音的人
    pub cast: HashSet<String>,
    /// 一起出現在同一首歌的人
    pub with: HashSet<String>,
    /// 掛名的歌；只有 tag 裡真的寫了曲名的
    pub songs: Vec<Song>,
    /// 參與的專輯名稱，可以送出去查的
    pub titles: Vec<String>,
}

/// 某個人掛名的一首歌。
#[derive(Clone, Debug, Default)]
pub struct Song {
    pub title: String,
    pub dur: f64,
    /// 作曲、作詞或編曲；否則是演出
    pub made: bool,
}

/// 別名裡混進的作品名：「Noir OST I」這類，以及和它同名的「Noir」。
pub fn work_names<'a>(all: &[&'a str]) -> HashSet<&'a str> {
    static WORK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\S\s*(?:\bo\.?s\.?t\b|sound\s*tracks?\b|サウンド[・\s]*トラック|サントラ)").expect("內建的規則"));
    let mut out: HashSet<&str> = all.iter().copied().filter(|x| WORK.is_match(x)).collect();
    let heads: Vec<String> = out.iter().filter_map(|x| WORK.find(x).map(|m| tkey(&x[..m.start() + x[m.start()..].chars().next().map_or(0, char::len_utf8)]))).collect();
    out.extend(all.iter().copied().filter(|x| heads.iter().any(|h| tkey(x) == *h)));
    out
}

/// 一個人的其他寫法，不含誤登記成別名的作品名。有註明是藝名或本名的都留著。
pub fn other_names(a: &Value) -> impl Iterator<Item = &str> {
    let loose: Vec<&str> = list(a, "aliases").filter(|x| x["type"].is_null()).map(|x| s(x, "name")).collect();
    let bad = work_names(&loose);
    list(a, "aliases").filter(move |x| !(x["type"].is_null() && bad.contains(s(x, "name")))).map(|x| s(x, "name"))
}

pub fn same_name(p: &Person, a: &Value) -> bool {
    [s(a, "name")].into_iter().chain(other_names(a)).any(|x| names::key(x) == p.key)
}

/// 一串演出者裡有沒有這個人；`name` 是比對鍵。前後要真的斷開：「Mika Nakashima」裡的 Mika 不是 MIKA，「Jay-Z」裡的不是 Jay；「A×B」「角色(CV:聲優)」「花澤香菜 Kana Hanazawa」都是斷開的。
pub fn alone(name: &str, all: &str) -> bool {
    // 英文名字旁邊是這些字，就是另外一個人
    const JOIN: &[&str] = &["feat", "ft", "featuring", "f", "with", "w", "and", "vs", "x", "from", "fr", "as", "by", "starring", "meets", "loves", "presents", "adding", "connect", "duet", "introducing",
        "et", "und", "mit", "con", "team", "official", "と", "與", "与", "和"];
    // 後面接的是人的標示
    const LABEL: &[&str] = &["feat", "ft", "cv", "vo", "vocal"];
    let name: Vec<char> = name.chars().collect();
    let hira = |c: char| ('\u{3041}'..='\u{3096}').contains(&c);
    let kata = |c: char| ('\u{30a1}'..='\u{30ff}').contains(&c) && c != '・';
    let cjk = |c: char| hira(c) || kata(c) || matches!(c, '々' | '〆' | '\u{3400}'..='\u{9fff}' | '\u{ac00}'..='\u{d7af}' | '\u{f900}'..='\u{faff}');
    // 每個字，以及它前面有沒有空白
    let t: Vec<(char, bool)> = all.split_whitespace().flat_map(|w| norm(w).chars().enumerate().map(|(i, c)| (c, i == 0)).collect::<Vec<_>>()).collect();
    let at = |i: usize| t.get(i).map_or(' ', |x| x.0);
    let word = |from: usize, to: usize| t[from..to].iter().map(|x| x.0).collect::<String>();
    // `dots` 是「C.V.」這種中間有點的也算一個詞
    let before = |i: usize, dots: bool| {
        let mut k = i;
        while k > 0 && (at(k - 1).is_alphanumeric() && cjk(at(k - 1)) == cjk(at(i - 1)) || dots && at(k - 1) == '.') && (k == i || !t[k].1) {
            k -= 1;
        }
        word(k, i).replace('.', "")
    };
    let after = |i: usize| {
        let mut k = i;
        while k < t.len() && at(k).is_alphanumeric() && cjk(at(k)) == cjk(at(i)) && (k == i || !t[k].1) {
            k += 1;
        }
        word(i, k)
    };
    // `i` 前面和後面是不是斷開的；`left` 是名字開始的那一邊
    let cut = |i: usize, left: bool| {
        if i == 0 || i == t.len() {
            return true;
        }
        let (a, b, gap) = (at(i - 1), at(i), t[i].1);
        if a.is_alphanumeric() && b.is_alphanumeric() {
            let next = if left { before(i, false) } else { after(i) };
            return cjk(a) != cjk(b)
                // 日文名字的姓和名常常用空白隔開，兩邊都很短的可能只是其中一半
                || gap && (JOIN.contains(&next.as_str()) || if cjk(a) { name.len() >= 3 || next.chars().count() >= 3 } else { left && (next == "the" || LABEL.contains(&next.as_str())) })
                // 「椎名林檎とAI」「陶喆與蔡依林」「周杰倫和費玉清」；「中島とも子」「那須與一」「斉藤和義」是名字
                || match if left { a } else { b } {
                    'と' if left => i >= 3 && !hira(b) || i >= 5,
                    'と' => at(i + 1).is_alphanumeric() && (!hira(at(i + 1)) || name.len() >= 4),
                    '與' | '与' if left => i >= 3,
                    '與' | '与' => at(i + 1).is_alphanumeric() && at(i + 2).is_alphanumeric(),
                    '和' if left => i >= 4 && name.len() >= 3,
                    '和' => name.len() >= 3 && at(i + 1).is_alphanumeric() && at(i + 2).is_alphanumeric(),
                    _ => false,
                };
        }
        // 名字裡面的記號：Jay-Z、T.M.Revolution、サム・スミス
        let k = if a.is_alphanumeric() { i } else { i - 1 };
        if k == 0 || k + 1 == t.len() || t[k].1 || t[k + 1].1 {
            return true;
        }
        let (l, r) = (at(k - 1), at(k + 1));
        match at(k) {
            // 「鏡音リン・レン」：已經有漢字或「・」的是完整的名字，隔壁是另一個人
            '・' => !(kata(l) && kata(r)) || name.iter().any(|c| !kata(*c)) || left && before(k, false) == "ザ",
            '\'' | '’' | '.' | '-' => !(l.is_alphanumeric() && r.is_alphanumeric()) || cjk(l) || cjk(r) || left && LABEL.contains(&before(k, true).as_str()),
            _ => true,
        }
    };
    !name.is_empty() && t.windows(name.len()).enumerate().any(|(i, w)| w.iter().map(|x| x.0).eq(name.iter().copied()) && cut(i, true) && cut(i + name.len(), false))
}

/// 很多人都用的專輯名稱，不能證明是同一個人。
fn common_title(t: &str) -> bool {
    static COMMON: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:the|my|complete|original|first|1st|2nd|3rd|super|ultimate|greatest|all|time|new|mini|full|single|singles|best|hits?|live|albums?|collections?|selections?|songs?|works|tour|concert|memorial|special|debut|ep|cd|dvd|vol|disc|of|sound|tracks?|ost|self|cover|covers|remix|remixes|ベスト|アルバム|シングル|コレクション|セレクション|ライブ|ミニ|オリジナル|サウンドトラック|カバー|ソングス?|ヒット|ヒッツ|全曲集|精選|作品集|\d)*$").expect("內建的規則")
    });
    COMMON.is_match(t)
}

/// 「BEST」這類誰都有的名稱、和人名一樣的名稱都不算；短的要有兩張才算。
pub fn shared_albums<'a>(p: &Person, groups: impl Iterator<Item = &'a Value>) -> bool {
    let own: HashSet<String> = groups.map(|g| tkey(s(g, "title"))).filter(|t| p.albums.contains(t) && !common_title(t) && names::key(t) != p.key).collect();
    own.len() >= 2 || own.iter().any(|t| t.chars().count() >= if t.is_ascii() { 8 } else { 4 })
}

/// 同名還不夠：要有共同的專輯、角色／聲優，或一起演出的團體、成員。
pub fn person(p: &Person, a: &Value) -> bool {
    if !same_name(p, a) || (s(a, "type") == "Character") != p.is_char {
        return false;
    }
    let rel = list(a, "relations").any(|r| {
        let k = names::key(s(&r["artist"], "name"));
        match s(r, "type") {
            "voice actor" => p.cast.contains(&k),
            "member of band" => k.chars().count() >= 2 && p.with.contains(&k),
            _ => false,
        }
    });
    rel || shared_albums(p, list(a, "release-groups"))
}

/// 很多歌都叫這個名字，不能證明什麼。
fn common_song(t: &str) -> bool {
    static COMMON: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:the|main|title|opening|ending|op|ed|prologue|epilogue|intro|outro|interlude|overture|theme|battle|boss|stage|staff|credits?|roll|game|over|clear|menu|bonus|hidden|medley|track|untitled|bgm|music|song|of|mc|se|オープニング|エンディング|プロローグ|エピローグ|テーマ|メイン|メドレー|タイトル|バトル|ボス|ステージ|スタッフ|ロール|ゲーム|オーバー|クリア|メニュー|ボーナス|トラック|序曲|終曲|前奏|間奏|予告|の|・|\d)*$").expect("內建的規則")
    });
    COMMON.is_match(t) || common_title(t)
}

/// 歌名的長短；中日文一個字的份量約等於兩個英文字母。
fn weight(t: &str) -> usize {
    t.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum()
}

/// 最能分辨是誰的幾首歌：去掉版本標示與太普通的名稱，長的在前。
pub fn telling(p: &Person, made: bool) -> Vec<(String, String, Vec<f64>)> {
    let mut all: BTreeMap<String, (String, Vec<f64>)> = BTreeMap::new();
    for s in p.songs.iter().filter(|s| s.made == made) {
        let t = crate::radio::plain(&s.title);
        let k = tkey(t);
        if weight(&k) >= 4 && !common_song(&k) && names::key(t) != p.key {
            all.entry(k).or_insert_with(|| (t.to_string(), Vec::new())).1.push(s.dur);
        }
    }
    let mut all: Vec<_> = all.into_iter().map(|(k, (t, d))| (k, t, d)).collect();
    all.sort_by_key(|x| std::cmp::Reverse(weight(&x.0).min(24)));
    all.truncate(12);
    all
}

/// 外部登記在某個人名下的歌，和本機掛名的歌相同到什麼程度才算同一個人。
/// `hits` 是相同的歌與曲長是否也相同，`asked` 是一共拿了幾首去問，`sole` 是同名的只有這一位。
///
/// 用 1,642 位詞曲作者兩兩交叉量過：不同人碰巧通過的比率低於萬分之一。
pub fn convincing(hits: &BTreeMap<String, bool>, asked: usize, sole: bool) -> bool {
    let long = |n: usize| hits.keys().any(|k| weight(k) >= n);
    match hits.len() {
        0 => false,
        // 只有一首相同時，歌名要夠特別，或曲長也相同；拿很多首去問只中一首，多半是碰巧
        1 => asked <= 3 && (long(if sole { 8 } else { 16 }) || hits.iter().any(|(k, same)| *same && weight(k) >= 8)),
        2 => sole || long(8),
        _ => true,
    }
}

// ---------- 所屬作品 ----------

/// 專輯名稱裡提到的動畫、遊戲或影視。只取寫法明確的，單曲名稱不算。
pub fn works(title: &str) -> Vec<String> {
    named(title, false)
}

/// 照 0.8.0 以前的規則，會把名稱切壞（`PSYCHO-PASS` 變成 `YCHO-PASS`）。那時記下的清單條件、電台與選擇，靠它對到現在的名稱。
pub fn works_before(title: &str) -> Vec<String> {
    named(title, true)
}

/// 名稱裡沒有引號、也沒有「原聲帶」這一類的字，下面哪一條規則都不會成立。大多數專輯是這樣，每次整理作品都要看過全部的專輯。
fn may_name(title: &str) -> bool {
    title.contains(['「', '『']) || ["サウンド", "サントラ", "劇伴", "イメージ", "ſ"].iter().any(|x| title.contains(x))
        || title.as_bytes().windows(3).any(|w| [b"sou", b"ost", b"o.s"].iter().any(|x| w.eq_ignore_ascii_case(*x)))
}

fn named(title: &str, old: bool) -> Vec<String> {
    if may_name(title) { names_in(title, old) } else { Vec::new() }
}

fn names_in(title: &str, old: bool) -> Vec<String> {
    // 名稱裡面自己也有引號的，要取到外面那一對
    static QUOTED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:アニメ(?:ーション)?|劇場版|映画|OVA|OAD|ゲーム(?:ソフト|アプリ)?|ドラマ(?:CD|W|\d+)?|ノベル|アプリ|RPG|Animation|Anime|Game)[^「『」』]{0,8}[「『]((?:[^「『」』]|[「『][^「『」』]*[」』]){1,80})[」』]").expect("內建的規則")
    });
    // 「…」後面只隔著季數、前後編就是原聲帶
    static BEFORE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^[^「『」』]{0,16}[「『]([^」』]{2,80})[」』][\s\-]*(?:season\s*\d+|第?\d+(?:期|nd|rd|th|st)?|前編|後編|前篇|後篇|第[一二三四]期|[\s\-(（])*(?:オリジナル[・\s]*|original\s*)?(?:サウンド[・\s]*トラック|sound\s*track)").expect("內建的規則")
    });
    // 前面只說是哪一台的連續劇，名稱在後面
    static AFTER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^[^「『」』]{0,16}(?:ドラマ|アニメ|映画|劇場版)[\s]*(?:オリジナル[・\s]*|original\s*)?(?:サウンド[・\s]*トラック|sound\s*track)[\s]*[「『]([^」』]{2,80})[」』]\s*$").expect("內建的規則")
    });
    static SUFFIX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(.{2,}?)[\s\-~～:：【\[(（]*(?:オリジナル[・\s]*(?:(?:ゲーム|アニメ(?:ーション)?|TV|テレビ|ドラマ|モーション[・\s]*ピクチャー)[・\s]*)*|original\s*(?:(?:motion\s*picture|movie|film|(?:video\s*)?game|television|TV|series|anime|animation|songs?\s*[&＆])\s*)*|\bthe\s+|complete\s*|コンプリート[・\s]*)*(?:サウンド[・\s]*トラック|sound\s*track|サントラ|劇伴|イメージ[・\s]*(?:ソング|アルバム)|o\.s\.t|\bost\b)").expect("內建的規則")
    });
    // 種類後面要有空白或括號、寫成「…版」，或兩個種類連著（TVアニメ）才算；「PSYCHO-PASS」「映画大好きポンポさん」只是開頭剛好一樣
    static LEAD: LazyLock<Regex> = LazyLock::new(|| {
        let kind = r"(?:TV|テレビ|PC|PS\d?|劇場|映画|アニメ(?:ーション)?|OVA|ゲーム|ドラマ|シリーズ)";
        Regex::new(&format!(r"(?i)^(?:(?:{kind}版?|・)+\s+|(?:{kind}版?){{2,}}|{kind}版|PS\d)+|^{kind}([【〈《])")).expect("內建的規則")
    });
    // 「X (A Netflix Original Series」：括號沒關上，後面的不是名稱
    static OPEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[(（\[【〈《][^)）\]】〉》]*$").expect("內建的規則"));
    // 0.8.0 以前的 `QUOTED`、`SUFFIX`、`LEAD`
    static OLD: LazyLock<[Regex; 3]> = LazyLock::new(|| {
        [r"(?i)(?:アニメ(?:ーション)?|劇場版|映画|OVA|OAD|ゲーム(?:ソフト|アプリ)?|ドラマ(?:CD|W|\d+)?|ノベル|アプリ|RPG|Animation|Anime|Game)[^「『」』]{0,8}[「『]([^」』]{2,80})[」』]",
         r"(?i)^(.{2,80}?)[\s\-~～:：【\[(（]*(?:オリジナル[・\s]*|original\s*|complete\s*|コンプリート[・\s]*)*(?:サウンド[・\s]*トラック|sound\s*track|サントラ|劇伴|イメージ[・\s]*(?:ソング|アルバム)|o\.s\.t|\bost\b)",
         r"(?i)^(?:TV|テレビ|PC|PS\d?|劇場版|劇場|映画|アニメ(?:ーション)?|OVA|ゲーム|シリーズ|the\s|\s|・)+"].map(|r| Regex::new(r).expect("內建的規則"))
    });
    let [quoted, suffix, lead] = if old { OLD.each_ref() } else { [&*QUOTED, &*SUFFIX, &*LEAD] };
    static TAIL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\s(?:TV|アニメ|ゲーム|&|＆|・)+$|\s*其[ノの][一二三四五壱弐参]$").expect("內建的規則"));
    // 剩下的只是「某台的連續劇」「某某動畫精選」，不是名稱
    static GENERIC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:アニメ|ドラマ|映画|ゲーム)[・\s]*$|作品集|ベスト|ヒット").expect("內建的規則"));
    let bare = |x: &str| {
        let x = OPEN.find(x).filter(|m| !old && m.start() > 0).map_or(x, |m| &x[..m.start()]);
        let x = TAIL.replace(x, "");
        let cut = lead.replace(&x, "$1");
        if tkey(&cut).chars().count() >= 2 { cut.trim().to_string() } else { x.trim().to_string() }
    };
    let mut out: Vec<String> = quoted.captures_iter(title).map(|c| c[1].trim().to_string()).collect();
    if out.is_empty() {
        out.extend([&BEFORE, &AFTER].iter().find_map(|r| r.captures(title)).map(|c| bare(&c[1])));
    }
    if out.is_empty() {
        if let Some(c) = suffix.captures(title).filter(|c| c[1].chars().count() <= 80) {
            let x = c[1].trim();
            // 「剣心 -明治剣客浪漫譚- オリジナル…」：緊接著的那一個是名稱自己的
            let end = title[c[1].len()..].chars().next().filter(|e| !old && matches!(e, '-' | '~' | '～') && {
                let open = x.match_indices(*e).filter(|(i, _)| x[..*i].ends_with(char::is_whitespace) && x[i + e.len_utf8()..].starts_with(|n: char| !n.is_whitespace())).count();
                open == 1 && x.matches(*e).count() == 1
            });
            let whole = end.map(|e| format!("{x}{e}"));
            let x = whole.as_deref().unwrap_or(x);
            let x = x.strip_prefix(['「', '『']).and_then(|x| x.strip_suffix(['」', '』'])).unwrap_or(x);
            if !x.contains(['「', '『']) && !GENERIC.is_match(TAIL.replace(x, "").as_ref()) {
                out.push(bare(x));
            }
        }
    }
    let mut seen = HashSet::new();
    out.retain(|x| { let k = tkey(x); k.chars().count() >= 2 && !["original", "complete", "オリジナル", "best", "the"].contains(&k.as_str()) && seen.insert(k) });
    out
}

/// 曲名裡提到的作品。只認「種類＋「名稱」＋是什麼歌」緊接著寫的，例如「(TVアニメ「…」オープニングテーマ)」；歌名本身常常放在引號裡，寫法鬆一點就會認錯。
pub fn song_work(title: &str) -> Option<String> {
    static SONG: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:アニメ(?:ーション)?|劇場版|映画|OVA|OAD|ゲーム|(?:TV|テレビ|連続|大河|曜|系)ドラマ)\s*[「『]([^「『」』]{2,80})[」』][^「『」』()（）]{0,16}?(?:主題歌|テーマ|オープニング|エンディング|挿入歌|劇中歌|イメージソング|\bOP|\bED|より)").expect("內建的規則")
    });
    let c = SONG.captures(title)?;
    Some(c[1].trim().to_string()).filter(|x| tkey(x).chars().count() >= 2)
}

/// 專輯名稱寫明是動畫、遊戲還是連續劇。作品自己的名字裡有「ゲーム」「ドラマ」不算：《ノーゲーム・ノーライフ》是動畫，《Squid Game》是影集。
pub fn work_kind(title: &str) -> Option<&'static str> {
    // 前後接著英文字母的是別的字：Casanova、Fury Road
    static ANIME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)アニメ|anime|(?:^|[^a-z])(?:OVA|OAD)(?:[^a-z]|$)").expect("內建的規則"));
    static GAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)ゲーム|\bgame\b").expect("內建的規則"));
    static CONSOLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)PS\d").expect("內建的規則"));
    // 空一格又接著別的字，是在說種類：「NHK大河ドラマ 平清盛」
    static SAID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:ゲーム|ドラマ)\s+\S").expect("內建的規則"));
    let rest = works(title).iter().filter(|w| !SAID.is_match(w)).fold(title.replace("ドラマCD", "").replace("ドラマＣＤ", "").replace("ドラマチック", ""), |t, w| t.replace(w.as_str(), " "));
    match (ANIME.is_match(title), CONSOLE.is_match(title) || GAME.is_match(&rest), rest.contains("ドラマ")) {
        (true, false, false) => Some("anime"),
        (false, true, false) => Some("game"),
        (false, false, true) => Some("tv"),
        _ => None,
    }
}

/// 沒說是動畫、遊戲或連續劇，但看得出是電影或電視。「映画」真人和動畫都這樣寫，所以自成一種；「劇場版」幾乎都是動畫，不算。
/// Motion Picture、Television 多半是真人影視；寫明「実写」的就是真人。
pub fn screen(title: &str) -> Option<&'static str> {
    if work_kind(title).is_some() { None } else { screen_of(title) }
}

/// 同上，已經知道沒說是哪一種的時候用。
pub fn screen_of(title: &str) -> Option<&'static str> {
    static ABROAD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)original\s*(?:(motion\s*picture)|television)|(モーション[・\s]*ピクチャー)").expect("內建的規則"));
    if title.contains("劇場版") {
        return None;
    }
    if title.contains("映画") {
        return Some(if title.contains("実写") { "film" } else { "映画" });
    }
    ABROAD.captures(title).map(|c| if c.get(1).or(c.get(2)).is_some() { "film" } else { "tv" })
}

/// 從專輯看得出來的作品線索。
#[derive(Clone, Copy, Debug, Default)]
pub struct Hint {
    pub kind: Option<&'static str>,
    /// 最早的專輯是哪一年
    pub year: Option<i64>,
}

impl Hint {
    pub fn of(title: &str, year: Option<i64>) -> Self {
        Self { kind: work_kind(title).or_else(|| screen(title)), year }
    }

    /// 原聲帶可以比作品晚很多年，但不會早兩年以上；那是後來的重製或總集編。
    pub fn in_time(&self, year: Option<i64>) -> bool {
        !self.year.zip(year).is_some_and(|(album, work)| work > album + 1)
    }
}

/// 名稱後面多出來的這幾個字（比對鍵）只是說重製版：年份，或「1st season」。
pub fn remade(more: &str, year: Option<i64>) -> bool {
    year.is_some_and(|y| more == y.to_string()) || more == "1stseason" || more == "season1"
}

/// 專輯名稱寫明的種類和找到的項目合不合。
pub fn kind_fits(hint: Option<&str>, kind: &str) -> bool {
    match hint {
        Some("tv" | "film") => matches!(kind, "tv" | "film"),
        Some("game") => kind == "game",
        Some("anime") => kind != "game",
        _ => true,
    }
}

// ---------- 製作人員 ----------

pub struct Staff {
    pub id: String,
    pub name: String,
    pub role: String,
}

/// 發行、錄音、作品三層關係裡的人，依職務與出現次數排序。
pub fn staff(r: &Value) -> Vec<Staff> {
    let mut count: BTreeMap<(String, String), (usize, usize, String)> = BTreeMap::new();
    let mut order = 0;
    let mut take = |rels: &Value| {
        for x in rels["relations"].as_array().into_iter().flatten().filter(|x| s(x, "target-type") == "artist") {
            let who = &x["artist"];
            let mut role = s(x, "type").to_string();
            let attr = list(x, "attributes").filter_map(Value::as_str).collect::<Vec<_>>().join(", ");
            if matches!(role.as_str(), "instrument" | "vocal") && !attr.is_empty() {
                role = attr;
            }
            let name = Some(s(x, "target-credit")).filter(|n| !n.is_empty()).unwrap_or(s(who, "name"));
            order += 1;
            let e = count.entry((role, s(who, "id").into())).or_insert((0, order, name.into()));
            e.0 += 1;
        }
    };
    take(r);
    for t in list(r, "media").flat_map(|m| list(m, "tracks")) {
        take(&t["recording"]);
        list(&t["recording"], "relations").for_each(|x| take(&x["work"]));
    }
    let mut all: Vec<_> = count.into_iter().collect();
    all.sort_by_key(|x| (std::cmp::Reverse(x.1 .0), x.1 .1));
    all.into_iter().map(|((role, id), (_, _, name))| Staff { id, name, role }).collect()
}

/// 發行裡出現的每個人：編號與所有寫法。
pub fn credited(r: &Value) -> Vec<(String, HashSet<String>)> {
    let mut out: BTreeMap<String, HashSet<String>> = BTreeMap::new();
    let mut add = |a: &Value, shown: &str| {
        let id = s(a, "id");
        if !id.is_empty() {
            let e = out.entry(id.into()).or_default();
            e.extend([shown, s(a, "name")].into_iter().chain(other_names(a)).filter(|x| !x.is_empty()).map(names::key));
        }
    };
    let mut visit = |v: &Value| {
        list(v, "artist-credit").for_each(|c| add(&c["artist"], s(c, "name")));
        list(v, "relations").for_each(|x| add(&x["artist"], s(x, "target-credit")));
    };
    visit(r);
    for t in list(r, "media").flat_map(|m| list(m, "tracks")) {
        visit(t);
        visit(&t["recording"]);
        list(&t["recording"], "relations").for_each(|x| visit(&x["work"]));
    }
    out.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn local(title: &str, artist: &str, catalog_no: &str, tracks: &[(&str, f64)]) -> Album {
        Album { title: title.into(), named: true, artist: artist.into(), names: [names::key(artist)].into(), catalog: catalog(catalog_no),
                tracks: tracks.iter().map(|t| (t.0.to_string(), t.1)).collect(), ..Default::default() }
    }

    fn release(title: &str, artist: &str, catalog_no: &str, tracks: &[(&str, f64)]) -> Value {
        json!({"title": title, "artist-credit": [{"name": artist, "artist": {"id": "1", "name": artist}}], "label-info": [{"catalog-number": catalog_no}],
               "media": [{"track-count": tracks.len(), "tracks": tracks.iter().map(|t| json!({"title": t.0, "length": t.1 * 1000.0})).collect::<Vec<_>>()}]})
    }

    const FIVE: [(&str, f64); 5] = [("はじまり", 90.0), ("夜の街", 121.0), ("追いかけて", 64.5), ("約束", 200.0), ("また明日", 180.0)];

    /// 先略過的那一關不能改變任何答案：題目裡的真名稱，加上各種寫法。
    #[test]
    fn skipping_early_changes_nothing() {
        let mut all: Vec<String> = Vec::new();
        for f in ["works.json", "overview.json", "gaps-works.json", "gaps-albums.json", "albums.json", "credits.json", "wrong.json"] {
            let text = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/coverage").join(f)).unwrap();
            all.extend(text.split('"').filter(|x| x.chars().count() > 1).map(str::to_string));
        }
        all.extend(["Soundtrack", "X SOUND TRACK", "x o.s.t", "X OST", "X サントラ", "ſoundtrack x", "Xの劇伴", "X イメージアルバム", "Toast", "Ghost", "「", ""].map(str::to_string));
        assert!(all.len() > 3000, "{}", all.len());
        let n = all.iter().filter(|t| !may_name(t)).count();
        assert!(n > 1000, "{n}");
        for t in &all {
            for old in [false, true] {
                assert_eq!(named(t, old), names_in(t, old), "{t}");
            }
        }
        let time = |f: &dyn Fn(&str) -> Vec<String>| { let at = std::time::Instant::now(); all.iter().for_each(|t| drop(f(t))); at.elapsed() };
        println!("{} 個名稱：{:?} → {:?}", all.len(), time(&|t| names_in(t, false)), time(&|t| named(t, false)));
    }

    #[test]
    fn albums_need_more_than_a_title() {
        let mine = local("TVアニメ「星の庭」オリジナル・サウンドトラック", "佐藤 花", "", &FIVE);
        let same = release("TVアニメ『星の庭』オリジナルサウンドトラック", "佐藤花", "ABCD-1", &FIVE);
        assert!(album(&mine, &same).ok && !album(&mine, &same).edition);
        // 名稱與演出者相同，但曲長對不上
        let other: Vec<_> = FIVE.iter().map(|t| (t.0, t.1 + 30.0)).collect();
        assert!(!album(&mine, &release(&mine.title, "佐藤花", "", &other)).ok);
        // 曲數不同
        assert!(!album(&mine, &release(&mine.title, "佐藤花", "", &FIVE[..4])).ok);
        // 曲長剛好相同，其他全部不同
        let odd: Vec<_> = FIVE.iter().map(|t| ("Track", t.1)).collect();
        assert!(!album(&mine, &release("別的專輯", "別人", "", &odd)).ok);
    }

    /// 古典的曲名每一次錄音都一樣：只有作曲者對上時，不知道是誰演奏的。動畫配樂的作曲者就是專輯的主角，照樣配得到。
    #[test]
    fn a_symphony_needs_its_performers() {
        let five = ["I. Allegro con brio", "II. Andante con moto", "III. Allegro", "IV. Allegro"].map(|t| format!("Symphony No. 5 in C minor, Op. 67: {t}"));
        let tracks: Vec<_> = five.iter().zip([440.0, 610.0, 310.0, 520.0]).map(|(t, d)| (t.as_str(), d)).collect();
        let silent: Vec<_> = tracks.iter().map(|t| (t.0, 0.0)).collect();
        let by = |who: &[(&str, &str)], tracks: &[(&str, f64)]| {
            let mut r = release("Beethoven: Symphony No. 5", "", "", tracks);
            r["artist-credit"] = who.iter().map(|(name, sort)| json!({"name": name, "artist": {"id": name, "name": name, "sort-name": sort, "aliases": [{"name": format!("{name}的別名")}]}})).collect();
            r
        };
        let beethoven = ("Ludwig van Beethoven", "Beethoven, Ludwig van");
        let mine = |names: &[&str]| Album { names: names.iter().map(|n| names::key(n)).collect(), ..local("Beethoven: Symphony No. 5", "", "", &tracks) };
        for (names, credit, ok) in [
            (&["Herbert von Karajan", "Ludwig van Beethoven"][..], &[beethoven, ("Carlos Kleiber", "Kleiber, Carlos")][..], false),
            (&["Ludwig van Beethoven"], &[beethoven], false), (&["Ludwig van Beethoven的別名"], &[beethoven], false),
            (&["Herbert von Karajan", "Ludwig van Beethoven"], &[beethoven, ("Herbert von Karajan", "Karajan, Herbert von")], true),
            // 沒有排序用的寫法時，看一般的寫法；真的在演奏的同姓的人照算
            (&["Antonín Dvořák"], &[("Antonín Dvořák", "")], false), (&["チャイコフスキー", "Пётр Ильич Чайковский"], &[("Пётр Ильич Чайковский", "Tchaikovsky, Pyotr Ilyich")], false),
            (&["Roger Wagner"], &[("Roger Wagner", "Wagner, Roger")], true), (&["Maxim Shostakovich"], &[beethoven, ("Maxim Shostakovich", "Shostakovich, Maxim")], true),
            (&["澤野弘之"], &[("澤野弘之", "Sawano, Hiroyuki")], true), (&["Bach"], &[("Bach", "Bach")], true),
        ] {
            assert_eq!(album(&mine(names), &by(credit, &silent)).ok, ok, "{names:?} {credit:?}");
            // 每一首的長短都一樣，就不必看是誰
            assert!(album(&mine(names), &by(credit, &tracks)).ok);
        }
    }

    /// 以前配到、現在不夠確定的：看得出是別人演奏的才算錯，兩邊沒有寫清楚的看不出來。
    #[test]
    fn unsure_is_not_the_same_as_wrong() {
        let songs: Vec<_> = ["I. Allegro", "II. Andante", "III. Presto", "IV. Finale"].iter().map(|t| (*t, 0.0)).collect();
        let who = |name: &str, sort: &str, kind: &str, also: &[&str]| json!({"name": name, "artist": {"id": name, "name": name, "sort-name": sort, "type": kind, "aliases": also.iter().map(|x| json!({"name": x})).collect::<Vec<_>>()}});
        let bach = who("Johann Sebastian Bach", "Bach, Johann Sebastian", "Person", &["バッハ"]);
        let (karajan, kleiber) = (who("Herbert von Karajan", "Karajan, Herbert von", "Person", &[]), who("Carlos Kleiber", "Kleiber, Carlos", "Person", &[]));
        let (known, vienna) = (who("Carlos Kleiber", "Kleiber, Carlos", "Person", &["カルロス・クライバー"]), who("Wiener Philharmoniker", "Wiener Philharmoniker", "Orchestra", &[]));
        for (players, credit, unsure) in [
            // 看得出是別人
            (&["Herbert von Karajan"][..], vec![&bach, &kleiber], false), (&["カラヤン"], vec![&bach, &known], false), (&["Berliner Philharmoniker"], vec![&bach, &vienna], false), (&["Herbert von Karajan", "Berliner Philharmoniker"], vec![&bach, &kleiber, &vienna], false),
            // 其中一邊沒寫演奏的人
            (&[], vec![&bach, &kleiber], true), (&["Johann Sebastian Bach"], vec![&bach, &kleiber], true), (&["J.S. Bach"], vec![&bach, &kleiber], true), (&["バッハ"], vec![&bach], true), (&["Herbert von Karajan"], vec![&bach], true),
            // 寫成不同的文字、只寫姓、一邊寫樂團一邊寫指揮
            (&["カラヤン"], vec![&bach, &karajan], true), (&["H.v. Karajan"], vec![&bach, &karajan], true), (&["カラヤン"], vec![&bach, &kleiber], true), (&["Berliner Philharmoniker"], vec![&bach, &karajan], true),
        ] {
            let mut r = release("Bach: Suite", "", "", &songs);
            r["artist-credit"] = credit.into_iter().cloned().collect();
            let players: HashSet<String> = players.iter().map(|p| names::key(p)).collect();
            let a = Album { names: players.iter().cloned().chain([names::key("Johann Sebastian Bach")]).collect(), players: players.clone(), ..local("Bach: Suite", "", "", &songs) };
            let v = album(&a, &r);
            assert_eq!((v.ok, v.unsure), (false, unsure), "{players:?} {}", r["artist-credit"]);
        }
        // 作品上登記的指揮也算；曲名不同的，本來就不是同一張
        let mut r = release("Bach: Suite", "", "", &songs);
        r["artist-credit"] = json!([bach, vienna]);
        let a = Album { names: [names::key("Johann Sebastian Bach"), names::key("Karl Böhm")].into(), players: [names::key("Karl Böhm")].into(), ..local("Bach: Suite", "", "", &songs) };
        r["media"][0]["tracks"][0]["recording"] = json!({"relations": [{"type": "conductor", "target-type": "artist", "artist": {"id": "b", "name": "Karl Böhm"}}]});
        assert!(album(&a, &r).unsure && !album(&Album { title: "Mozart: Requiem".into(), ..a }, &r).unsure);
    }

    /// 名單只收不可能自己演奏的：錄過自己作品的、有原聲帶掛他名字的都不收。
    #[test]
    fn only_composers_who_never_recorded_are_classic() {
        for name in ["Beethoven, Ludwig van", "Bellini, Vincenzo", "Clementi, Muzio", "Couperin, François", "Czerny, Carl", "Donizetti, Gaetano", "Glinka, Mikhail Ivanovich", "Gluck, Christoph Willibald", "Gaetano Donizetti"] {
            assert!(classic(name), "{name}");
        }
        for name in ["Messiaen, Olivier", "Britten, Benjamin", "Poulenc, Francis", "Piazzolla, Astor", "Bernstein, Leonard", "Takemitsu, Toru", "武満徹", "Gluck, Alma", "Corelli, Franco", "Cherubini, Lorenzo", "Shostakovich, Maxim", "Sawano, Hiroyuki"] {
            assert!(!classic(name), "{name}");
        }
    }

    /// CD+DVD 的版本：音檔只有 CD 的曲目。
    #[test]
    fn video_discs_do_not_count() {
        let mine = local("星の庭", "佐藤花", "ABCD-1", &FIVE);
        let with = |format: &str| {
            let mut r = release("星の庭", "佐藤花", "ABCD-1", &FIVE);
            r["media"][0]["format"] = json!("CD");
            r["media"].as_array_mut().unwrap().push(json!({"format": format, "track-count": 1, "tracks": [{"title": "PV", "length": 9000}]}));
            r["track-count"] = json!(6);
            r
        };
        for f in ["DVD-Video", "DVD", "Blu-ray"] {
            assert!(worth(&mine, &with(f)) > 0.0 && album(&mine, &with(f)).ok, "{f}");
        }
        for f in ["CD", "DVD-Audio", ""] {
            assert!(worth(&mine, &with(f)) == 0.0 && !album(&mine, &with(f)).ok, "{f}");
        }
    }

    #[test]
    fn singles_are_stricter() {
        let two = [("Cagayake!GIRLS", 250.0), ("Cagayake!GIRLS (Instrumental)", 250.0)];
        let mine = local("Cagayake!GIRLS", "放課後ティータイム", "", &two);
        assert!(album(&mine, &release("Cagayake!GIRLS", "放課後ティータイム", "", &two)).ok);
        assert!(!album(&mine, &release("Cagayake!GIRLS", "別的人", "", &two)).ok);
    }

    #[test]
    fn catalog_number_settles_the_edition() {
        let no_length: Vec<_> = FIVE.iter().map(|t| (t.0, 0.0)).collect();
        let v = album(&local("星の庭 サウンドトラック", "佐藤花", "LACA-9001~2", &FIVE), &release("星の庭 サウンドトラック", "別的寫法", "LACA-9001", &no_length));
        assert!(v.ok && v.edition);
        // 品番打錯，內容完全不同
        assert!(!album(&local("星の庭", "佐藤花", "LACA-9001", &FIVE), &release("別的東西", "x", "LACA-9001", &[("Track", 30.0); 5])).ok);
        assert_eq!((catalog("ＬＡＣＡ－９００１"), catalog("laca 9001")), ("laca9001".into(), "laca9001".into()));
        assert_eq!(catalog(""), "");
    }

    /// 有點的品番（Naxos 8.550844、Hänssler CD 92.001）不能從點那裡切斷，不然整個廠牌都算同一張。其他的寫法不變。
    #[test]
    fn catalog_numbers_with_a_dot_stay_whole() {
        let same = |a: &str, b: &str| same_catalog(&local("", "", a, &[]), &release("", "", b, &[]));
        for (a, b) in [("8.550844", "8.550289"), ("8.550844", "8"), ("CD 92.001", "CD 92.002"), ("audite 95.497", "audite 95.498"), ("92.570", "92.571"), ("PCCG.01234", "PCCG.09999"), ("HMU 907.123", "HMU 907.124"), ("LACA-15600", "LACA-15601"), ("BIS-CD-1234", "BIS-CD-1235")] {
            assert!(!same(a, b), "{a} {b}");
        }
        for (a, b) in [("8.550844", "８．５５０８４４"), ("8.550844", "8-550844"), ("8.557209-10", "8.557209/10"), ("8.557209", "8.557209～10"), ("CD 92.001", "CD-92.001"), ("PCCG.01234", "PCCG-01234"),
                       ("HMC 901234.35", "HMC 901234/35"), ("HMC 901234.35", "HMC 901234"), ("LACA-9001～2", "LACA-9001"), ("VTCL-60001〜2", "VTCL-60001/2"), ("SRCL-1234-5", "SRCL-1234~5"), ("SRCL-11234.11235", "SRCL-11234"), ("11234.11235", "11234"), ("00289 479 1234", "002894791234"), ("bis cd 1234", "BIS-CD-1234")] {
            assert!(same(a, b) && same(b, a), "{a} {b}");
        }
        // 拿去查的要是原本的寫法
        assert_eq!((catalog("8.550844").as_str(), catalog("CD 92.001").as_str(), catalog("LACA-9001~2").as_str()), ("8.550844", "cd92.001", "laca9001"));
        // 同一首曲子、同一個廠牌的另一張
        let tracks: Vec<_> = FIVE.iter().map(|t| (t.0, 0.0)).collect();
        assert!(!album(&local("Vivaldi: The Four Seasons", "甲", "8.550056", &FIVE), &release("Vivaldi: The Four Seasons", "乙", "8.557920", &tracks)).ok);
        assert!(album(&local("Vivaldi: The Four Seasons", "甲", "8.550056", &FIVE), &release("Vivaldi: The Four Seasons", "乙", "8.550056", &tracks)).edition);
    }

    #[test]
    fn works_in_album_titles() {
        for (title, want) in [
            ("TVアニメ「Dr.STONE」オリジナルサウンドトラック2", "Dr.STONE"),
            ("TBS系 日曜劇場ドラマ「半沢直樹」オリジナル・サウンドトラック", "半沢直樹"),
            ("ドラマ24「きのう何食べた?」オリジナル・サウンドトラック", "きのう何食べた?"),
            ("フジテレビ系ドラマオリジナルサウンドトラック「きらきらひかる」", "きらきらひかる"),
            ("「進撃の巨人」Season3 オリジナルサウンドトラック", "進撃の巨人"),
            ("『最終楽章 響け!ユーフォニアム』前編オリジナルサウンドトラック「Melody across the Seasons」", "最終楽章 響け!ユーフォニアム"),
            ("『劇場版 Free!-the Final Stroke-』後編オリジナルサウンドトラック「Never Ending Blue」", "Free!-the Final Stroke-"),
            ("TBS系日曜劇場「JIN-仁-」オリジナル・サウンドトラック", "JIN-仁-"),
            ("NHK大河ドラマ オリジナル・サウンドトラック「篤姫 其ノ二」", "篤姫"),
            ("化物語 劇伴音楽集", "化物語"),
            ("となりのトトロ イメージ・ソング集", "となりのトトロ"),
            ("劇場アニメ ルックバック オリジナルサウンドトラック", "ルックバック"),
            ("うたわれるもの 偽りの仮面 ゲーム&アニメ オリジナルサウンドトラック 下巻", "うたわれるもの 偽りの仮面"),
            ("千と千尋の神隠し サウンドトラック", "千と千尋の神隠し"),
            ("PSYCHO-PASS サイコパス 2 オリジナル・サウンドトラック", "PSYCHO-PASS サイコパス 2"),
            ("PS4ゲーム 星の庭 オリジナル・サウンドトラック", "星の庭"),
            ("るろうに剣心 -明治剣客浪漫譚- オリジナル・サウンドトラック", "るろうに剣心 -明治剣客浪漫譚-"), ("のだめカンタービレ ～フィナーレ～ オリジナル・サウンドトラック", "のだめカンタービレ ～フィナーレ～"),
            ("Fate/stay-night - Original Soundtrack", "Fate/stay-night"), ("Spider-Man - Original Motion Picture Soundtrack", "Spider-Man"), ("星の庭 -Original Soundtrack-", "星の庭"), ("星の庭 ～オリジナル・サウンドトラック～", "星の庭"),
        ] {
            assert_eq!(works(title), [want], "{title}");
        }
        for title in ["紅蓮華", "最新ヒット!アニメ・サウンド・トラック集 2016下半期", "NHK大河ドラマ オリジナル・サウンドトラック", "菅野よう子作品集〜ピアノで聴くアニメ・サウンドトラック", "「夜に駆ける」 Season 2"] {
            assert!(works(title).is_empty(), "{title} {:?}", works(title));
        }
        assert_eq!((work_kind("ドラマ「のだめカンタービレ」サントラ"), work_kind("ドラマCD「X」"), work_kind("TVアニメ「X」ドラマCD")), (Some("tv"), None, Some("anime")));
        // 種類的字在作品自己的名字裡：不是在說種類
        for (title, kind) in [
            ("映画『ノーゲーム・ノーライフ ゼロ』オリジナルサウンドトラック", None), ("NEW GAME! オリジナルサウンドトラック", None), ("ゲーム・オブ・スローンズ 第一章:七王国戦記 オリジナル・サウンドトラック", None),
            ("Squid Game (Original Soundtrack from The Netflix Series)", None), ("Ender's Game (Original Motion Picture Soundtrack)", None),
            ("Casanova (Original Soundtrack)", None), ("Mad Max: Fury Road (Original Motion Picture Soundtrack)", None), ("Bossa Nova Soundtrack", None),
            ("TVアニメ「ダーウィンズゲーム」オリジナル・サウンドトラック", Some("anime")), ("TVアニメ「NEW GAME!!」オリジナルサウンドトラック", Some("anime")), ("TVアニメ「ドラマチックX」サウンドトラック", Some("anime")), ("新作OVA「X」サウンドトラック", Some("anime")), ("X OVA サウンドトラック", Some("anime")),
            ("Baldur's Gate 3 (Original Game Soundtrack)", Some("game")), ("PS5ゲーム「X Y」オリジナル・サウンドトラック", Some("game")), ("スマホゲーム X Y オリジナルサウンドトラック", Some("game")), ("X Y PS4版 サウンドトラック", Some("game")),
            ("NHK大河ドラマ 平清盛 オリジナル・サウンドトラック", Some("tv")), ("金曜ドラマ「アンナチュラル」オリジナル・サウンドトラック", Some("tv")),
        ] {
            assert_eq!(work_kind(title), kind, "{title} {:?}", works(title));
        }
        assert!(!kind_fits(Some("tv"), "anime") && !kind_fits(Some("game"), "anime") && kind_fits(Some("anime"), "film") && kind_fits(None, "game"));
    }

    #[test]
    fn albums_with_other_titles() {
        let nine: Vec<(String, f64)> = (0..9).map(|i| (format!("曲{i}"), 180.0 + i as f64 * 17.0)).collect();
        let of = |f: &dyn Fn(usize) -> String, d: f64| (0..9).map(|i| (f(i), 180.0 + i as f64 * 17.0 + d)).collect::<Vec<_>>();
        let r = |title: &str, artist: &str, t: &[(String, f64)]| release(title, artist, "", &t.iter().map(|x| (x.0.as_str(), x.1)).collect::<Vec<_>>());
        let mine = local("大発見", "東京事変", "", &nine.iter().map(|x| (x.0.as_str(), x.1)).collect::<Vec<_>>());
        let roman = of(&|i| format!("Kyoku {i}"), 0.8);
        assert!(album(&mine, &r("Daihakken", "東京事変", &roman)).ok && maybe(&mine, &r("Daihakken", "東京事変", &roman)));
        // 別人的、曲長差一點的、伴奏版都不算
        assert!(!album(&mine, &r("Daihakken", "別人", &roman)).ok && !maybe(&mine, &r("Daihakken", "別人", &roman)));
        assert!(!album(&mine, &r("Daihakken", "東京事変", &of(&|i| format!("Kyoku {i}"), 2.0))).ok);
        assert!(!album(&mine, &r("Daihakken", "東京事変", &of(&|i| format!("Kyoku {i} (Instrumental)"), 0.0))).ok);
        // 每首都一樣長的不算指紋；曲數少的不算
        let flat = local("大発見", "東京事変", "", &[("a", 90.0); 9]);
        assert!(!album(&flat, &r("Daihakken", "東京事変", &vec![("b".to_string(), 90.0); 9])).ok);
        let few = local("大発見", "東京事変", "", &nine[..5].iter().map(|x| (x.0.as_str(), x.1)).collect::<Vec<_>>());
        assert!(!album(&few, &r("Daihakken", "東京事変", &roman[..5])).ok);
        // 對方沒有曲長：曲名要全部對上
        let mut names = of(&|i| format!("曲{i}"), 0.0);
        names.iter_mut().for_each(|x| x.1 = 0.0);
        assert!(album(&mine, &r("大発見", "東京事変", &names)).ok && !album(&mine, &r("Daihakken", "東京事変", &names)).ok);
        names[3].0 = "まったく別の歌".into();
        assert!(!album(&mine, &r("大発見", "東京事変", &names)).ok);
    }

    #[test]
    fn same_name_is_not_enough() {
        let p = Person { key: names::key("高橋 洋子"), name: "高橋 洋子".into(), albums: [tkey("残酷な天使のテーゼ")].into(), ..Default::default() };
        let who = |groups: Value, rels: Value| json!({"name": "高橋洋子", "type": "Person", "release-groups": groups, "relations": rels});
        assert!(!person(&p, &who(json!([]), json!([]))));
        assert!(!person(&p, &who(json!([{"title": "別的專輯"}]), json!([]))));
        assert!(person(&p, &who(json!([{"title": "残酷な天使のテーゼ"}]), json!([]))));
        // 角色與聲優互相佐證
        let va = Person { key: names::key("花澤香菜"), cast: [names::key("千石 撫子")].into(), ..Default::default() };
        let mb = json!({"name": "花澤香菜", "type": "Person", "relations": [{"type": "voice actor", "artist": {"name": "千石撫子"}}]});
        assert!(person(&va, &mb));
        assert!(!person(&Person { cast: HashSet::new(), ..va.clone() }, &mb));
        assert!(!person(&Person { is_char: true, ..va }, &mb));
        // 誰都有的專輯名稱、和人名一樣的名稱不算證據；短的要兩張
        let ken = |mine: &[&str], theirs: &[&str]| person(&Person { key: names::key("佐藤健"), albums: mine.iter().map(|t| tkey(t)).collect(), ..Default::default() },
            &json!({"name": "佐藤健", "type": "Person", "release-groups": theirs.iter().map(|t| json!({"title": t})).collect::<Vec<_>>()}));
        for t in ["BEST", "THE BEST ALBUM", "ベストアルバム", "Single Collection", "佐藤健", "LOVE", "Vol.1"] {
            assert!(!ken(&[t], &[t]), "{t}");
        }
        assert!(ken(&["LOVE", "Dream"], &["Love", "DREAM"]) && ken(&["残酷な天使"], &["残酷な天使"]));
    }

    #[test]
    fn songs_that_prove_something() {
        let p = Person { key: names::key("春"), songs: ["オープニングテーマ", "Main Theme", "戦闘 (Instrumental)", "夜", "春", "シュガーソング -TV size-", "シュガーソング"].iter().map(|t| Song { title: t.to_string(), dur: 90.0, made: true }).collect(), ..Default::default() };
        assert_eq!(telling(&p, true).iter().map(|x| (x.1.as_str(), x.2.len())).collect::<Vec<_>>(), [("シュガーソング", 2), ("戦闘", 1)]);
        assert!(telling(&p, false).is_empty());
        let of = |l: &[(&str, bool)], asked, sole| convincing(&l.iter().map(|x| (tkey(x.0), x.1)).collect(), asked, sole);
        let hit = |l: &[(&str, bool)], asked| of(l, asked, false);
        assert!(of(&[("さよならの歌", false)], 3, true) && !of(&[("さよならの歌", false)], 4, true) && !of(&[("約束", false)], 1, true) && of(&[("約束", false), ("春風", false)], 5, true));
        assert!(!hit(&[], 1) && !hit(&[("約束", true)], 1) && !hit(&[("さよならの歌", false)], 1));
        assert!(hit(&[("さよならの歌", true)], 1) && hit(&[("シュガーソングとビターステップ", false)], 1));
        assert!(!hit(&[("シュガーソングとビターステップ", true)], 12));
        assert!(!hit(&[("約束", false), ("春風", false)], 2) && hit(&[("約束", false), ("さよなら", false)], 2) && hit(&[("約束", false), ("春風", false), ("夢幻", false)], 9));
    }

    #[test]
    fn songs_name_a_work_only_when_spelled_out() {
        for (t, want) in [
            ("unravel (TVアニメ「東京喰種」オープニングテーマ)", "東京喰種"), ("Cagayake!GIRLS(TVアニメ『けいおん!』OP)", "けいおん!"), ("前前前世 (映画「君の名は。」主題歌)", "君の名は。"), ("愛 (TBS系ドラマ「スマイル」第2話挿入歌)", "スマイル"), ("flos (アニメ「庭」より)", ""),
            // 引號裡是歌名、劇名或段落名
            ("TVアニメ主題歌「残酷な天使のテーゼ」", ""), ("TVアニメ「星の庭」", ""), ("ドラマ「約束の場所」エンディング", ""), ("ミニドラマ「夏休みの宿題」エンディング", ""), ("ゲーム「しりとり」 (主題歌)", ""), ("「夜に駆ける」主題歌", ""), ("星の庭 オリジナルサウンドトラック", ""), ("ドラマCD「旅」エンディングテーマ", ""),
        ] {
            assert_eq!(song_work(t).unwrap_or_default(), want, "{t}");
        }
    }

    /// 梶浦由記的別名裡登記著作品名。
    #[test]
    fn works_are_not_aliases() {
        let a = |n: &str, t: Value| json!({"name": n, "type": t});
        let who = json!({"name": "梶浦由記", "aliases": [a("Noir", Value::Null), a("Noir OST I", Value::Null), a("Noir OST II", Value::Null), a("かじうらゆき", Value::Null), a("Yuki Kajiura", json!("Artist name"))]});
        assert_eq!(other_names(&who).collect::<Vec<_>>(), ["かじうらゆき", "Yuki Kajiura"]);
        assert!(!same_name(&Person { key: names::key("Noir"), ..Default::default() }, &who));
        for ok in ["OSTER project", "Oster", "Sound Track Boys", "Frost"] {
            assert!(work_names(&[ok]).is_empty(), "{ok}");
        }
    }

    #[test]
    fn a_quick_look_misses_nothing() {
        for (title, key) in [("ＴＶアニメ「けいおん！！」", "けいおん"), ("ＳＴＥＩＮＳ；ＧＡＴＥ", "steinsgate"), ("ﾌﾙｰﾂﾊﾞｽｹｯﾄ", "フルーツバスケット"), ("FINAL FANTASY Ⅱ", "ii"), ("カ\u{3099}ールズ", "ガールズ"), ("Ｐｏｋéｍｏｎ", "pokémon"), ("「〇〇の庭」", "〇〇の庭")] {
            assert!(tkey(title).contains(key) && may_have(title, key), "{title}");
        }
        assert!(!may_have("TVアニメ「星の庭」オリジナル・サウンドトラック", "雨傘"));
    }

    /// 作品名最後一個字是日文時，一個字不只一個位元組。
    #[test]
    fn japanese_works_are_not_aliases() {
        for ost in ["進撃の巨人サウンドトラック", "進撃の巨人 サウンド・トラック", "進撃の巨人　サントラ", "進撃の巨人 OST"] {
            assert_eq!(work_names(&["さわのひろゆき", "進撃の巨人", ost]), HashSet::from(["進撃の巨人", ost]), "{ost}");
        }
    }

    #[test]
    fn works_named_in_titles() {
        for (t, want) in [
            ("TVアニメ「けものフレンズ」オリジナルサウンドトラック", vec!["けものフレンズ"]),
            ("TVアニメ『けいおん!』オープニングテーマ「Cagayake!GIRLS」", vec!["けいおん!"]),
            ("劇場版「空の境界」オリジナルサウンドトラック", vec!["空の境界"]),
            ("NieR Gestalt & Replicant Original Soundtrack", vec!["NieR Gestalt & Replicant"]),
            ("PS4ゲーム「ペルソナ5」サウンドトラック", vec!["ペルソナ5"]),
            ("ゼノブレイド オリジナル・サウンドトラック", vec!["ゼノブレイド"]),
            ("「化物語」音楽全集", vec![]),
            ("恋愛サーキュレーション", vec![]),
            ("Lost in the Forest", vec![]),
            ("Original Soundtrack", vec![]),
        ] {
            assert_eq!(works(t), want, "{t}");
        }
    }

    /// 只有自己成一個詞的「TV」「映畫」「PS4」才是種類；名稱剛好這樣開頭的不能切。英文的「Original 種類 Soundtrack」不是名稱的一部分。
    #[test]
    fn work_names_are_not_cut_short() {
        for (t, want) in [
            // 開頭
            ("PSYCHO-PASS Complete Original Soundtrack", "PSYCHO-PASS"),
            ("劇場版 PSYCHO-PASS サイコパス Original Soundtrack", "PSYCHO-PASS サイコパス"),
            ("THE FIRST SLAM DUNK オリジナルサウンドトラック", "THE FIRST SLAM DUNK"),
            ("「THE FIRST SLAM DUNK」オリジナルサウンドトラック", "THE FIRST SLAM DUNK"),
            ("THE 有頂天ホテル オリジナル・サウンドトラック", "THE 有頂天ホテル"),
            ("映画大好きポンポさん オリジナル・サウンドトラック", "映画大好きポンポさん"),
            ("ゲーム・オブ・スローンズ サウンドトラック", "ゲーム・オブ・スローンズ"),
            ("PC原人 オリジナル・サウンドトラック", "PC原人"),
            ("TVドラマ 東京ラブストーリー オリジナル・サウンドトラック", "東京ラブストーリー"),
            ("TVアニメ『「艦これ」いつかあの海で』オリジナルサウンドトラック", "「艦これ」いつかあの海で"),
            // 結尾
            ("Interstellar (Original Motion Picture Soundtrack)", "Interstellar"),
            ("300 Original Motion Picture Soundtrack", "300"),
            ("The Witcher 3: Wild Hunt (Original Game Soundtrack)", "The Witcher 3: Wild Hunt"),
            ("METAL GEAR SOLID ORIGINAL GAME SOUNDTRACK", "METAL GEAR SOLID"),
            ("Doctor Who: Original Television Soundtrack", "Doctor Who"),
            ("シティーハンター オリジナル・アニメーション・サウンドトラック", "シティーハンター"),
            ("幻想水滸伝 オリジナル・ゲーム・サントラ", "幻想水滸伝"),
            ("四月は君の嘘 ORIGINAL SONG & SOUNDTRACK", "四月は君の嘘"),
            ("Wicked: The Soundtrack", "Wicked"),
            // 沒關上的括號
            ("Stranger Things, Vol. 1 (A Netflix Original Series Soundtrack)", "Stranger Things, Vol. 1"),
            ("Bohemian Rhapsody (The Original Soundtrack)", "Bohemian Rhapsody"),
            // 本來就對的
            ("TVアニメ 蟲師 オリジナルサウンドトラック", "蟲師"), ("TVアニメけいおん! オリジナルサウンドトラック", "けいおん!"), ("劇場版BLEACH 地獄篇 サウンドトラック", "BLEACH 地獄篇"),
            ("アニメ【推しの子】 オリジナルサウンドトラック", "【推しの子】"), ("TV版エスカフローネ サウンドトラック", "エスカフローネ"), ("Bathe Soundtrack", "Bathe"),
            ("OVA HELLSING ORIGINAL SOUNDTRACK BLACK DOG", "HELLSING"), ("Fate/stay night [Heaven's Feel] Original Soundtrack", "Fate/stay night [Heaven's Feel]"), ("鋼の錬金術師 嘆きの丘(ミロス)の聖なる星 Original Soundtrack", "鋼の錬金術師 嘆きの丘(ミロス)の聖なる星"),
        ] {
            assert_eq!(works(t), [want], "{t}");
        }
        for t in ["The Original Soundtrack", "オリジナル・ゲーム・サウンドトラック"] {
            assert!(works(t).is_empty(), "{t} {:?}", works(t));
        }
    }

    #[test]
    fn staff_from_every_level() {
        let person = |t: &str, id: &str, n: &str| json!({"type": t, "target-type": "artist", "artist": {"id": id, "name": n}});
        let r = json!({"relations": [person("producer", "p", "製作人")], "media": [{"tracks": [
            {"recording": {"relations": [person("mix", "m", "混音師"), {"target-type": "work", "work": {"relations": [person("composer", "c", "作曲家")]}}]}},
            {"recording": {"relations": [{"target-type": "work", "work": {"relations": [person("composer", "c", "作曲家")]}}]}}]}]});
        assert_eq!(staff(&r).iter().map(|x| (x.role.as_str(), x.name.as_str())).collect::<Vec<_>>(), [("composer", "作曲家"), ("producer", "製作人"), ("mix", "混音師")]);
        assert_eq!(credited(&r).len(), 3);
    }
}
