//! 電台：從一首歌、一張專輯或一個人出發，用共同的人、作品、曲風與播放紀錄挑接下來的歌。
//!
//! 直接的共同點優先；用完了就往外走一層：合作過的人、同一部作品的其他演出者、同一位作曲者的其他歌手。年份只微調分數。
use crate::ext::{judge, local, songs, store, view};
use crate::library::{self as lib, Result};
use crate::text::norm;
use crate::{discs, editions, playlist, works};
use rayon::prelude::*;
use regex::Regex;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

const DAY: f64 = 86400.0;
/// 同一張專輯至少隔這麼多首
const GAP: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Artist,
    Char,
    Composer,
    Lyricist,
    Arranger,
    Work,
    Genre,
}

impl Kind {
    fn of(role: &str) -> Option<Self> {
        Some(match role {
            "artist" => Kind::Artist,
            "composer" => Kind::Composer,
            "lyricist" => Kind::Lyricist,
            "arranger" => Kind::Arranger,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Kind::Artist => "artist",
            Kind::Char => "char",
            Kind::Composer => "composer",
            Kind::Lyricist => "lyricist",
            Kind::Arranger => "arranger",
            Kind::Work => "work",
            Kind::Genre => "genre",
        }
    }

    pub(crate) fn weight(self) -> f64 {
        match self {
            Kind::Artist => 1.0,
            Kind::Composer => 0.95,
            Kind::Char => 0.8,
            Kind::Work => 0.8,
            Kind::Arranger => 0.6,
            Kind::Lyricist => 0.45,
            Kind::Genre => 0.25,
        }
    }
}

/// 種類與編號
pub(crate) type Feat = (Kind, u32);

/// 特徵都是小整數，用簡單的雜湊就夠；預設的雜湊佔掉選歌一半的時間。
#[derive(Default)]
pub(crate) struct Quick(u64);

impl std::hash::Hasher for Quick {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, b: &[u8]) {
        b.chunks(8).for_each(|b| self.write_u64(b.iter().fold(0, |n, b| n << 8 | u64::from(*b))));
    }
    fn write_u32(&mut self, n: u32) {
        self.write_u64(n.into());
    }
    fn write_isize(&mut self, n: isize) {
        self.write_u64(n as u64);
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(26) ^ n).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

pub(crate) type Map<K, V> = HashMap<K, V, std::hash::BuildHasherDefault<Quick>>;

/// 音樂庫裡至少要有這麼多張專輯說得出關聯，不夠就再往外走一層
const REACH: usize = 60;

pub(crate) struct Track {
    pub id: i64,
    pub album: i64,
    year: i64,
    /// 去掉版本說明與副標題的歌名，用來避開同一首歌
    song: String,
    lead: u32,
    /// 音樂庫裡有好幾位不同的作曲者寫過這個歌名
    common: bool,
    /// 伴奏、廣播劇、語音、廣播節目，除非出發點就是這種，否則少選
    pub odd: bool,
    /// 一百秒以內是 1，四十五秒以內是 2
    pub short: u8,
    /// 超過二十分鐘的曲子是 1。整張一檔、廣播節目、混音是 2：超過四十五分鐘，或很長又沒有作曲者
    pub long: u8,
    /// 配樂：沒有人唱
    score: bool,
    /// 在收起來的版本裡、主要版本也有的歌：主要版本那一首的編號，只選那一首。其他是 0
    pub main: i64,
    pub feats: Vec<Feat>,
}

/// 整個音樂庫的特徵。掃描後才需要重建。
pub struct Index {
    pub(crate) tracks: Vec<Track>,
    count: Map<Feat, u32>,
    /// 名字只用英文字母寫的人
    latin: HashSet<u32>,
    works: Vec<(String, String)>,
    genres: Vec<String>,
}

/// 專輯名稱說明是原聲帶。裡面也可能有主題曲，要再看演出者。
fn soundtrack(album: &str) -> bool {
    static SOUND: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)サウンド[・\s]*トラック|サントラ|sound\s*track|\bo\.?s\.?t\b|原聲|劇伴|音楽集|\bbgm\b|original score").expect("內建的規則"));
    SOUND.is_match(album)
}

/// 專輯名稱說是廣播劇、廣播節目（或伴奏）。
fn speech(album: &str) -> bool {
    matches!(told(album), Told::Odd) && !soundtrack(album)
}

/// 廣播劇、語音、廣播節目的說法，歌名不會這樣寫。
const SPOKEN: &str = r"(?:ミニ|ボイス|ヴォイス|オーディオ|サウンド|ラジオ|ショート|オリジナル|キャラクター|音声|朗読|特典|おまけ|下ろし)・?ドラマ|ドラマ(?:パート|トラック|編)|(?:システム|目覚まし|おはよう|おやすみ|アラーム|着信|特典|シチュエーション|下ろし|バレンタイン)・?ボイス|ボイス(?:集|コレクション|トラック|メッセージ|コメント)|(?:web|ウェブ|ネット|ミニ|出張)・?ラジオ|ラジオ(?:番組|トーク|コーナー|出張)|(?:ドラマ|drama|ボイス|ラジオ|トーク|dj)\s*cd";

/// 廣播劇、廣播節目 CD 裡的一段，像「第1話」「トラック3」；曲名說是主題歌的不算。
fn cast(title: &str, album: &str) -> bool {
    static CD: LazyLock<Regex> = LazyLock::new(|| Regex::new(SPOKEN).expect("內建的規則"));
    static SONG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)主題歌|挿入歌|劇中歌|テーマ|ソング|theme|song").expect("內建的規則"));
    CD.is_match(&album.nfkc().collect::<String>().to_lowercase()) && !SONG.is_match(title)
}

fn all<T>(db: &Connection, sql: &str, f: impl FnMut(&rusqlite::Row) -> rusqlite::Result<T>) -> Result<Vec<T>> {
    let mut q = db.prepare_cached(sql).map_err(|e| e.to_string())?;
    let r = q.query_map([], f).map_err(|e| e.to_string())?.collect::<rusqlite::Result<_>>();
    r.map_err(|e| e.to_string())
}

/// 歌名說這首是什麼。
enum Told {
    Song,
    /// 伴奏、廣播劇、語音、廣播節目
    Odd,
    /// 有「ドラマ」「ボイス」「ラジオ」，多半只是歌名：《ドラマチック》《トランジスタ・ラジオ》。`true` 是寫法不像歌，沒有作曲者就不是歌
    Talk(bool),
    /// 「曲カラオケ」「曲 (without 名字)」，內容是「曲」的鍵：同一張另外有「曲」才是伴奏
    Backing(String),
}

/// 伴奏與廣播劇的寫法要在附註（括號、波浪號、破折號）裡，或是歌名不會用的詞；看不出來的留給 `Index::build` 找別的證據。
/// 歌名與寫法的清單在 `eval/titles.txt`。
fn told(title: &str) -> Told {
    const NTH: &str = r"(?:ドラマ|ボイス|ラジオ)\s*(?::|第|その[\d一二三]|#|no\.|vol|track|\d|[前中後]編)";
    // 在哪裡都算
    static SURE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"inst[ru]{1,3}mental(?:[^i]|$)|(?:^|[^a-z])inst(?:[^a-z]|$)|off[\s_・-]*vocal|(?:^|[^a-z])vo(?:cals?)?\.?[\s-]*(?:(?:less|off|cut)(?:[^a-z]|$)|なし|無し|抜き)|(?:off|without|(?:^|[^a-z])(?:less|non?))[\s-]*vo(?:cals?)?(?:[^a-z'’]|$)|(?:^|[^ァ-ヺー])インスト[^ァ-ヺー]|[^ァ-ヺー]インスト$|インスト[ゥル]+メンタル|オフ[\s・]*(?:ボ|ヴォ)(?:ーカル|イス)|(?:ボ|ヴォ)(?:ーカル|イス)[\s・]*(?:レス|オフ|カット|なし|無し|抜き)|(?:オリジナル|ショート|ロング|フル|入り|用)・?カラオケ|(?:カラオケ|karaoke)[\s・]*(?:ver|バージョン|ヴァージョン)|.[「『]カラオケ[」』]$|guide melo|ガイドメロ").expect("內建的規則"));
    // 附註裡才算、歌名本身才算
    static NOTE: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"{SPOKEN}|^{NTH}|カラオケ|karaoke|卡拉\s?ok|^instru?(?:[^cu]|$)|^without\s+[^a-z\s]|^(?:(?:純|纯|原版|官方|純音樂|ktv)?伴[奏唱](?:版|帶|带|音樂|音乐)?|歌唱?(?:なし|無し|抜き)|back(?:ing)?[\s-]?tracks?(?: ver\S*)?|minus[\s-]one|マイナス・?ワン|ドラマ|ボイス|ラジオ)$")).expect("內建的規則"));
    static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"{SPOKEN}|{NTH}|(?:カラオケ|ドラマ|ボイス|ラジオ)\s*「|\s(?:カラオケ|伴[奏唱]版?)$|[^ -~]\s*karaoke$|^(?:ドラマ|ボイス)\s+[^ -~]|第\s*\d+\s*回.*ラジオ|ラジオ.*(?:第\s*\d+\s*回|#\s*\d)")).expect("內建的規則"));
    static TALK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:ドラマ|ボイス|ラジオ)\s*\d*$").expect("內建的規則"));
    // 「応援ボイス」「ドラマ Part1」「星の庭ラジオ (第1回)」
    static LIKELY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[ぁ-ねは-ゖ々\p{Han}]ボイス(?:$|[\s(])|(?:ドラマ|ボイス|ラジオ)[\s・(]*(?:(?:part|scene|episode)[\s.]*\d|その[\d一二三]|\d+\)|第\d+[回話]|本編|特別編|出張)|(?:本編|出張版)(?:ドラマ|ラジオ)").expect("內建的規則"));
    static TIE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"主題歌|挿入歌|劇中歌|(?:(?:テーマ|オープニング|エンディング)曲?|ソング|\bop|\bed|より)(?:「」)?$").expect("內建的規則"));
    static BACKING: LazyLock<Regex> = LazyLock::new(|| Regex::new("カラオケ|karaoke|伴[奏唱]|純音樂|纯音乐|without ").expect("內建的規則"));
    // 「カラオケ - 曲」
    static FRONT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:カラオケ|karaoke)[\s:-]+(.+)").expect("內建的規則"));
    static QUOTE: LazyLock<Regex> = LazyLock::new(|| Regex::new("「[^「」]*」|『[^『』]*』").expect("內建的規則"));
    // 大多數歌名一個相關的字都沒有；全形、半形與拆開的濁點，統一寫法之後才看得出來
    static ANY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)inst|vo|カラオケ|karaoke|卡拉|インスト|ーカル|melo|メロ|ドラマ|ボイス|ラジオ|cd|伴[奏唱]|純音樂|纯音乐|歌唱?[な無抜]|track|minus|マイナス|without|w/o|[Ａ-Ｚａ-ｚ\x{ff65}-\x{ff9f}\x{3099}]").expect("內建的規則"));
    if !ANY.is_match(title) {
        return Told::Song;
    }
    // 無伴奏是獨奏，不是伴奏
    let t = title.nfkc().collect::<String>().to_lowercase().replace("w/o", "without ").replace("無伴奏", "");
    if SURE.is_match(&t) {
        return Told::Odd;
    }
    let t = QUOTE.replace_all(&t, "「」");
    let (name, mut notes) = apart(&t);
    // 附註裡有引號或寫著「主題歌」的，說的是出處：「(ドラマ「星の庭」主題歌)」
    notes.retain(|n| !TIE.is_match(n) && (name.is_empty() || !n.contains('「')));
    let tied = TIE.is_match(name);
    if !tied && NAME.is_match(name) || notes.iter().any(|n| NOTE.is_match(n)) {
        return Told::Odd;
    }
    if !tied && ["ドラマ", "ボイス", "ラジオ"].iter().any(|w| name.contains(w)) || notes.iter().any(|n| TALK.is_match(n)) {
        return Told::Talk(LIKELY.is_match(&t));
    }
    if let Some(c) = FRONT.captures(&t) {
        return Told::Backing(judge::tkey(&c[1]));
    }
    if BACKING.is_match(&t) {
        let key = judge::tkey(BACKING.find(name).map_or(name, |m| &name[..m.start()]));
        if !key.is_empty() {
            return Told::Backing(key);
        }
    }
    Told::Song
}

/// 歌名與附註。附註在括號裡，或波浪號、斜線、破折號後面；破折號兩邊都是英數字時是字的一部分（Butter-Fly）。
fn apart(t: &str) -> (&str, Vec<&str>) {
    let (mut name, mut notes) = ("", Vec::new());
    let (mut from, mut inside, mut last) = (0, false, ' ');
    let mut all = t.char_indices().chain([(t.len(), '|')]).peekable();
    while let Some((i, c)) = all.next() {
        let word = |c: char| c.is_ascii_alphanumeric();
        let shut = ")]}>】〕〉》".contains(c);
        if shut || "([{<【〔〈《~〜/|".contains(c) || "-‐–—―−".contains(c) && !(word(last) && all.peek().is_some_and(|n| word(n.1))) {
            match t[from..i].trim() {
                "" => {}
                s if name.is_empty() && !inside => name = s,
                s => notes.push(s),
            }
            (from, inside) = ((i + c.len_utf8()).min(t.len()), !shut);
        }
        last = c;
    }
    (name, notes)
}

/// 沒有版本說明與副標題：那都要有括號、波浪號，或空白與接著的字母、破折號。大多數歌名都沒有，不必跑規則。
fn bare(t: &str) -> bool {
    let (mut gap, mut word) = (false, false);
    for c in t.chars() {
        match c {
            '(' | '（' | '[' | '【' | '<' | '＜' | '~' | '～' | '〜' => return false,
            '-' | '－' | '–' | '—' | 'ſ' => word = true,
            c if c.is_ascii_alphabetic() => word = true,
            c if c.is_whitespace() => gap = true,
            _ => {}
        }
    }
    !(gap && word)
}

/// 去掉歌名後面的版本說明，「恋 (TV Size)」和「恋 -Short ver.-」都當成「恋」。
pub(crate) fn plain(title: &str) -> &str {
    static VERSION: LazyLock<Regex> = LazyLock::new(|| {
        const WORDS: &str = r"\b(?:tv|short|full|long|movie|game|size|ver|version|remaster(?:ed)?|remix|mix|edit|live|acoustic|piano|instrumental|inst|karaoke|off[ -]?vocal|without|bonus|album|single)\b|サイズ|バージョン|ヴァージョン|リマスター|リミックス|カラオケ|ライブ|アコースティック|ボーカル";
        Regex::new(&format!(r"(?i)\s*(?:[(（\[【<＜][^()（）\[\]【】<>＜＞]*(?:{WORDS})[^()（）\[\]【】<>＜＞]*[)）\]】>＞]|\s[-－~～〜][^-－~～〜]*(?:{WORDS})[^-－~～〜]*[-－~～〜]?|\s(?:tv|short|full|long|movie|game|live|acoustic|remaster(?:ed)?)\s*(?:size|ver\.?|version|edit|mix)?)\s*$")).expect("內建的規則")
    });
    let mut t = title;
    if bare(t) {
        return t;
    }
    while let Some(m) = VERSION.find(t).filter(|m| m.start() > 0) {
        t = &t[..m.start()];
    }
    t
}

/// 再去掉括號、波浪號、破折號裡的副標題：「曲 ～MISATO～」「曲 (Cover)」都當成「曲」。
pub(crate) fn base(title: &str) -> &str {
    static SUB: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\s*(?:\([^()]*\)|（[^（）]*）|\[[^\[\]]*\]|【[^【】]*】|<[^<>]*>|＜[^＜＞]*＞|[~～〜][^~～〜]+[~～〜]?|\s[-－–—][^-－–—]+[-－–—])\s*$").expect("內建的規則")
    });
    if bare(title) {
        return title;
    }
    let mut t = plain(title);
    while let Some(m) = SUB.find(t).filter(|m| !judge::tkey(&t[..m.start()]).is_empty()) {
        t = plain(&t[..m.start()]);
    }
    t
}

/// 認出同一首歌用的鍵。只有符號的歌名（「♪」「……」）用符號本身。
fn song_key(title: &str) -> String {
    key_of(base(title))
}

fn key_of(t: &str) -> String {
    Some(judge::tkey(t)).filter(|k| !k.is_empty()).unwrap_or_else(|| norm(t))
}

/// 歌名前半段，斷在空格或斜線：「曲 MATSURI SPIRIT」的「曲」。太短的沒有意義。
fn heads(title: &str) -> impl Iterator<Item = String> + '_ {
    title.char_indices().filter(|(_, c)| c.is_whitespace() || matches!(c, '/' | '／')).map(|(i, _)| judge::tkey(&title[..i]))
        .filter(|h| h.chars().count() >= if h.is_ascii() { 10 } else { 4 })
}

impl Index {
    /// 同一首歌的不同版本或翻唱。歌名相同但作曲者不同的是兩首歌。
    pub(crate) fn same(&self, a: &Track, b: &Track) -> bool {
        if a.song != b.song || a.song.is_empty() {
            return false;
        }
        if a.lead != 0 && a.lead == b.lead {
            return true;
        }
        let who = |t: &Track, k: Kind| t.feats.iter().filter(|f| f.0 == k).map(|f| f.1).collect::<Vec<_>>();
        for kind in [Kind::Composer, Kind::Lyricist] {
            let (x, y) = (who(a, kind), who(b, kind));
            if x.is_empty() || y.is_empty() {
                continue; // 沒寫是誰，看下一項
            }
            if x.iter().any(|p| y.contains(p)) {
                return true;
            }
            // 日文歌名的翻唱常把作曲者寫成羅馬字，這時不能說是不同的人
            let latin = |l: &[u32]| l.iter().all(|p| self.latin.contains(p));
            if a.common || a.song.is_ascii() || a.song.chars().count() < 5 || latin(&x) == latin(&y) {
                return false;
            }
        }
        // 看不出作者：好幾個人寫過的歌名要另有證據，別的歌名當成同一首
        !a.common || a.album == b.album || who(a, Kind::Arranger).iter().any(|p| who(b, Kind::Arranger).contains(p))
    }

    pub fn build(db: &Connection, facets: &HashMap<i64, Value>) -> Result<Self> {
        let mut x = Self { tracks: Vec::new(), count: Map::default(), latin: HashSet::new(), works: Vec::new(), genres: Vec::new() };
        let mut by_album: HashMap<i64, Vec<Feat>> = HashMap::new();
        let mut known: HashMap<String, u32> = HashMap::new();
        for (key, name, album) in view::works(db)? {
            let i = *known.entry(key.clone()).or_insert_with(|| {
                x.works.push((key, name));
                x.works.len() as u32 - 1
            });
            by_album.entry(album).or_default().push((Kind::Work, i));
        }
        // 片頭曲、片尾曲、插入歌只有那一首算
        let mut by_song: HashMap<i64, Vec<Feat>> = HashMap::new();
        for t in songs::themes(db, "1", &[])? {
            let i = *known.entry(t.key.clone()).or_insert_with(|| {
                x.works.push((t.key, t.name));
                x.works.len() as u32 - 1
            });
            by_song.entry(t.id).or_default().push((Kind::Work, i));
        }
        known.clear();
        for (album, f) in facets {
            for g in f["genre"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                let i = *known.entry(g.to_lowercase()).or_insert_with(|| {
                    x.genres.push(g.into());
                    x.genres.len() as u32 - 1
                });
                by_album.entry(*album).or_default().push((Kind::Genre, i));
            }
        }
        x.latin = all(db, "SELECT id,name FROM people WHERE n>0", |r| Ok((r.get::<_, u32>(0)?, r.get::<_, Option<String>>(1)?.unwrap_or_default())))?.into_iter().filter(|p| p.1.is_ascii()).map(|p| p.0).collect();
        let mut parts: Vec<Vec<String>> = Vec::new();
        let homes = discs::homes(db)?;
        // 是不是伴奏與廣播劇看同一片裡的歌，不看整套
        let mut disc: Vec<i64> = Vec::new();
        let (mut talk, mut backing) = (Vec::new(), HashMap::new());
        // 有版權鎖、要密碼的放不出來，不推薦：電台連續挑到幾首就會停下來
        let list = all(db, &format!("SELECT t.id,t.album_id,t.title,COALESCE(t.dur,0),COALESCE(a.year,0) FROM tracks t JOIN albums a ON a.id=t.album_id WHERE {} IS NOT 1 ORDER BY t.id", crate::tags::BARRED),
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<String>>(2)?.unwrap_or_default(), r.get::<_, f64>(3)?, r.get::<_, i64>(4)?)))?;
        // 看歌名要跑很多條規則，是建索引最花時間的地方，分給每個核心做
        let read: Vec<_> = list.par_iter().map(|t| {
            let name = base(&t.2);
            (heads(name).collect::<Vec<_>>(), told(&t.2), key_of(name))
        }).collect();
        let names: HashMap<i64, String> = all(db, "SELECT id,title FROM albums", |r| Ok((r.get(0)?, r.get::<_, Option<String>>(1)?.unwrap_or_default())))?.into_iter().collect();
        let spoken: HashMap<i64, (bool, bool)> = names.par_iter().map(|(id, name)| (*id, (speech(name), soundtrack(name)))).collect();
        for ((id, album, title, dur, year), (heads, said, song)) in list.into_iter().zip(read) {
            parts.push(heads);
            // 剛才讀歌的時候還在、正好整理掉的，就沒有名稱
            let (spoken, score) = spoken.get(&album).copied().unwrap_or_default();
            let odd = matches!(said, Told::Odd);
            match said {
                Told::Talk(likely) => talk.push((x.tracks.len(), spoken || likely)),
                Told::Song if spoken && names.get(&album).is_some_and(|name| cast(&title, name)) => talk.push((x.tracks.len(), true)),
                Told::Backing(key) => drop(backing.insert(x.tracks.len(), key)),
                _ => {}
            }
            let long = if dur > 2700.0 || dur > 1200.0 && spoken { 2 } else { u8::from(dur > 1200.0) };
            let mut feats = by_album.get(&album).cloned().unwrap_or_default();
            feats.extend(by_song.remove(&id).unwrap_or_default());
            disc.push(album);
            let album = homes.get(&album).copied().unwrap_or(album);
            x.tracks.push(Track { id, album, year, odd, short: u8::from(dur > 0.0 && dur < 100.0) + u8::from(dur > 0.0 && dur < 45.0), long, score, song, lead: 0, common: false, main: 0, feats });
        }
        // 主要的演出者是排最前面的那位；其他的最後才排，不必先排好再讀
        let mut first: Vec<Option<Option<i64>>> = vec![None; x.tracks.len()];
        let mut last = (0, None);
        all(db, "SELECT track_id,person_id,role,char_id,pos FROM credits", |r| {
            let (id, person, char, pos): (i64, Option<u32>, Option<u32>, Option<i64>) = (r.get(0)?, r.get(1)?, r.get(3)?, r.get(4)?);
            if last.0 != id {
                last = (id, x.place(id)); // 同一首的多半連在一起
            }
            let (Some(i), Some(kind)) = (last.1, Kind::of(r.get_ref(2)?.as_str().unwrap_or_default())) else { return Ok(()) };
            let t = &mut x.tracks[i];
            if let Some(p) = person {
                if kind == Kind::Artist && first[i].is_none_or(|f| pos < f) {
                    first[i] = Some(pos);
                    t.lead = p;
                }
                t.feats.push((kind, p));
            }
            if let Some(c) = char {
                t.feats.push((Kind::Char, c));
            }
            Ok(())
        })?;
        // 名稱與長度對得上的才是同一首；特典與不同錄音只有收起來的版本才有，照樣選。多片套裝看整套，同名的先對同一片
        let bare = |t: &str| editions::letters(&editions::plain(t).0);
        for (id, main, a, b) in all(db, "WITH d(id,home,no) AS (SELECT album_id,main,no FROM lb_disc UNION ALL SELECT album_id,album_id,NULL FROM lb_same WHERE album_id NOT IN (SELECT album_id FROM lb_disc))
            SELECT t.id,m.id,t.title,m.title FROM lb_same e JOIN d x ON x.home=e.album_id JOIN d y ON y.home=e.main JOIN tracks t ON t.album_id=x.id JOIN tracks m ON m.album_id=y.id AND ABS(m.dur-t.dur)<=MAX(3,t.dur*0.02)
            WHERE e.main<>e.album_id AND t.dur>0 ORDER BY t.id,m.title<>t.title,COALESCE(y.no,m.disc) IS NOT COALESCE(x.no,t.disc)", |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<String>>(2)?.unwrap_or_default(), r.get::<_, Option<String>>(3)?.unwrap_or_default())))? {
            // 主要的那首放不出來時不算，不然兩首都不會被推薦
            let Some(i) = x.place(id).filter(|i| x.tracks[*i].main == 0 && x.place(main).is_some()) else { continue };
            if a == b || bare(&a) == bare(&b) {
                x.tracks[i].main = main;
                // 作曲者可能只寫在收起來的那張
                let feats = x.tracks[i].feats.clone();
                if let Some(m) = x.place(main) {
                    x.tracks[m].feats.extend(feats);
                }
            }
        }
        // 看歌名分不出來的：同一張別首寫了作曲者、這首沒有，或別首附了伴奏、這首沒有，才當成廣播劇或語音；同一張另有原曲的才是伴奏
        let made = |t: &Track| t.feats.iter().any(|f| f.0 == Kind::Composer);
        let backed: HashSet<(i64, &str)> = x.tracks.iter().zip(&disc).filter(|(t, _)| t.odd).map(|(t, d)| (*d, t.song.as_str())).collect();
        let sung = |t: &Track, d: i64| backed.contains(&(d, t.song.as_str()));
        let albums: HashSet<i64> = x.tracks.iter().zip(&disc).filter(|(t, d)| made(t) || !t.odd && sung(t, **d)).map(|x| *x.1).collect();
        let odd: Vec<usize> = talk.into_iter().filter(|(i, spoken)| {
            let t = &x.tracks[*i];
            !made(t) && !sung(t, disc[*i]) && (*spoken || albums.contains(&disc[*i]))
        }).map(|x| x.0).collect();
        odd.into_iter().for_each(|i| x.tracks[i].odd = true);
        if !backing.is_empty() {
            let own: HashSet<(i64, &str)> = x.tracks.iter().enumerate().filter(|(i, t)| !t.odd && !backing.contains_key(i)).map(|(i, t)| (disc[i], t.song.as_str())).collect();
            let found: Vec<(usize, String)> = backing.iter().filter(|(i, key)| own.contains(&(disc[**i], key.as_str()))).map(|(i, key)| (*i, key.clone())).collect();
            for (i, key) in found {
                (x.tracks[i].odd, x.tracks[i].song) = (true, key);
            }
        }
        x.tracks.iter_mut().filter(|t| t.long == 1 && !made(t)).for_each(|t| t.long = 2);
        // 原聲帶裡的歌曲：有作詞者、有角色，或演出者在別的專輯也唱歌而且不是這首的作曲編曲者
        let sings: HashSet<u32> = x.tracks.iter().filter(|t| !t.score && !t.odd && t.short < 2 && t.long == 0 && t.lead != 0 && !t.feats.iter().any(|f| f.1 == t.lead && matches!(f.0, Kind::Composer | Kind::Arranger))).map(|t| t.lead).collect();
        for t in x.tracks.iter_mut().filter(|t| t.score) {
            let own = t.feats.iter().any(|f| f.1 == t.lead && matches!(f.0, Kind::Composer | Kind::Arranger));
            t.score = !t.feats.iter().any(|f| matches!(f.0, Kind::Lyricist | Kind::Char)) && (own || !sings.contains(&t.lead));
        }
        for t in &mut x.tracks {
            t.feats.sort_by_key(|f| (f.0 as u8, f.1));
            t.feats.dedup();
            t.feats.shrink_to_fit();
            for f in &t.feats {
                *x.count.entry(*f).or_default() += 1;
            }
        }
        // 「曲 MATSURI SPIRIT」沒有任何標記；同一位作曲者另外有「曲」時才當成同一首
        let mut by: HashMap<&str, HashSet<u32>> = parts.iter().flatten().map(|h| (h.as_str(), HashSet::new())).collect();
        let composers = |t: &Track| t.feats.iter().filter(|f| f.0 == Kind::Composer).map(|f| f.1).collect::<Vec<_>>();
        for t in &x.tracks {
            if let Some(l) = by.get_mut(t.song.as_str()) {
                l.extend(composers(t));
            }
        }
        let same: Vec<(usize, String)> = parts.iter().enumerate().filter(|p| !p.1.is_empty()).filter_map(|(i, p)| {
            let who = composers(&x.tracks[i]);
            p.iter().find(|h| by.get(h.as_str()).is_some_and(|s| who.iter().any(|w| s.contains(w)))).map(|h| (i, h.clone()))
        }).collect();
        for (i, h) in same {
            x.tracks[i].song = h;
        }
        // 常見的歌名；只有符號的也算，不同的人都可能取
        let mut order: Vec<usize> = (0..x.tracks.len()).collect();
        order.par_sort_unstable_by(|a, b| x.tracks[*a].song.cmp(&x.tracks[*b].song).then(a.cmp(b)));
        let mut common: Vec<usize> = Vec::new();
        for same in order.chunk_by(|a, b| x.tracks[*a].song == x.tracks[*b].song) {
            let mut l: Vec<Vec<u32>> = Vec::new();
            for who in same.iter().filter(|_| same.len() > 1).map(|i| composers(&x.tracks[*i])).filter(|w| !w.iter().all(|p| x.latin.contains(p))) {
                match l.iter_mut().find(|g| who.iter().any(|p| g.contains(p))) {
                    Some(g) => g.extend(who),
                    None => l.push(who),
                }
            }
            if l.len() > 1 || !x.tracks[same[0]].song.contains(char::is_alphanumeric) {
                common.extend(same);
            }
        }
        common.into_iter().for_each(|i| x.tracks[i].common = true);
        Ok(x)
    }

    /// 這兩首是不是同一首歌的不同版本。
    pub fn alike(&self, a: i64, b: i64) -> bool {
        self.get(a).zip(self.get(b)).is_some_and(|(a, b)| self.same(a, b))
    }

    /// 這首歌的全部版本，包含自己。
    pub(crate) fn versions(&self, id: i64) -> HashSet<i64> {
        let all = self.get(id).into_iter().flat_map(|a| self.tracks.iter().filter(|b| self.same(a, b)));
        all.map(|t| t.id).chain([id]).collect()
    }

    /// 收起來的那張不播的，主要版本的那一首也是：作曲者可能只寫在收起來的那張。
    pub(crate) fn along(&self, mute: &mut HashSet<i64>) {
        let more: Vec<i64> = self.tracks.iter().filter(|t| t.main != 0 && mute.contains(&t.id)).map(|t| t.main).collect();
        mute.extend(more);
    }

    /// 選到的主要版本在沒接上的磁碟裡時，換成放得出來的那一份。
    pub(crate) fn at_hand(&self, db: &Connection, away: &[String], picks: &mut [(i64, Value)]) -> Result<()> {
        for (id, _) in picks {
            if gone(db, *id, away)? {
                for t in self.tracks.iter().filter(|t| t.main == *id) {
                    if !gone(db, t.id, away)? {
                        *id = t.id;
                        break;
                    }
                }
            }
        }
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    pub(crate) fn get(&self, id: i64) -> Option<&Track> {
        self.place(id).map(|i| &self.tracks[i])
    }

    /// 曲目依編號排好。
    fn place(&self, id: i64) -> Option<usize> {
        self.tracks.binary_search_by_key(&id, |t| t.id).ok()
    }

    /// 越少見的共同點越有意義：同一位作曲家比同樣是動畫歌曲重要。
    pub(crate) fn rarity(&self, f: Feat) -> f64 {
        let n = self.count.get(&f).copied().unwrap_or(1).max(1);
        ((self.tracks.len() as f64 + 1.0) / f64::from(n)).ln().clamp(0.05, 7.0) / 7.0
    }
}

/// 從這些歌開電台的第一首：先不選伴奏、廣播劇、說過不播的（歌含其他版本，也看專輯與人物）與沒接上的磁碟裡的。
/// 只剩這些時照原來的順序，還是先避開不播的。
/// 只看歌名、專輯名稱與有沒有作曲者，按下去就要出聲，不能等索引。
pub(crate) fn first(db: &Connection, ids: &[i64], away: &[String]) -> Result<Option<i64>> {
    let fewer: HashSet<String> = all(db, "SELECT COALESCE(t.title,'') FROM taste k JOIN files f ON f.path=k.path JOIN tracks t ON t.id=f.id WHERE k.v<0", |r| r.get::<_, String>(0))?.iter().map(|t| song_key(t)).collect();
    let off = crate::mute::tracks(db, f64::MAX)?;
    for id in ids.iter().filter(|i| !off.contains(i)) {
        let row = db.query_row("SELECT COALESCE(t.title,''),COALESCE(a.title,''),EXISTS(SELECT 1 FROM credits WHERE track_id=t.id AND role='composer') FROM tracks t JOIN albums a ON a.id=t.album_id WHERE t.id=?", [id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, bool>(2)?))).optional().map_err(|e| e.to_string())?;
        let Some((title, album, made)) = row else { continue };
        let odd = match told(&title) {
            Told::Odd => true,
            Told::Talk(likely) => !made && (likely || speech(&album)),
            Told::Song => !made && speech(&album) && cast(&title, &album),
            Told::Backing(_) => false,
        };
        if !odd && !fewer.contains(&song_key(&title)) && !gone(db, *id, away)? {
            return Ok(Some(*id));
        }
    }
    Ok(ids.iter().find(|i| !off.contains(i)).or(ids.first()).copied())
}

/// 檔案在沒接上的磁碟裡。`away` 是現在離線的資料夾。
fn gone(db: &Connection, id: i64, away: &[String]) -> Result<bool> {
    if away.is_empty() {
        return Ok(false);
    }
    let path: Option<String> = db.query_row("SELECT path FROM tracks WHERE id=?", [id], |r| r.get(0)).optional().map_err(|e| e.to_string())?;
    Ok(path.is_some_and(|p| away.iter().any(|r| lib::within(&p, r))))
}

/// 出發點。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Seed {
    Track(i64),
    Album(i64),
    Person(i64),
    List(i64),
    Tag(i64),
    /// `works::number`
    Work(i64),
}

impl Seed {
    pub fn load(v: &Value) -> Option<Self> {
        let n = |k: &str| v[k].as_i64();
        n("track").map(Seed::Track).or_else(|| n("album").map(Seed::Album)).or_else(|| n("person").map(Seed::Person)).or_else(|| n("list").map(Seed::List)).or_else(|| n("tag").map(Seed::Tag))
            .or_else(|| n("work").or_else(|| v["work"].as_str().map(works::number)).map(Seed::Work))
    }

    pub fn json(self) -> Value {
        match self {
            Seed::Track(i) => json!({"track": i}),
            Seed::Album(i) => json!({"album": i}),
            Seed::Person(i) => json!({"person": i}),
            Seed::List(i) => json!({"list": i}),
            Seed::Tag(i) => json!({"tag": i}),
            Seed::Work(i) => json!({"work": i}),
        }
    }

    /// 清單、標籤或作品裡的歌。
    pub fn members(self, db: &Connection) -> Result<Vec<i64>> {
        Ok(match self {
            Seed::List(i) => playlist::tracks(db, i)?,
            Seed::Tag(i) => playlist::tag_tracks(db, i)?,
            Seed::Work(i) => works::numbered(db, i)?.map(|w| works::tracks(db, &w)).transpose()?,
            _ => None,
        }.unwrap_or_default())
    }

    /// 顯示用的名稱；出發點已經不在音樂庫裡時沒有。
    pub fn title(self, db: &Connection) -> Result<Option<String>> {
        let (sql, id) = match self {
            Seed::Track(i) => ("SELECT title FROM tracks WHERE id=?", i),
            Seed::Album(i) => (concat!("SELECT ", lib::title!(), " FROM albums a WHERE a.id=? AND a.n>0"), i),
            Seed::Person(i) => ("SELECT name FROM people WHERE id=? AND n>0", i),
            Seed::List(i) => ("SELECT name FROM pl_list WHERE id=? AND gone IS NULL", i),
            Seed::Tag(i) => ("SELECT name FROM pl_tag WHERE id=? AND gone IS NULL", i),
            Seed::Work(i) => return Ok(works::numbered(db, i)?.map(|w| w.name)),
        };
        db.query_row(sql, [id], |r| r.get(0)).optional().map_err(|e| e.to_string())
    }
}

#[derive(Default)]
pub struct Profile {
    want: Map<Feat, f64>,
    /// 因為外部資料的關聯而加入的人：關係種類、從誰來的
    via: HashMap<u32, (String, u32)>,
    /// 往外走才碰到的共同點：分數，以及是透過哪一個走到的
    far: Map<Feat, (f64, Feat)>,
    year: Option<i64>,
    /// 出發的那首歌，它的其他版本也不再放
    start: Option<i64>,
    odd: bool,
    /// 出發點本身就是短曲、長曲、配樂；不是的話，這幾種要排很後面
    short: u8,
    long: u8,
    score: bool,
}

const PEOPLE: [Kind; 4] = [Kind::Artist, Kind::Composer, Kind::Lyricist, Kind::Arranger];

impl Profile {
    pub fn new(db: &Connection, x: &Index, seed: Seed) -> Result<Self> {
        Self::steered(db, x, seed, &[])
    }

    /// `queue` 裡說過「多播這類」的歌，也當成這個電台的出發點。
    pub fn steered(db: &Connection, x: &Index, seed: Seed, queue: &[i64]) -> Result<Self> {
        let from: Vec<&Track> = match seed {
            Seed::Track(i) => x.get(i).into_iter().collect(),
            Seed::Album(i) => { let i = discs::whole(db, i)?[0]; x.tracks.iter().filter(|t| t.album == i).collect() }
            Seed::Person(i) => x.tracks.iter().filter(|t| t.feats.iter().any(|f| i64::from(f.1) == i && !matches!(f.0, Kind::Work | Kind::Genre))).collect(),
            Seed::List(_) | Seed::Tag(_) | Seed::Work(_) => seed.members(db)?.into_iter().filter_map(|i| x.get(i)).collect(),
        };
        let many = |f: fn(&Track) -> bool| from.iter().filter(|t| f(t)).count();
        let most = |f: fn(&Track) -> bool| many(f) * 2 > from.len();
        // 五個樂章裡有一個超過二十分鐘，就算是聽長曲的
        let long = if most(|t| t.long > 1) { 2 } else { u8::from(many(|t| t.long == 1) * 5 >= from.len().max(1)) };
        // 附了伴奏的單曲不是伴奏：原曲也在裡面時只算原曲
        let own: HashSet<&str> = from.iter().filter(|t| !t.odd).map(|t| t.song.as_str()).collect();
        // 聲優的廣播劇常比歌多，從人出發時有歌就選歌
        let songs = many(|t| !t.odd);
        let odd = from.iter().filter(|t| t.odd && !own.contains(t.song.as_str())).count() > songs && (songs == 0 || !matches!(seed, Seed::Person(_)));
        let mut p = Self { odd, short: u8::from(most(|t| t.short > 0)) + u8::from(most(|t| t.short > 1)), long, score: most(|t| t.score), start: if let Seed::Track(i) = seed { Some(i) } else { None }, ..Self::default() };
        let mut n: Map<Feat, u32> = Map::default();
        from.iter().flat_map(|t| &t.feats).for_each(|f| *n.entry(*f).or_default() += 1);
        for (f, n) in n {
            let share = (f64::from(n) / from.len() as f64).sqrt();
            let own = matches!(seed, Seed::Person(i) if i == i64::from(f.1) && !matches!(f.0, Kind::Work | Kind::Genre));
            p.want.insert(f, f.0.weight() * x.rarity(f) * share * if own { 2.5 } else { 1.0 });
        }
        let mut years: Vec<i64> = from.iter().map(|t| t.year).filter(|y| *y > 0).collect();
        years.sort_unstable();
        // 一個人的作品跨很多年，中間那一年沒有意義
        p.year = years.get(years.len() / 2).copied().filter(|_| matches!(seed, Seed::Track(_) | Seed::Album(_)));
        // 同一個人換了工作也算：這首的編曲者替別人作的曲
        let direct: Vec<(Feat, f64)> = p.want.iter().filter(|(f, _)| PEOPLE.contains(&f.0)).map(|(f, w)| (*f, *w)).collect();
        for (f, w) in direct {
            for k in PEOPLE.into_iter().filter(|k| x.count.contains_key(&(*k, f.1))) {
                let v = w * 0.7 * k.weight() / f.0.weight();
                let e = p.want.entry((k, f.1)).or_insert(v);
                *e = e.max(v);
            }
        }
        for t in lib::rated(db)?.into_iter().filter(|s| s.1 > 0 && queue.contains(&s.0)).filter_map(|s| x.get(s.0)) {
            for f in t.feats.iter().filter(|f| f.0 != Kind::Genre) {
                *p.want.entry(*f).or_default() += f.0.weight() * x.rarity(*f) * 0.2;
            }
        }
        p.relate(db, x)?;
        p.spread(x);
        Ok(p)
    }

    /// 不從哪一首出發，而是直接給每個共同點的份量。
    pub(crate) fn of(x: &Index, want: Map<Feat, f64>) -> Self {
        let mut p = Self { want, long: 1, ..Self::default() }; // 長曲和一般的歌一樣看待
        p.spread(x);
        p
    }

    /// 往外走：先從直接的共同點走一層，說得出關聯的專輯還是太少才再走下一層。
    fn spread(&mut self, x: &Index) {
        let mut edge: Vec<(Feat, f64)> = self.want.iter().filter(|(f, _)| f.0 != Kind::Genre).map(|(f, w)| (*f, *w)).collect();
        for _ in 0..3 {
            edge.sort_by(|a, b| b.1.total_cmp(&a.1).then((a.0 .0 as u8, a.0 .1).cmp(&(b.0 .0 as u8, b.0 .1))));
            edge.truncate(200);
            let from: Map<Feat, f64> = edge.drain(..).collect();
            let mut together: Map<(Feat, Feat), u32> = Map::default();
            for t in &x.tracks {
                for f in t.feats.iter().filter(|f| from.contains_key(*f)) {
                    for g in t.feats.iter().filter(|g| g.0 != Kind::Genre && !self.want.contains_key(*g) && !self.far.contains_key(*g)) {
                        *together.entry((*f, *g)).or_default() += 1;
                    }
                }
            }
            let mut found: Map<Feat, (f64, Feat)> = Map::default();
            for ((f, g), n) in together {
                // 一起出現的比例越高，關係越近
                let near = f64::from(n) / (f64::from(x.count[&f]) * f64::from(x.count[&g])).sqrt();
                let w = from[&f] * 0.55 * g.0.weight() * x.rarity(g) * (0.4 + 0.6 * near);
                let e = found.entry(g).or_insert((w, f));
                if w > e.0 || (w == e.0 && (f.0 as u8, f.1) < (e.1 .0 as u8, e.1 .1)) {
                    *e = (w, f);
                }
            }
            if found.is_empty() {
                break;
            }
            edge = found.iter().map(|(g, w)| (*g, w.0)).collect();
            self.far.extend(found);
            let albums: HashSet<i64> = x.tracks.iter().filter(|t| self.fits(t) >= 1.0 && t.feats.iter().any(|f| f.0 != Kind::Genre && (self.want.contains_key(f) || self.far.contains_key(f)))).map(|t| t.album).collect();
            if albums.len() >= REACH {
                break;
            }
        }
    }

    /// 和出發點是不是同一類聲音。有人聲的歌出發時，配樂、短曲、長曲、伴奏都要排很後面。
    pub(crate) fn fits(&self, t: &Track) -> f64 {
        let mut n = 1.0;
        for (bad, much) in [(t.odd && !self.odd, 0.03), (t.score && !self.score, 0.01), (t.long > self.long, 0.03)] {
            if bad {
                n *= much;
            }
        }
        n * 0.03f64.powi(t.short.saturating_sub(self.short).into())
    }

    /// 顯示用的理由：往外走到的，說的是透過誰走到的。
    fn shown(&self, f: Feat) -> (bool, Feat) {
        self.far.get(&f).filter(|_| !self.want.contains_key(&f)).map_or((false, f), |x| (true, x.1))
    }

    /// 所屬團體、成員、合作關係：來自外部資料，而且已經用編號確認過是音樂庫裡的哪個人。
    fn relate(&mut self, db: &Connection, x: &Index) -> Result<()> {
        let mut who: Vec<(u32, f64)> = self.want.iter().filter(|(f, _)| matches!(f.0, Kind::Artist | Kind::Composer)).map(|(f, w)| (f.1, *w)).collect();
        who.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        who.truncate(8);
        for (id, w) in who {
            let Some((key, _)) = local::person_key(db, id.into())? else { continue };
            let Some(d) = store::get(db, "person", &key)?.filter(|p| p.state == "ok").map(|p| p.data) else { continue };
            for r in judge::list(&d, "rels").take(80) {
                let kind = r["type"].as_str().unwrap_or_default();
                if matches!(kind, "married" | "sibling" | "parent" | "involved with") {
                    continue;
                }
                let Some((other, _)) = local::who(db, r["ref"].as_str().unwrap_or_default())? else { continue };
                let Ok(other) = u32::try_from(other) else { continue };
                let f = (Kind::Artist, other);
                if other != id && !self.want.contains_key(&f) && x.count.contains_key(&f) {
                    self.want.insert(f, w * 0.6);
                    self.via.insert(other, (kind.into(), id));
                }
            }
        }
        Ok(())
    }

    /// 分數與最主要的理由。
    fn score(&self, t: &Track) -> (f64, Option<Feat>) {
        let (mut top, mut why) = (0.0, None);
        // 其餘的共同點只算最重要的三個，免得製作名單長的歌永遠排在前面
        let mut rest = [0.0f64; 3];
        let more = |rest: &mut [f64; 3], mut v: f64| rest.iter_mut().for_each(|r| if v > *r { std::mem::swap(r, &mut v) });
        for f in &t.feats {
            if let Some(w) = self.want.get(f) {
                if *w > top {
                    more(&mut rest, top);
                    (top, why) = (*w, Some(*f));
                } else {
                    more(&mut rest, *w);
                }
            }
        }
        let mut all = top + rest.iter().sum::<f64>();
        // 只有曲風相同，或沒有直接的共同點：看往外走一層碰到的
        if why.is_none_or(|f| f.0 == Kind::Genre) {
            (all, top) = (all * 0.1, top * 0.1);
            for f in &t.feats {
                if let Some((w, _)) = self.far.get(f).filter(|x| x.0 > top) {
                    (top, why) = (*w, Some(*f));
                }
            }
            all = all.max(top);
        }
        else {
            // 其餘的人和出發點的圈子有往來，比單獨一個共同點可靠
            let near = t.feats.iter().filter(|f| !self.want.contains_key(f)).filter_map(|f| self.far.get(f)).map(|x| x.0).fold(0.0, f64::max);
            all += near;
        }
        // 年份只微調，不能單獨當理由；什麼關聯都沒有的排在所有說得出理由的後面
        let near = self.year.filter(|_| t.year > 0).map_or(0.0, |y| (-((y - t.year).abs() as f64) / 5.0).exp());
        (if why.is_some() { all * (1.0 + 0.25 * near) } else { NONE * (0.2 + near) }, why)
    }
}

/// 沒有任何關聯的歌的分數；比任何有關聯的都低得多。
const NONE: f64 = 1e-7;

/// 播放紀錄與最愛。
pub struct Taste {
    pub(crate) plays: HashMap<i64, (i64, f64)>,
    pub(crate) liked: HashSet<i64>,
    /// 使用者說過多播（1）與不播（-1）的歌
    said: Vec<(i64, i64)>,
    /// 不播的歌、專輯與人物，見 `mute.rs`
    mute: HashSet<i64>,
    now: f64,
}

impl Taste {
    pub fn load(db: &Connection) -> Result<Self> {
        Self::at(db, lib::now())
    }

    /// 那個時候以前的紀錄。
    pub fn at(db: &Connection, now: f64) -> Result<Self> {
        let old = |t: &str| format!("{t}.at<{now}");
        // 搬來的次數沒有日期：算聽過，不會當成新歌推薦，也不算最近才聽
        let mut heard = crate::brought::own(db, |at| (at < now).then_some(1))?;
        for (path, n) in all(db, &format!("SELECT path,MAX(n) FROM (SELECT h.path,SUM(h.n) n FROM pl_heard h JOIN pl_batch b ON b.id=h.batch WHERE h.gone IS NULL AND {} GROUP BY h.batch,h.path) GROUP BY path", old("b")), |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
            let k = heard.entry(path).or_default();
            *k = (k.0 + n, k.1.max(0.0));
        }
        let mut plays = HashMap::with_capacity(heard.len());
        let mut at = db.prepare_cached("SELECT t.id FROM files f JOIN tracks t ON t.id=f.id WHERE f.path=?").map_err(|e| e.to_string())?;
        for (path, k) in heard {
            if let Some(id) = at.query_row([path], |r| r.get(0)).optional().map_err(|e| e.to_string())? {
                plays.insert(id, k);
            }
        }
        Ok(Self {
            plays,
            liked: all(db, &format!("SELECT t.id FROM likes l CROSS JOIN files f ON f.path=l.path JOIN tracks t ON t.id=f.id WHERE {}", old("l")), |r| r.get(0))?.into_iter().collect(),
            said: all(db, &format!("SELECT t.id,s.v FROM taste s CROSS JOIN files f ON f.path=s.path JOIN tracks t ON t.id=f.id WHERE {} ORDER BY t.id", old("s")), |r| Ok((r.get(0)?, r.get(1)?)))?,
            mute: crate::mute::tracks(db, now)?,
            now,
        })
    }

    /// 收起來的版本聽過、喜歡的，算在主要版本的那一首上，和專輯的播放次數一樣。
    pub(crate) fn on(mut self, x: &Index) -> Self {
        for t in x.tracks.iter().filter(|t| t.main != 0) {
            if let Some((n, at)) = self.plays.remove(&t.id) {
                let k = self.plays.entry(t.main).or_default();
                *k = (k.0 + n, k.1.max(at));
            }
            if self.liked.remove(&t.id) {
                self.liked.insert(t.main);
            }
        }
        x.along(&mut self.mute);
        self
    }

    /// 說過多播、不播的歌，它們的人與作品各加減多少。不播說的是那一首，對同一個人只有一點影響。
    fn lean(&self, x: &Index) -> Map<Feat, f64> {
        let mut out: Map<Feat, f64> = Map::default();
        for (t, v) in self.said.iter().filter_map(|(id, v)| Some((x.get(*id)?, *v))) {
            let mut seen = Vec::new();
            for f in t.feats.iter().filter(|f| f.0 != Kind::Genre) {
                if !seen.contains(&owner(*f)) {
                    seen.push(owner(*f));
                    *out.entry(owner(*f)).or_default() += f.0.weight() * if v > 0 { 0.3 } else { -0.2 };
                }
            }
        }
        out.values_mut().for_each(|v| *v = v.clamp(-1.0, 1.0));
        out
    }

    fn factor(&self, id: i64) -> f64 {
        let (n, at) = self.plays.get(&id).copied().unwrap_or((0, 0.0));
        let since = (self.now - at) / DAY;
        let fresh = if n == 0 || since > 14.0 { 1.0 } else if since > 1.0 { 0.75 } else { 0.15 };
        (1.0 + 0.08 * (n as f64).ln_1p() + if self.liked.contains(&id) { 0.15 } else { 0.0 }) * fresh
    }
}

/// 同一個人不論做什麼都算同一個。
pub(crate) fn owner(f: Feat) -> Feat {
    if PEOPLE.contains(&f.0) { (Kind::Artist, f.1) } else { f }
}

/// 剛放過的人與作品，越近壓得越多。
fn pressure(tail: &[&Track]) -> Map<Feat, f64> {
    let mut out = Map::default();
    for (far, t) in tail.iter().rev().take(12).enumerate() {
        for f in &t.feats {
            let much = match f.0 {
                Kind::Artist => 0.1,
                Kind::Composer => 0.1,
                Kind::Work => 0.3,
                Kind::Char => 0.1,
                Kind::Lyricist | Kind::Arranger | Kind::Genre => continue,
            };
            *out.entry(owner(*f)).or_insert(0.0) += much * 0.8f64.powi(far as i32);
        }
    }
    out
}

/// 挑出接下來的 `n` 首與各自的理由。`queue` 是已經在佇列裡的歌，依播放順序。
pub fn pick(x: &Index, p: &Profile, taste: &Taste, queue: &[i64], gone: &[i64], n: usize, rng: &mut fastrand::Rng) -> Vec<(i64, Option<Feat>)> {
    pick_from(x, p, taste, queue, gone, n, rng, &|_| 1.0)
}

/// 同 `pick`；`much` 是每首歌另外乘上的份量，零是不選。
#[allow(clippy::too_many_arguments)]
pub(crate) fn pick_from(x: &Index, p: &Profile, taste: &Taste, queue: &[i64], gone: &[i64], n: usize, rng: &mut fastrand::Rng, much: &dyn Fn(&Track) -> f64) -> Vec<(i64, Option<Feat>)> {
    // 音樂庫很小時才會重複，而且離上次越遠越好
    let half = x.tracks.iter().filter(|t| t.main == 0 && !taste.mute.contains(&t.id)).count() / 2;
    let recent = &queue[queue.len() - queue.len().min(half.min(3000))..];
    let used: HashSet<i64> = recent.iter().chain(gone).copied().collect();
    let mut songs: HashMap<&str, Vec<&Track>> = HashMap::new();
    for t in recent.iter().chain(gone).chain(&p.start).filter_map(|i| x.get(*i)) {
        songs.entry(&t.song).or_default().push(t);
    }
    // 不播的歌，換個版本也一樣不播
    let mut fewer: HashMap<&str, Vec<&Track>> = HashMap::new();
    for t in taste.said.iter().filter(|s| s.1 < 0).filter_map(|s| x.get(s.0)) {
        fewer.entry(&t.song).or_default().push(t);
    }
    let lean = taste.lean(x);
    let heard = |songs: &HashMap<&str, Vec<&Track>>, t: &Track| songs.get(t.song.as_str()).is_some_and(|l| l.iter().any(|o| x.same(o, t)));
    let mut last: Vec<(i64, u32)> = queue.iter().rev().take(40).rev().filter_map(|i| x.get(*i)).map(|t| (t.album, t.lead)).collect();
    let mut pool: Vec<(f64, &Track, Option<Feat>)> = x.tracks.iter().filter(|t| t.main == 0 && !used.contains(&t.id) && !taste.mute.contains(&t.id) && !heard(&fewer, t)).filter_map(|t| {
        let extra = much(t);
        if extra == 0.0 {
            return None;
        }
        let (s, why) = p.score(t);
        let said: f64 = if lean.is_empty() { 0.0 } else { t.feats.iter().filter_map(|f| lean.get(&owner(*f))).sum() };
        Some((s * extra * said.clamp(-1.5, 1.5).exp() * taste.factor(t.id) * p.fits(t) * (0.75 + 0.5 * rng.f64()), t, why))
    }).collect();
    // 放過的歌換個人唱也算放過；只剩這些時才再放
    if pool.iter().any(|c| !heard(&songs, c.1)) {
        pool.retain(|c| !heard(&songs, c.1));
    } else {
        songs.clear();
    }
    let best = |a: &(f64, &Track, Option<Feat>), b: &(f64, &Track, Option<Feat>)| b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal);
    // 每張專輯只留分數最高的幾首，才不會整個候選名單都是同一張
    pool.sort_by(best);
    let mut per: HashMap<i64, u8> = HashMap::new();
    pool.retain(|c| {
        let k = per.entry(c.1.album).or_default();
        *k += 1;
        *k <= 4
    });
    pool.truncate(600);
    let mut out: Vec<(i64, Option<Feat>)> = Vec::new();
    let mut tail: Vec<&Track> = queue.iter().rev().take(12).rev().filter_map(|i| x.get(*i)).collect();
    let before: Vec<Option<Feat>> = tail.iter().map(|t| p.score(t).1).collect();
    while out.len() < n && !pool.is_empty() {
        // 經由同一個人走到的，和直接因為這個人選的，算同一個理由
        let shown = |f: Option<Feat>| f.map(|f| p.shown(f).1);
        let mut reasons: Vec<_> = before.iter().map(|f| shown(*f)).collect();
        reasons.extend(out.iter().map(|o| shown(o.1)));
        let press = pressure(&tail);
        let value = |c: &(f64, &Track, Option<Feat>), gap: usize| {
            let near = &last[last.len() - last.len().min(gap)..];
            if heard(&songs, c.1) || near.iter().any(|l| l.0 == c.1.album) {
                return -1.0;
            }
            let times = |f: &dyn Fn(&(i64, u32)) -> bool| last.iter().rev().take(24).filter(|l| f(l)).count() as i32;
            let back_to_back = last.last().is_some_and(|l| l.1 == c.1.lead && l.1 != 0);
            // 同一個理由用太多次就換別的，不會整晚都是同一個人
            let reason = reasons.iter().rev().take(12).filter(|r| r.is_some() && **r == shown(c.2)).count() as i32;
            let same: f64 = c.1.feats.iter().filter_map(|f| press.get(&owner(*f))).sum();
            c.0 * (-same).exp() * 0.65f64.powi(reason.min(6)) * 0.6f64.powi(times(&|l| l.0 == c.1.album)) * 0.88f64.powi(times(&|l| l.1 == c.1.lead && l.1 != 0)) * if back_to_back { 0.7 } else { 1.0 }
        };
        // 音樂庫很小、怎麼選都會撞到時，才放寬間隔
        let hit = [GAP, 1, 0].iter().find_map(|gap| {
            pool.iter().enumerate().map(|(i, c)| (value(c, *gap), i)).filter(|v| v.0 >= 0.0).max_by(|a, b| a.0.total_cmp(&b.0)).map(|v| v.1)
        });
        let Some(i) = hit else { break };
        let (_, t, why) = pool.swap_remove(i);
        songs.entry(&t.song).or_default().push(t);
        last.push((t.album, t.lead));
        tail.push(t);
        out.push((t.id, why));
    }
    out
}

/// 理由換成介面看得懂的內容。
pub fn explain(db: &Connection, x: &Index, p: &Profile, picks: &[(i64, Option<Feat>)]) -> Result<Vec<(i64, Value)>> {
    let name = |id: u32| -> Result<Value> { Ok(Seed::Person(id.into()).title(db)?.map_or(Value::Null, Value::String)) };
    picks.iter().map(|(id, why)| {
        let v = match why {
            None => x.get(*id).filter(|t| t.year > 0 && p.year.is_some()).map_or(Value::Null, |t| json!({"k": "year", "name": t.year.to_string()})),
            // 往外走到的：和誰合作過，或同一部作品
            Some(f) if p.shown(*f).0 => match p.shown(*f).1 {
                (Kind::Work, i) => x.works.get(i as usize).map_or(Value::Null, |w| json!({"k": "near", "key": w.0, "name": w.1})),
                (_, i) => json!({"k": "with", "id": i, "name": name(i)?}),
            },
            Some((Kind::Work, i)) => x.works.get(*i as usize).map_or(Value::Null, |w| json!({"k": "work", "key": w.0, "name": w.1})),
            Some((Kind::Genre, i)) => x.genres.get(*i as usize).map_or(Value::Null, |g| json!({"k": "genre", "name": g})),
            Some((Kind::Artist, i)) if p.via.contains_key(i) => {
                let (rel, from) = &p.via[i];
                json!({"k": "rel", "rel": rel, "id": from, "name": name(*from)?})
            }
            Some((k, i)) => json!({"k": k.name(), "id": i, "name": name(*i)?}),
        };
        Ok((*id, v))
    }).collect()
}

/// 佇列快播完時，自動電台的出發點：最後幾首裡最多首來自同一張專輯就用專輯，否則用最後一首。
pub fn seed_of(db: &Connection, queue: &[i64]) -> Result<Option<Seed>> {
    let Some(last) = queue.last() else { return Ok(None) };
    let tail = &queue[queue.len() - queue.len().min(5)..];
    let album = |i: &i64| db.query_row(&format!("SELECT {} FROM tracks t WHERE t.id=?", lib::HOME), [i], |r| r.get::<_, i64>(0)).optional().map_err(|e| e.to_string());
    let Some(a) = album(last)? else { return Ok(None) };
    let same = tail.iter().map(album).collect::<Result<Vec<_>>>()?.iter().all(|x| *x == Some(a));
    Ok(Some(if same && tail.len() > 1 { Seed::Album(a) } else { Seed::Track(*last) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn library() -> Connection {
        let db = lib::connect(&tempfile::tempdir().unwrap().keep().join("library.db")).unwrap();
        for album in 0..400i64 {
            for n in 1..=3 {
                let title = if n == 3 { format!("曲{album} (off vocal)") } else { format!("曲{album}-{n}") };
                let t = json!({"ok": true, "title": title, "album": format!("TVアニメ「作品{}」 {album}", album % 80), "artist": [format!("演者{}", album % 40)], "composer": [format!("作曲{}", album % 25)],
                    "genre": "Anime", "year": 1990 + album % 30, "track": n, "dur": 240});
                db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/{album}/{n}.flac"), t.to_string())).unwrap();
            }
        }
        db
    }

    /// 有版權鎖的放不出來，不推薦；看不懂的舊檔案照舊。主要的那首放不出來時，另一個版本自己算。
    #[test]
    fn locked_songs_are_not_picked() {
        let mut db = lib::connect(&tempfile::tempdir().unwrap().keep().join("library.db")).unwrap();
        let add = |path: &str, ok: bool, dur: Value, title: &str| {
            let t = json!({"ok": ok, "title": title, "album": "集", "artist": ["甲"], "track": 1, "dur": dur});
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (path, t.to_string())).unwrap();
        };
        add("/a/1.wma", false, json!(200.0), "鎖");
        add("/a/2.tak", false, json!(200.0), "太舊");
        add("/b/3.wma", true, json!(200.0), "好");
        add("/b/4.flac", false, Value::Null, "看不懂");
        lib::rebuild(&mut db, &[]).unwrap();
        let x = Index::build(&db, &HashMap::new()).unwrap();
        let mut got: Vec<String> = x.tracks.iter().map(|t| db.query_row("SELECT path FROM tracks WHERE id=?", [t.id], |r| r.get(0)).unwrap()).collect();
        got.sort();
        assert_eq!(got, ["/b/3.wma", "/b/4.flac"]);
        // 有一筆紀錄壞掉時，其他的照常
        db.execute("UPDATE files SET tags='' WHERE path='/a/2.tak'", []).unwrap();
        assert_eq!(Index::build(&db, &HashMap::new()).unwrap().tracks.len(), 3);
        // 同一首的主要版本有鎖
        let id = |p: &str| db.query_row("SELECT id,album_id FROM tracks WHERE path=?", [p], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))).unwrap();
        let ((lock, a), (free, b)) = (id("/a/1.wma"), id("/b/3.wma"));
        db.execute("UPDATE tracks SET title='同一首' WHERE id IN (?,?)", (lock, free)).unwrap();
        db.execute("UPDATE tracks SET no=1", []).unwrap();
        db.execute_batch(&format!("DELETE FROM lb_same; INSERT INTO lb_same(album_id,main) VALUES({a},{a}),({b},{a});")).unwrap();
        let x = Index::build(&db, &HashMap::new()).unwrap();
        assert_eq!(x.get(free).unwrap().main, 0);
    }

    /// 建索引時音樂庫正好在整理：專輯換了編號、原本的那張不見了，不能因此出錯。
    #[test]
    fn albums_may_vanish_while_building() {
        let mut db = library();
        lib::rebuild(&mut db, &[]).unwrap();
        let path = std::path::PathBuf::from(db.path().unwrap());
        let stop = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                let db = lib::connect(&path).unwrap();
                let mut by = 1000;
                while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                    db.execute_batch(&format!("BEGIN IMMEDIATE; UPDATE albums SET id=id+{by}; UPDATE tracks SET album_id=album_id+{by}; COMMIT")).unwrap();
                    by = -by;
                }
            });
            let ok = (0..60).all(|_| std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| Index::build(&db, &HashMap::new()).unwrap().len())).is_ok_and(|n| n == 1200));
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
            assert!(ok);
        });
    }

    /// 連放兩小時以上：不重複、不連續同一張專輯、不混進伴奏，而且多半說得出理由。
    #[test]
    fn long_run_never_repeats() {
        let mut db = library();
        lib::rebuild(&mut db, &[]).unwrap();
        let x = Index::build(&db, &HashMap::new()).unwrap();
        assert_eq!(x.len(), 1200);
        let one = |sql: &str| db.query_row(sql, [], |r| r.get::<_, i64>(0)).expect(sql);
        let (song, album, singer) = (one("SELECT id FROM tracks WHERE title='曲7-1'"), one("SELECT album_id FROM tracks WHERE title='曲7-1'"), one("SELECT id FROM people WHERE name='演者7'"));
        let taste = Taste::load(&db).unwrap();
        for seed in [Seed::Track(song), Seed::Album(album), Seed::Person(singer)] {
            let p = Profile::new(&db, &x, seed).unwrap();
            let mut rng = fastrand::Rng::with_seed(7);
            let mut queue = vec![song];
            let mut reasons = 0;
            while queue.len() < 61 {
                let got = pick(&x, &p, &taste, &queue, &[], 12, &mut rng);
                assert_eq!(got.len(), 12);
                reasons += got.iter().filter(|g| g.1.is_some_and(|f| f.0 != Kind::Genre)).count();
                queue.extend(got.iter().map(|g| g.0));
            }
            assert_eq!(queue.iter().collect::<HashSet<_>>().len(), queue.len(), "{seed:?}");
            let albums: Vec<i64> = queue.iter().map(|i| x.get(*i).unwrap().album).collect();
            assert!(albums.windows(GAP).all(|w| w.iter().collect::<HashSet<_>>().len() == GAP), "{seed:?}");
            assert!(queue.iter().filter(|i| x.get(**i).unwrap().odd).count() <= 3, "{seed:?}");
            assert!(reasons >= 20, "{seed:?} {reasons}");
            let why = explain(&db, &x, &p, &pick(&x, &p, &taste, &[song], &[], 5, &mut rng)).unwrap();
            assert!(why.iter().all(|w| w.1["name"].is_string()), "{why:?}");
        }
    }

    #[test]
    fn versions_are_the_same_song() {
        for t in ["恋 (TV Size)", "恋 -Short ver.-", "恋 (Remastered)", "恋【TVサイズ】", "恋 〜Piano Ver.〜", "恋 (Remix) [Live]", "恋 TV size", "恋（off vocal ver.）"] {
            assert_eq!(plain(t), "恋", "{t}");
        }
        for t in ["恋", "恋 (Alive)", "Short Story", "夜明け〜光〜", "(Live)", "A-B-C", "My Life"] {
            assert_eq!(plain(t), t);
        }
    }

    /// 同一首歌的翻唱與版本，一個電台只放一次；作曲者不同的同名歌不算。
    #[test]
    fn covers_of_one_song_play_once() {
        for (t, want) in [("残酷な天使のテーゼ (Cover)", "残酷な天使のテーゼ"), ("残酷な天使のテーゼ ～MISATO Version", "残酷な天使のテーゼ"), ("残酷な天使のテーゼ〜カバー〜 [2009]", "残酷な天使のテーゼ"),
            ("夢 -piano-", "夢"), ("〜光〜", "〜光〜"), ("(Live)", "(Live)"), ("A-B-C", "A-B-C"), ("曲7-1", "曲7-1")] {
            assert_eq!(base(t), want, "{t}");
        }
        let mut db = library();
        let add = |i: i64, title: &str, artist: &str, composer: &str| {
            let t = json!({"ok": true, "title": title, "album": format!("翻唱{i}"), "artist": [artist], "composer": [composer], "track": 1, "dur": 240});
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/x{i}.flac"), t.to_string())).unwrap();
        };
        let covers = ["残酷な天使のテーゼ", "残酷な天使のテーゼ (Cover)", "残酷な天使のテーゼ ～MISATO Version", "残酷な天使のテーゼ MATSURI SPIRIT", "残酷な天使のテーゼ/祭", "残酷な天使のテーゼ [2009ver.]", "残酷な天使のテーゼ〜夜〜"];
        for (i, t) in covers.iter().enumerate() {
            add(i as i64, t, &format!("翻唱者{i}"), "大森俊之");
        }
        add(20, "残酷な天使のテーゼ", "Someone", "Toshiyuki Omori");
        add(21, "残酷な天使のテーゼ", "沒寫作曲者", "");
        add(22, "Dreamer", "甲", "大森俊之");
        add(23, "Dreamer", "乙", "別的作曲者");
        lib::rebuild(&mut db, &[]).unwrap();
        let x = Index::build(&db, &HashMap::new()).unwrap();
        let title = |i: i64| db.query_row("SELECT title FROM tracks WHERE id=?", [i], |r| r.get::<_, String>(0)).unwrap();
        let ids: Vec<i64> = lib::ids(&db, "SELECT id FROM tracks WHERE title LIKE '残酷%' ORDER BY id", vec![]).unwrap();
        assert_eq!(ids.len(), 9);
        for a in &ids {
            assert!(x.same(x.get(ids[0]).unwrap(), x.get(*a).unwrap()), "{}", title(*a));
        }
        let d = lib::ids(&db, "SELECT id FROM tracks WHERE title='Dreamer'", vec![]).unwrap();
        assert!(!x.same(x.get(d[0]).unwrap(), x.get(d[1]).unwrap()));
        let taste = Taste::load(&db).unwrap();
        for seed in &ids {
            let p = Profile::new(&db, &x, Seed::Track(*seed)).unwrap();
            // 佇列裡沒有出發點時也一樣
            for start in [vec![*seed], vec![]] {
                let mut queue = start;
                for luck in 0..5 {
                    queue.extend(pick(&x, &p, &taste, &queue, &[], 8, &mut fastrand::Rng::with_seed(luck)).iter().map(|g| g.0));
                }
                assert!(queue.len() >= 40 && queue.iter().filter(|i| *i != seed && ids.contains(i)).count() == 0, "{:?}", queue.iter().map(|i| title(*i)).collect::<Vec<_>>());
            }
        }
        // 從作曲者出發：最多一次
        let p = Profile::new(&db, &x, Seed::Person(lib::ids(&db, "SELECT id FROM people WHERE name='大森俊之'", vec![]).unwrap()[0])).unwrap();
        let got = pick(&x, &p, &taste, &[], &[], 40, &mut fastrand::Rng::with_seed(3));
        assert_eq!(got.iter().filter(|g| ids.contains(&g.0)).count(), 1);
    }

    #[test]
    fn recent_plays_wait_and_tiny_libraries_still_work() {
        let mut db = library();
        db.execute("DELETE FROM files WHERE path NOT LIKE '/1/%' AND path NOT LIKE '/41/%'", []).unwrap();
        lib::rebuild(&mut db, &[]).unwrap();
        let x = Index::build(&db, &HashMap::new()).unwrap();
        let all: Vec<i64> = x.tracks.iter().map(|t| t.id).collect();
        let p = Profile::new(&db, &x, Seed::Track(all[0])).unwrap();
        db.execute("INSERT INTO plays SELECT path,? FROM tracks", [lib::now()]).unwrap();
        let taste = Taste::load(&db).unwrap();
        assert!(taste.factor(all[0]) < 0.3);
        // 全部都放過了，仍然接得下去，但不會馬上重播剛才那首
        let got = pick(&x, &p, &taste, &all, &[], 2, &mut fastrand::Rng::with_seed(1));
        assert!(!got.is_empty() && got.iter().all(|g| g.0 != all[all.len() - 1]));
        assert!(pick(&x, &p, &taste, &[], &[], 50, &mut fastrand::Rng::with_seed(1)).len() <= all.len());
        assert_eq!(seed_of(&db, &all[..3]).unwrap(), Some(Seed::Album(x.tracks[0].album)));
        assert_eq!(seed_of(&db, &[all[0], all[5]]).unwrap(), Some(Seed::Track(all[5])));
        assert_eq!(seed_of(&db, &[]).unwrap(), None);
        let got = pick(&x, &p, &taste, &[], &all[..3], 50, &mut fastrand::Rng::with_seed(1));
        assert!(!got.is_empty() && got.iter().all(|g| !all[..3].contains(&g.0)), "拿掉的不再回來");
    }

    /// 不播的那首（含其他版本）不再出現，多播的會帶進同一類；取消後和原本一樣。
    #[test]
    fn taste_steers_and_can_be_undone() {
        let mut db = library();
        lib::rebuild(&mut db, &[]).unwrap();
        let x = Index::build(&db, &HashMap::new()).unwrap();
        let one = |t: &str| db.query_row("SELECT id FROM tracks WHERE title=?", [t], |r| r.get::<_, i64>(0)).unwrap();
        let start = one("曲7-1");
        let play = |queue: &[i64]| {
            let p = Profile::steered(&db, &x, Seed::Track(start), queue).unwrap();
            pick(&x, &p, &Taste::load(&db).unwrap(), queue, &[], 30, &mut fastrand::Rng::with_seed(5)).iter().map(|g| g.0).collect::<Vec<_>>()
        };
        let plain = play(&[start]);
        lib::rate(&db, plain[0], -1).unwrap();
        assert!(!play(&[start]).contains(&plain[0]));
        lib::rate(&db, plain[0], 0).unwrap();
        assert_eq!(play(&[start]), plain);
        // 演者13 和出發點沒有關係
        let other = one("曲13-1");
        let lead = |l: &[i64]| l.iter().filter(|i| x.get(**i).unwrap().lead == x.get(other).unwrap().lead).count();
        let before = lead(&play(&[start, other]));
        lib::rate(&db, other, 1).unwrap();
        assert!(lead(&play(&[start, other])) > before);
        lib::rate(&db, other, -1).unwrap();
        assert_eq!(lib::rated(&db).unwrap(), [(other, -1)]);
    }

    /// 關聯很少的出發點：先往外走一層，不能只靠同一年；有人聲的歌不接配樂與短曲。
    #[test]
    fn few_links_walk_outwards_before_the_year() {
        let mut db = lib::connect(&tempfile::tempdir().unwrap().keep().join("library.db")).unwrap();
        let mut n = 0;
        let mut add = |album: String, title: &str, artist: String, more: Value, year: i64, dur: i64| {
            n += 1;
            let mut t = json!({"ok": true, "title": format!("{title}{n}"), "album": album, "artist": [artist], "year": year, "track": 1, "dur": dur});
            t.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/{n}.flac"), t.to_string())).unwrap();
        };
        // 出發點：這位演出者只有兩首，作曲者另外替六個人寫過歌，那些人又各有自己的歌
        add("出發".into(), "起點", "演者一".into(), json!({"composer": ["作者甲"], "lyricist": ["作詞乙"]}), 1995, 250);
        add("出發二".into(), "另一首", "演者一".into(), json!({"composer": ["作者丙"]}), 1997, 250);
        for i in 0..6 {
            add(format!("合作{i}"), "合作曲", format!("歌者{i}"), json!({"composer": ["作者甲"]}), 2005, 240);
            for k in 0..8 {
                add(format!("歌者{i}之{k}"), "自己的歌", format!("歌者{i}"), json!({"composer": [format!("別人{i}-{k}")]}), 2010, 240);
            }
        }
        // 同一年、毫無關聯的很多；其中有配樂和短曲。作者甲自己也有配樂
        for i in 0..300 {
            add(format!("無關{i}"), "無關", format!("路人{i}"), json!({"composer": [format!("路人作者{i}")]}), 1995, 240);
        }
        for i in 0..30 {
            add(format!("TVアニメ「戰鬥{i}」オリジナルサウンドトラック"), "配樂", "作者甲".into(), json!({"composer": ["作者甲"]}), 1995, 150);
            add(format!("片段{i}"), "短曲", format!("歌者{}", i % 6), json!({"composer": ["作者甲"]}), 1995, 40);
        }
        lib::rebuild(&mut db, &[]).unwrap();
        let x = Index::build(&db, &HashMap::new()).unwrap();
        let one = |sql: &str| db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
        let start = one("SELECT id FROM tracks WHERE title='起點1'");
        let p = Profile::new(&db, &x, Seed::Track(start)).unwrap();
        for luck in 0..20 {
            let mut queue = vec![start];
            let mut rng = fastrand::Rng::with_seed(luck);
            while queue.len() < 41 {
                let got = pick(&x, &p, &Taste::load(&db).unwrap(), &queue, &[], 8, &mut rng);
                for (id, why) in explain(&db, &x, &p, &got).unwrap() {
                    let title: String = db.query_row("SELECT title FROM tracks WHERE id=?", [id], |r| r.get(0)).unwrap();
                    assert!(why["k"] != "year" && why["name"].is_string(), "{title} {why}");
                    assert!(!title.starts_with("無關") && !title.starts_with("配樂") && !title.starts_with("短曲"), "第 {} 首 {title} {why}", queue.len());
                }
                queue.extend(got.iter().map(|g| g.0));
            }
        }
        // 出發點就是配樂時照樣接配樂
        let score = Seed::Track(one("SELECT id FROM tracks WHERE title LIKE '配樂%' LIMIT 1"));
        let p = Profile::new(&db, &x, score).unwrap();
        let got = pick(&x, &p, &Taste::load(&db).unwrap(), &[], &[], 8, &mut fastrand::Rng::with_seed(1));
        assert!(got.iter().filter(|g| x.get(g.0).unwrap().score).count() >= 4);
        // 真的什麼關聯都沒有：仍然接得下去，這時才會用年份
        let alone = Seed::Track(one("SELECT id FROM tracks WHERE title LIKE '無關%' LIMIT 1"));
        let p = Profile::new(&db, &x, alone).unwrap();
        let got = pick(&x, &p, &Taste::load(&db).unwrap(), &[], &[], 10, &mut fastrand::Rng::with_seed(1));
        assert!(got.len() == 10 && got.iter().filter(|g| g.1.is_none()).all(|g| x.get(g.0).unwrap().year == 1995));
    }

    /// 「空」有好幾個人寫過，沒寫作曲者的那首要有別的證據才算同一首；只有一個人寫過的歌名維持原樣。
    #[test]
    fn common_titles_need_evidence() {
        let mut db = lib::connect(&tempfile::tempdir().unwrap().keep().join("library.db")).unwrap();
        for (i, (title, album, artist, composer, arranger)) in [("空", "一", "甲", "作者甲", "編者甲"), ("空", "二", "乙", "作者乙", "編者乙"), ("空", "三", "丙", "", ""), ("空 (Cover)", "四", "丁", "", "編者甲"), ("空 (Off Vocal)", "二", "戊", "", ""),
            ("雪の歌", "五", "甲", "作者甲", ""), ("雪の歌", "六", "丙", "", "")].into_iter().enumerate() {
            let t = json!({"ok": true, "title": title, "album": album, "artist": [artist], "composer": [composer], "arranger": [arranger], "track": i + 1, "dur": 200});
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/{i}.flac"), t.to_string())).unwrap();
        }
        lib::rebuild(&mut db, &[]).unwrap();
        let x = Index::build(&db, &HashMap::new()).unwrap();
        let same = |a: i64, b: i64| x.alike(a + 1, b + 1);
        assert!(!same(0, 1) && !same(0, 2) && !same(1, 2));
        assert!(same(0, 3) && same(1, 4) && same(5, 6));
    }

    #[test]
    fn songs_on_a_soundtrack_are_still_songs() {
        for t in ["TVアニメ「星」オリジナル・サウンドトラック", "星 Original Soundtrack", "星 O.S.T.", "劇伴集"] {
            assert!(soundtrack(t), "{t}");
        }
        assert!(!soundtrack("Lost Song") && !soundtrack("BEST") && !soundtrack("Ghost"));
        let mut db = lib::connect(&tempfile::tempdir().unwrap().keep().join("library.db")).unwrap();
        for (i, (album, title, artist, composer)) in [("單曲", "歌", "歌者", "作者"), ("星 サウンドトラック", "主題曲", "歌者", "作者"), ("星 サウンドトラック", "戰鬥", "作者", "作者"), ("星 サウンドトラック", "日常", "作者", "")].into_iter().enumerate() {
            let t = json!({"ok": true, "title": title, "album": album, "artist": [artist], "composer": [composer], "track": i + 1, "dur": 200});
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/{i}.flac"), t.to_string())).unwrap();
        }
        lib::rebuild(&mut db, &[]).unwrap();
        let x = Index::build(&db, &HashMap::new()).unwrap();
        assert_eq!(x.tracks.iter().map(|t| t.score).collect::<Vec<_>>(), [false, false, true, true]);
    }

    /// 每首放進平常會在的專輯：歌與伴奏有作曲者，寫了原曲的，原曲在同一張；廣播劇與語音沒有作曲者，同一張另有主題歌。
    /// 正常的歌另外放一份在整張都沒寫作曲者的專輯。
    #[test]
    fn titles_tell_songs_from_backing_tracks() {
        let mut db = lib::connect(&tempfile::tempdir().unwrap().keep().join("library.db")).unwrap();
        let all: Vec<(&str, &str)> = include_str!("../eval/titles.txt").lines().filter_map(|l| l.split_once(' ')).filter(|l| ["-", "+", "*"].contains(&l.0)).collect();
        for (i, (mark, l)) in all.iter().enumerate() {
            let (title, own) = l.split_once(" ← ").unwrap_or((l, "主題歌"));
            for (n, title, composer) in [(1, title, if *mark == "*" { "" } else { "作者" }), (2, own, "作者"), (3, title, ""), (4, own, "")] {
                let t = json!({"ok": true, "title": title, "album": format!("專輯{i}-{}", n / 3), "artist": ["歌者"], "composer": [composer], "track": n, "dur": 240});
                db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/{i:04}/{n}.flac"), t.to_string())).unwrap();
            }
        }
        lib::rebuild(&mut db, &[]).unwrap();
        let x = Index::build(&db, &HashMap::new()).unwrap();
        let odd = |i: usize, n: i64| x.get(db.query_row("SELECT id FROM tracks WHERE path=?", [format!("/{i:04}/{n}.flac")], |r| r.get(0)).unwrap()).unwrap().odd;
        let wrong: Vec<String> = all.iter().enumerate().filter(|(i, l)| odd(*i, 1) != (l.0 != "-") || l.0 == "-" && odd(*i, 3)).map(|(_, l)| format!("{} {}", l.0, l.1)).collect();
        assert!(all.len() > 600 && wrong.is_empty(), "{} 首裡判錯 {} 首\n{}", all.len(), wrong.len(), wrong.join("\n"));
    }

    /// 每張專輯：名稱與歌，＊開頭的不是歌、（）裡是作曲者。回傳判錯的。
    fn misjudged(albums: &[(&str, &[&str])]) -> Vec<String> {
        let mut db = lib::connect(&tempfile::tempdir().unwrap().keep().join("library.db")).unwrap();
        for (a, (album, songs)) in albums.iter().enumerate() {
            for (n, s) in songs.iter().enumerate() {
                let (title, composer) = s.trim_start_matches('＊').split_once('（').map_or((s.trim_start_matches('＊'), ""), |(t, c)| (t, c.trim_end_matches('）')));
                let t = json!({"ok": true, "title": title, "album": album, "albumartist": [format!("團體{a}")], "artist": ["歌者"], "composer": [composer], "track": n + 1, "dur": 240});
                db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/{a:02}/{n:02}.flac"), t.to_string())).unwrap();
            }
        }
        lib::rebuild(&mut db, &[]).unwrap();
        let x = Index::build(&db, &HashMap::new()).unwrap();
        let odd = |a: usize, n: usize| x.get(db.query_row("SELECT id FROM tracks WHERE path=?", [format!("/{a:02}/{n:02}.flac")], |r| r.get(0)).unwrap()).unwrap().odd;
        albums.iter().enumerate().flat_map(|(a, l)| l.1.iter().enumerate().map(move |(n, s)| (a, n, l.0, *s))).filter(|(a, n, _, s)| odd(*a, *n) != s.starts_with('＊')).map(|(_, _, album, s)| format!("《{album}》{s}")).collect()
    }

    /// 整張都沒寫作曲者的廣播劇與語音：看寫法，或別的歌都附了伴奏、只有它沒有。自己附了伴奏的一定是歌。
    #[test]
    fn speech_without_any_composer_is_still_found() {
        let wrong = misjudged(&[
            ("角色歌", &["歌一", "歌二", "＊クリスマスドラマ", "＊歌一 (off vocal)", "＊歌二 (off vocal)"]),
            ("單曲", &["ラジオ日和", "夜のドラマ", "＊ラジオ日和 (off vocal)", "＊夜のドラマ (off vocal)"]),
            ("寫了一半", &["歌三（作者）", "真夜中ラジオ", "＊歌三 -Instrumental-（作者）", "＊真夜中ラジオ -Instrumental-"]),
            ("特典", &["＊応援ボイス", "＊お目覚めボイス (春香)", "＊告白ボイス 春香編", "＊ドラマ Part1", "＊ドラマ・その2", "＊ドラマ (3)", "＊ドラマ本編", "＊星の庭ラジオ (第1回)", "＊星の庭ラジオ 出張版"]),
            ("歌集", &["風のボイス", "インナーボイス", "ボイスパーカッション", "ラジオその後", "ドラマ Partner", "ラジオ (2020 ver.)", "神話ドラマ", "ラジオ〜君に届け〜"]),
        ]);
        assert!(wrong.is_empty(), "判錯：{}", wrong.join("、"));
    }

    /// 廣播劇與廣播節目的 CD：曲名沒說，也沒有作曲者的不是歌。主題歌照樣是歌；原聲帶、主題歌單曲、演奏專輯不受影響。
    #[test]
    fn drama_cds_are_not_songs() {
        let wrong = misjudged(&[
            ("ドラマCD「星の庭」第1巻", &["＊プロローグ", "＊第1話 はじまりの朝", "＊トラック3", "＊キャストフリートーク", "主題歌「星の歌」", "星の歌（作者）", "月の歌", "＊月の歌 (off vocal)"]),
            ("ＤＪＣＤ「星の庭放送局」Vol.1", &["＊第1回", "＊ふつおたコーナー"]),
            ("Webラジオ「星の庭放送局」テーマソング「ハロー」", &["ハロー", "さよなら"]),
            ("ドラマCD「星の庭」主題歌集", &["星の歌", "月の歌"]),
            ("TVドラマ「星の庭」オリジナル・サウンドトラック", &["夜の街", "朝の光"]),
            ("ラジオから聴こえた名曲", &["朝", "夜"]),
            ("ドラマ「星の庭」スペシャルアルバム", &["夜の街", "朝の光"]),
            ("FMラジオ「星の庭」選曲集", &["夜の街", "朝の光"]),
            ("Instrumental Works", &["朝", "夜"]),
        ]);
        assert!(wrong.is_empty(), "判錯：{}", wrong.join("、"));
    }

    /// 套裝裡每一片自己看：別片寫了作曲者，不能讓這一片沒寫的歌變成廣播劇；別片有原曲，這一片的也不是伴奏。
    #[test]
    fn each_disc_of_a_set_is_judged_on_its_own() {
        let mut db = lib::connect(&tempfile::tempdir().unwrap().keep().join("library.db")).unwrap();
        for (d, composer, titles) in [(1, "作者", ["歌一", "歌二"]), (2, "", ["ラジオ日和", "歌一カラオケ"])] {
            for (n, title) in titles.iter().enumerate() {
                let t = json!({"ok": true, "title": title, "album": format!("星の箱 Disc {d}"), "artist": ["歌者"], "composer": [composer], "track": n + 1, "dur": 240});
                db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/箱/{d}/{n}.flac"), t.to_string())).unwrap();
            }
        }
        lib::rebuild(&mut db, &[]).unwrap();
        let x = Index::build(&db, &HashMap::new()).unwrap();
        assert!(x.tracks.len() == 4 && x.tracks.iter().all(|t| t.album == x.tracks[0].album && !t.odd), "{:?}", x.tracks.iter().map(|t| (t.album, t.odd)).collect::<Vec<_>>());
    }

    /// 從聲優開電台：廣播劇比歌多，也從歌開始、接的都是歌。從廣播劇 CD 出發的，第一首還是廣播劇。
    #[test]
    fn a_voice_actor_starts_with_songs() {
        let acts: Vec<String> = (1..=9).map(|n| format!("第{n}話")).collect();
        let acts: Vec<(&str, i64)> = acts.iter().map(|a| (a.as_str(), 300)).collect();
        let (db, who) = discs(&[("ドラマCD「星の庭」", "", &acts), ("單曲一", "作曲甲", &[("歌一", 240), ("歌一 (off vocal)", 240)]), ("單曲二", "作曲甲", &[("歌二", 240), ("歌二 (off vocal)", 240)]), ("單曲三", "作曲甲", &[("歌三", 240)])]);
        let x = Index::build(&db, &HashMap::new()).unwrap();
        // 開三十次電台，前三首裡不是歌的各幾次
        let count = |seed: Seed| {
            let p = Profile::new(&db, &x, seed).unwrap();
            let mut n = [0; 3];
            for luck in 0..30 {
                let first = crate::server::first_song(&db, seed, &[]).unwrap().unwrap();
                for (k, id) in [first].into_iter().chain(pick(&x, &p, &Taste::load(&db).unwrap(), &[first], &[], 2, &mut fastrand::Rng::with_seed(luck)).iter().map(|g| g.0)).enumerate() {
                    n[k] += usize::from(!db.query_row("SELECT title IN ('歌一','歌二','歌三') FROM tracks WHERE id=?", [id], |r| r.get::<_, bool>(0)).unwrap());
                }
            }
            n
        };
        let cd = Seed::Album(db.query_row("SELECT id FROM albums WHERE title LIKE 'ドラマCD%'", [], |r| r.get(0)).unwrap());
        assert_eq!((count(who), count(cd)[0]), ([0; 3], 30));
    }

    /// 角色歌單曲附短劇與伴奏：從這張出發不等於想聽伴奏。整張都是伴奏時才接伴奏。
    #[test]
    fn a_single_with_backing_tracks_is_not_a_backing_start() {
        let mut db = library();
        for (album, titles) in [("單曲", vec!["歌一", "歌二", "ミニドラマ「放課後」", "歌一 (off vocal)", "歌二 (off vocal)"]), ("伴奏集", vec!["歌一 (off vocal)", "歌二 (off vocal)"])] {
            for (n, title) in titles.iter().enumerate() {
                let t = json!({"ok": true, "title": title, "album": album, "artist": ["演者3"], "composer": ["作曲3"], "track": n + 1, "dur": 240});
                db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/{album}/{n}.flac"), t.to_string())).unwrap();
            }
        }
        lib::rebuild(&mut db, &[]).unwrap();
        let x = Index::build(&db, &HashMap::new()).unwrap();
        let backing = |album: &str| {
            let seed = Seed::Album(db.query_row("SELECT id FROM albums WHERE title=?", [album], |r| r.get(0)).unwrap());
            let p = Profile::new(&db, &x, seed).unwrap();
            pick(&x, &p, &Taste::load(&db).unwrap(), &[], &[], 40, &mut fastrand::Rng::with_seed(1)).iter().filter(|g| x.get(g.0).unwrap().odd).count()
        };
        assert_eq!((backing("單曲"), backing("伴奏集") > 5), (0, true));
    }

    /// 長度和是不是伴奏是兩回事：從長曲、短曲出發，會接長曲、短曲，不會混進伴奏、廣播劇與整張一檔。
    #[test]
    fn long_and_short_starts_keep_backing_tracks_out() {
        let mut db = library();
        let mut n = 0;
        let mut add = |title: String, album: String, who: i64, composer: Value, dur: i64| {
            n += 1;
            let t = json!({"ok": true, "title": title, "album": album, "artist": [format!("演者{}", who % 40)], "composer": composer, "track": n, "dur": dur});
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/長短/{n}.flac"), t.to_string())).unwrap();
        };
        for i in 0..150 {
            let by = json!([format!("作曲{}", i % 25)]);
            (0..4).for_each(|k| add(format!("組曲{i}-{k}"), format!("組曲集{i}"), i, by.clone(), if k == 0 { 1500 } else { 300 }));
            add(format!("第{i}話"), format!("物語{i}"), i, json!([]), 1500);
            add(format!("全曲{i}"), format!("全曲集{i}"), i, by.clone(), 3600);
            add(format!("短曲{i}"), format!("短曲集{i}"), i, by, 30);
        }
        lib::rebuild(&mut db, &[]).unwrap();
        let x = Index::build(&db, &HashMap::new()).unwrap();
        let one = |sql: &str| db.query_row(sql, [], |r| r.get::<_, i64>(0)).expect(sql);
        let title = |i: i64| db.query_row("SELECT title FROM tracks WHERE id=?", [i], |r| r.get::<_, String>(0)).unwrap();
        // 長曲、伴奏、廣播劇、整張一檔、短曲各幾首
        let play = |seed: Seed| {
            let (p, taste) = (Profile::new(&db, &x, seed).unwrap(), Taste::load(&db).unwrap());
            let mut sum = [0; 5];
            for luck in 0..5 {
                for t in pick(&x, &p, &taste, &[], &[], 40, &mut fastrand::Rng::with_seed(luck)).iter().map(|g| title(g.0)) {
                    let hit = [t.starts_with("組曲") && t.ends_with("-0"), t.ends_with("(off vocal)"), t.starts_with('第'), t.starts_with("全曲"), t.starts_with("短曲")];
                    sum.iter_mut().zip(hit).for_each(|(n, h)| *n += u32::from(h));
                }
            }
            sum
        };
        let (long, album, song, short) = (play(Seed::Track(one("SELECT id FROM tracks WHERE title='組曲7-0'"))), play(Seed::Album(one("SELECT album_id FROM tracks WHERE title='組曲7-0'"))),
            play(Seed::Track(one("SELECT id FROM tracks WHERE title='曲7-1'"))), play(Seed::Track(one("SELECT id FROM tracks WHERE title='短曲7'"))));
        println!("長曲、伴奏、廣播劇、整張一檔、短曲：從長曲 {long:?}，從有長曲的專輯 {album:?}，從一般的歌 {song:?}，從短曲 {short:?}");
        assert!([long, album, song, short].iter().all(|s| s[1..4].iter().sum::<u32>() <= 2), "混進伴奏、廣播劇或整張一檔");
        assert!(long[0] >= 10 && album[0] >= 10 && short[4] >= 10 && song[4] == 0);
    }

    /// 歌名只有符號時也認得是哪一首：少播有用、一個電台只放一次。都叫「♪」的不同歌、不同的符號不算同一首。
    #[test]
    fn titles_made_of_symbols_are_still_songs() {
        let mut db = lib::connect(&tempfile::tempdir().unwrap().keep().join("library.db")).unwrap();
        let songs = [("♪", "演者1", "作曲1"), ("♪ (TV Size)", "演者1", "作曲1"), ("♪", "演者2", "作曲2"), ("！", "演者3", ""), ("!", "演者3", ""), ("？", "演者3", ""), ("……", "演者4", ""), ("……", "演者5", ""), ("1/3", "演者6", ""), ("出發", "演者7", "")];
        for (i, (title, artist, composer)) in songs.into_iter().enumerate() {
            let t = json!({"ok": true, "title": title, "album": format!("專輯{i}"), "artist": [artist], "composer": [composer], "track": 1, "dur": 240});
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/{i}.flac"), t.to_string())).unwrap();
        }
        lib::rebuild(&mut db, &[]).unwrap();
        let x = Index::build(&db, &HashMap::new()).unwrap();
        let ids = lib::ids(&db, "SELECT id FROM tracks ORDER BY path", vec![]).unwrap();
        let p = Profile::new(&db, &x, Seed::Track(ids[9])).unwrap();
        let play = || {
            let mut l: Vec<usize> = pick(&x, &p, &Taste::load(&db).unwrap(), &[], &[], 20, &mut fastrand::Rng::with_seed(1)).iter().filter_map(|g| ids.iter().position(|i| *i == g.0)).collect();
            l.sort_unstable();
            l
        };
        let all = play();
        lib::rate(&db, ids[3], -1).unwrap();
        let start = first(&db, &[ids[3], ids[5]], &[]).unwrap();
        [1, 5, 6, 8].iter().for_each(|i| lib::rate(&db, ids[*i], -1).unwrap());
        let left = play();
        assert!(all.len() == 7 && [2, 5, 6, 7, 8].iter().all(|i| all.contains(i)) && start == Some(ids[5]) && left == [2, 7], "開電台排了 {all:?}；按過少播還排 {left:?}；第一首 {start:?}");
    }

    /// 專輯名稱、作曲者與歌（名稱、長度）
    type Disc<'a> = (&'a str, &'a str, &'a [(&'a str, i64)]);

    /// 都是「演者甲」的；名稱去掉版本字樣後相同的，會自動歸在一起。
    fn discs(list: &[Disc]) -> (Connection, Seed) {
        let mut db = lib::connect(&tempfile::tempdir().unwrap().keep().join("library.db")).unwrap();
        for (i, (album, composer, songs)) in list.iter().enumerate() {
            for (n, (title, dur)) in songs.iter().enumerate() {
                let t = json!({"ok": true, "title": title, "album": album, "artist": ["演者甲"], "composer": [composer], "track": n + 1, "dur": dur});
                db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/{i}/{n}.flac"), t.to_string())).unwrap();
            }
        }
        lib::rebuild(&mut db, &[]).unwrap();
        let who = db.query_row("SELECT id FROM people WHERE name='演者甲'", [], |r| r.get(0)).unwrap();
        (db, Seed::Person(who))
    }

    /// 收起來的版本：主要版本也有的歌只選主要的那首，第一首也是；特典與不同錄音照樣選得到。
    #[test]
    fn hidden_editions_give_way_to_the_main_one() {
        let one = [("星1", 240), ("星2", 250), ("星3", 260), ("星4", 300), ("♪", 200), ("特典の歌", 200), ("星2 (Live)", 250)];
        let two = [("星1", 241), ("星2", 250), ("星3 (2019 Remaster)", 260), ("星4", 330), ("！", 200)];
        let (mut db, who) = discs(&[("星", "", &one), ("星 [Hi-Res]", "", &two)]);
        let ids = lib::ids(&db, "SELECT id FROM albums ORDER BY title", vec![]).unwrap();
        // 按下電台一百次，收起來的那張選到哪些歌
        let hidden = |db: &Connection, main: i64| {
            let x = Index::build(db, &HashMap::new()).unwrap();
            let (p, taste) = (Profile::new(db, &x, who).unwrap(), Taste::load(db).unwrap());
            let mut out: HashMap<String, u32> = HashMap::new();
            for luck in 0..100 {
                let first = crate::server::first_song(db, who, &[]).unwrap().unwrap();
                for (n, id) in [first].into_iter().chain(pick(&x, &p, &taste, &[], &[], 20, &mut fastrand::Rng::with_seed(luck)).iter().map(|g| g.0)).enumerate() {
                    let (title, album) = db.query_row("SELECT title,album_id FROM tracks WHERE id=?", [id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))).unwrap();
                    if album != main { *out.entry(if n == 0 { "第一首".into() } else { title }).or_default() += 1 }
                }
            }
            let mut out: Vec<(String, u32)> = out.into_iter().collect();
            out.sort();
            out
        };
        let names = |l: &[(String, u32)]| l.iter().map(|k| k.0.clone()).collect::<Vec<_>>();
        crate::editions::change(&mut db, "merge", &ids).unwrap();
        crate::editions::change(&mut db, "main", &ids[1..]).unwrap();
        let n = hidden(&db, ids[1]);
        assert_eq!(names(&n), ["♪", "星2 (Live)", "星4", "特典の歌"], "一百次裡選到收起來的 {n:?}");
        // 換一張當主要的就換過來；拆開後兩張都選
        crate::editions::change(&mut db, "main", &ids[..1]).unwrap();
        assert_eq!(names(&hidden(&db, ids[0])), ["星4", "！"]);
        crate::editions::change(&mut db, "split", &ids).unwrap();
        assert_eq!(names(&hidden(&db, ids[1])).len(), 8);
    }

    /// 多片套裝有兩個版本時，收起來的每一片都讓給主要的那一套，不只第一片：選歌、第一首，以及主要的那套沒接上時。
    #[test]
    fn every_disc_of_a_hidden_set_gives_way() {
        let mut db = lib::connect(&tempfile::tempdir().unwrap().keep().join("library.db")).unwrap();
        for (rate, place) in [(44100, "/CD"), (96000, "/高解析")] {
            for d in 1..=3 {
                for (n, dur) in [("序", 60), ("星", 200), ("海", 250)] {
                    // 每一片都有同名、同長度的「序」
                    let title = if n == "序" { n.to_string() } else { format!("{n}の歌{}", ["甲", "乙", "丙"][d - 1]) };
                    let t = json!({"ok": true, "title": title, "album": "星の箱", "albumartist": ["歌者"], "artist": ["歌者"], "disc": d, "track": dur, "dur": dur, "rate": rate, "bits": 16});
                    db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("{place}/星の箱 CD{d}/{dur}.flac"), t.to_string())).unwrap();
                }
            }
        }
        lib::rebuild(&mut db, &[]).unwrap();
        assert_eq!((discs::sets(&db).unwrap().len(), editions::hidden(&db).unwrap().len()), (2, 1), "兩套，一套收起來");
        let x = Index::build(&db, &HashMap::new()).unwrap();
        let path = |id: i64| db.query_row("SELECT path FROM tracks WHERE id=?", [id], |r| r.get::<_, String>(0)).unwrap();
        for t in &x.tracks {
            let want = if path(t.id).starts_with("/CD") { path(t.id).replace("/CD/", "/高解析/") } else { String::new() };
            assert_eq!(if t.main == 0 { String::new() } else { path(t.main) }, want, "{}", path(t.id));
        }
        let who = Seed::Person(db.query_row("SELECT id FROM people WHERE name='歌者'", [], |r| r.get(0)).unwrap());
        for _ in 0..40 {
            assert!(path(crate::server::first_song(&db, who, &[]).unwrap().unwrap()).starts_with("/高解析"));
        }
        // 主要的那套拔掉了：每一首都換成另一套同一片的
        let mut picks: Vec<(i64, Value)> = x.tracks.iter().filter(|t| t.main == 0).map(|t| (t.id, Value::Null)).collect();
        let want: Vec<String> = picks.iter().map(|p| path(p.0).replace("/高解析/", "/CD/")).collect();
        x.at_hand(&db, &["/高解析".to_string()], &mut picks).unwrap();
        assert_eq!(picks.iter().map(|p| path(p.0)).collect::<Vec<_>>(), want);
    }

    /// 作曲者只寫在收起來的那張、而他是不播的：主要的那首也是他寫的，不能因為他選到。
    #[test]
    fn a_muted_composer_on_the_hidden_edition_counts() {
        let songs = [("星1", 240), ("星2", 250), ("星3", 260)];
        let (db, who) = discs(&[("星", "", &songs), ("星 [Hi-Res]", "作曲甲", &songs), ("別張", "作曲乙", &[("海", 200)])]);
        let x = Index::build(&db, &HashMap::new()).unwrap();
        let play = || pick(&x, &Profile::new(&db, &x, who).unwrap(), &Taste::load(&db).unwrap().on(&x), &[], &[], 9, &mut fastrand::Rng::with_seed(1)).iter().map(|g| db.query_row("SELECT title FROM tracks WHERE id=?", [g.0], |r| r.get::<_, String>(0)).unwrap()).collect::<Vec<_>>();
        assert_eq!(play().len(), 4);
        let composer = db.query_row("SELECT id FROM people WHERE name='作曲甲'", [], |r| r.get(0)).unwrap();
        crate::mute::set(&db, "person", composer, true).unwrap();
        assert_eq!(play(), ["海"]);
        crate::mute::set(&db, "person", composer, false).unwrap();
        assert_eq!(play().len(), 4);
    }

    /// 整個音樂庫只有一張的兩個版本：放完一輪再從頭，不會選不出來。作曲者只寫在收起來的那張時，一樣靠他選到主要的那首。
    #[test]
    fn the_main_edition_takes_over() {
        let songs = [("星1", 240), ("星2", 250), ("星3", 260)];
        let (db, who) = discs(&[("星", "", &songs), ("星 [Hi-Res]", "作曲甲", &songs)]);
        let x = Index::build(&db, &HashMap::new()).unwrap();
        let main = lib::ids(&db, "SELECT t.id FROM tracks t JOIN albums a ON a.id=t.album_id WHERE a.title='星' ORDER BY t.id", vec![]).unwrap();
        let p = Profile::new(&db, &x, who).unwrap();
        let mut queue = Vec::new();
        for luck in 0..30 {
            queue.extend(pick(&x, &p, &Taste::load(&db).unwrap(), &queue, &[], 1, &mut fastrand::Rng::with_seed(luck)).iter().map(|g| g.0));
        }
        assert!(queue.len() == 30 && queue.iter().all(|i| main.contains(i)), "主要的是 {main:?}：{queue:?}");
        let composer = db.query_row("SELECT id FROM people WHERE name='作曲甲'", [], |r| r.get::<_, u32>(0)).unwrap();
        assert!(main.iter().all(|i| x.get(*i).unwrap().feats.contains(&(Kind::Composer, composer))));
    }
}
