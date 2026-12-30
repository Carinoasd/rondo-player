//! 打一句話就放歌：把「麻枝准 2000 年代 片尾曲 沒聽過的 10 首」拆成條件，找出符合的歌。規格在 `docs/SAY-AND-PLAY.md`。
//!
//! 固定規則，不連網。整句的每個字都要有解釋才會播，剩下看不懂的就說出來；名字可能指好幾個時分開列，不替使用者猜。
use crate::ext::{judge, songs as themes, zh};
use crate::library::{self as lib, Result};
use crate::{discs, editions, romaji, search, text, works};
use regex::Regex;
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// 一句話最多看幾個字；名稱最長幾個字。
const LONG: usize = 120;
const NAME: usize = 60;
/// 只打姓或名時，超過這麼多人同姓就不算看懂。
const FEW: usize = 4;
const DAY: f64 = 86400.0;

// ---------- 統一寫法 ----------

/// 一個字，和它在原句的位置。空格與標點不留，只記得前面有。
#[derive(Clone, Debug)]
struct Ch {
    c: char,
    at: usize,
    end: usize,
    /// 前面的空格與標點
    sep: String,
    /// 在第幾組引號裡
    quote: usize,
}

const OPEN: &str = "「『\"“《〈【";
const CLOSE: &str = "」』\"”》〉】";

/// 全半形、大小寫、假名種類、繁簡與新舊字都收成一種；長音不算。
fn chars(s: &str) -> Vec<Ch> {
    static ONE: LazyLock<HashMap<char, char>> = LazyLock::new(|| [('ぁ', 'ば'), ('ぃ', 'び'), ('ぇ', 'べ'), ('ぉ', 'ぼ')].into());
    let (mut out, mut sep, mut quote, mut quotes): (Vec<Ch>, String, usize, usize) = Default::default();
    for (at, c) in s.char_indices() {
        let end = at + c.len_utf8();
        if c == 'ー' {
            continue;
        }
        if !c.is_alphanumeric() && c != '々' && c != '〇' {
            if quote == 0 && OPEN.contains(c) && s[end..].contains(|x| CLOSE.chars().zip(OPEN.chars()).any(|(b, a)| a == c && b == x)) {
                quotes += 1;
                quote = quotes;
            } else if quote > 0 && CLOSE.contains(c) {
                quote = 0;
            }
            sep.push(c);
            continue;
        }
        for c in c.to_lowercase().collect::<String>().nfkd().filter(|c| !unicode_normalization::char::is_combining_mark(*c) || matches!(c, '\u{3099}' | '\u{309a}')).nfc() {
            let c = match c {
                'ァ'..='ヶ' => char::from_u32(c as u32 - 0x60).unwrap_or(c),
                '々' => out.last().map_or(c, |x| x.c),
                '〇' => '零',
                c => c,
            };
            if let Some(b) = ONE.get(&c).filter(|_| sep.is_empty() && out.last().is_some_and(|x| x.c == 'ゔ')) {
                if let Some(x) = out.last_mut() {
                    (x.c, x.end) = (*b, end);
                }
                continue;
            }
            let c = if c.is_ascii() { c } else { zh::base(search::fold(&c.to_string()).chars().next().unwrap_or(c)) };
            out.push(Ch { c, at, end, sep: std::mem::take(&mut sep), quote });
        }
    }
    out.iter_mut().filter(|x| x.c == 'ゔ').for_each(|x| x.c = 'ぶ');
    out
}

fn plain(s: &str) -> String {
    let s: String = s.nfkc().collect();
    chars(&s).iter().map(|c| c.c).collect()
}

fn wordy(c: char) -> bool {
    c.is_ascii_alphanumeric()
}

// ---------- 音樂庫裡的名字 ----------

/// 作品名稱裡的「の」常寫成「的」「之」：鬼滅之刃、進擊的巨人。
fn no(k: &str) -> String {
    k.replace(['的', '之'], "の")
}

/// 一個名字指的是誰，或哪幾部作品。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Ent {
    Person(i64),
    /// 在 `Names::works` 裡的位置
    Works(Vec<usize>),
}

pub struct Names {
    people: HashMap<i64, (String, bool)>,
    works: Vec<works::Work>,
    exact: HashMap<String, Vec<(Ent, String)>>,
    alias: HashMap<String, Vec<Ent>>,
    /// 作品名稱的開頭
    start: HashMap<String, BTreeSet<usize>>,
    read: HashMap<String, Vec<Ent>>,
    /// 讀音只有姓或名
    part: HashMap<String, Vec<Ent>>,
    /// 漢字只有姓
    family: HashMap<String, Vec<Ent>>,
    /// 歌名與專輯名；整句剛好是它時，是在找那一首
    titles: HashSet<String>,
}

fn put(to: &mut HashMap<String, Vec<Ent>>, k: String, e: Ent) {
    let l = to.entry(k).or_default();
    if !l.contains(&e) {
        l.push(e);
    }
}

/// 名稱在哪些地方可以斷開，只打前面也算：後面是標點、空格、助詞，或換了一種文字。
fn starts(name: &str) -> Vec<String> {
    let s: String = name.nfkc().collect();
    let c = chars(&s);
    let kind = |c: char| match c { 'ぁ'..='ゟ' => 1, c if c.is_ascii() => 2, _ => 3 };
    let raw = |x: &Ch| s[x.at..].chars().next().unwrap_or(' ');
    let kata = |x: &Ch| matches!(raw(x), 'ァ'..='ヿ');
    let (mut out, mut weight) = (Vec::new(), 0);
    for i in 1..c.len() {
        weight += match c[i - 1].c { x if x.is_ascii_digit() => 2, x if kind(x) == 3 => 2, _ => 1 };
        let (a, b) = (&c[i - 1], &c[i]);
        let particle = "のはがをにでとへも".contains(raw(b)) && (kind(a.c) != 1 || kata(a));
        let turn = kind(b.c) == 2 && kind(a.c) != 2 || kata(a) != kata(b) && kind(b.c) == 1 && kind(a.c) == 1 && kata(b) || (kata(a) && kind(b.c) == 3);
        if weight >= 3 && (!b.sep.is_empty() || particle || turn) {
            out.push(c[..i].iter().map(|x| x.c).collect());
        }
    }
    out
}

impl Names {
    pub fn build(db: &Connection) -> Result<Self> {
        let mut x = Self { people: HashMap::new(), works: works::all(db)?, exact: HashMap::new(), alias: HashMap::new(), start: HashMap::new(), read: HashMap::new(), part: HashMap::new(), family: HashMap::new(), titles: HashSet::new() };
        let mut keys: HashMap<String, i64> = HashMap::new();
        let mut q = db.prepare("SELECT id,name,key,is_char FROM people WHERE n>0 ORDER BY id").map_err(err)?;
        for r in q.query_map([], |r| Ok((r.get(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get(3)?))).map_err(err)? {
            let (id, name, key, ch): (i64, String, String, bool) = r.map_err(err)?;
            let k = plain(&name);
            if !k.is_empty() {
                x.exact.entry(k).or_default().push((Ent::Person(id), search::fold(&name)));
            }
            x.people.insert(id, (name, ch));
            keys.insert(key, id);
        }
        // 線上資料裡的別名；合併過的人物，原本的名字也找得到
        let edits = crate::edit::Edits::load(db).map_err(err)?;
        let mut q = db.prepare("SELECT key,data FROM x_item WHERE kind='person' AND state='ok'").map_err(err)?;
        for r in q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?.unwrap_or_default()))).map_err(err)? {
            let (key, data) = r.map_err(err)?;
            let Some(id) = keys.get(edits.target(&key).map_or(key.as_str(), |t| t.0)).copied() else { continue };
            let v: Value = serde_json::from_str(&data).unwrap_or_default();
            // 查得到是一個人（不是團體）的，漢字只打姓也算
            if let Some((name, _)) = x.people.get(&id).filter(|_| v["type"] == "Person") {
                let k: Vec<char> = plain(name).chars().collect();
                if (3..=6).contains(&k.len()) && k[..2].iter().all(|c| *c > '\u{3400}') {
                    put(&mut x.family, k[..2].iter().collect(), Ent::Person(id));
                }
            }
            for n in [&v["name"]].into_iter().chain(v["aliases"].as_array().into_iter().flatten()).filter_map(Value::as_str) {
                let k = plain(n);
                // 太短的別名常常是別的字
                if k.chars().count() >= 2 {
                    put(&mut x.alias, k, Ent::Person(id));
                }
                // 「はた あき」知道在哪裡斷開
                let words: Vec<&str> = n.split_whitespace().collect();
                if words.len() == 2 && v["type"] != "Group" {
                    for k in words.into_iter().map(romaji::key).filter(|k| k.len() >= 4) {
                        put(&mut x.part, k, Ent::Person(id));
                    }
                }
            }
        }
        for (id, all) in romaji::readings(db)?.people {
            // 同一個人有「姓名」和「名姓」兩種順序的，就知道在哪裡斷開
            for a in &all {
                for i in (4..a.len()).filter(|i| a.is_char_boundary(*i)) {
                    if all.iter().any(|b| b.len() == a.len() && b.starts_with(&a[i..]) && b.ends_with(&a[..i])) {
                        put(&mut x.part, a[..i].to_string(), Ent::Person(id));
                    }
                }
            }
            for k in all.into_iter().filter(|k| k.len() >= 3) {
                put(&mut x.read, k, Ent::Person(id));
            }
        }
        let at: HashMap<&str, usize> = x.works.iter().enumerate().map(|(i, w)| (w.key.as_str(), i)).collect();
        for (i, w) in x.works.iter().enumerate() {
            let k = plain(&w.name);
            put(&mut x.alias, no(&k), Ent::Works(vec![i]));
            x.exact.entry(k).or_default().push((Ent::Works(vec![i]), search::fold(&w.name)));
            for s in starts(&w.name) {
                x.start.entry(s).or_default().insert(i);
            }
            let k = romaji::key(&w.name);
            if k.len() >= 3 {
                put(&mut x.read, k, Ent::Works(vec![i]));
            }
        }
        let mut more: Vec<(usize, String)> = Vec::new();
        let mut q = db.prepare("SELECT key,json_extract(data,'$.title') FROM x_item WHERE kind IN ('anime','work') AND state='ok' AND json_valid(data)").map_err(err)?;
        for r in q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?.unwrap_or_default()))).map_err(err)? {
            let (key, title) = r.map_err(err)?;
            more.extend(at.get(key.as_str()).map(|i| (*i, title)));
        }
        for t in themes::themes(db, "1", &[])? {
            more.extend(at.get(t.key.as_str()).map(|i| (*i, t.full)));
        }
        for (i, t) in more {
            let k = plain(&t);
            if k.chars().count() >= 2 {
                put(&mut x.alias, k, Ent::Works(vec![i]));
            }
        }
        let mut q = db.prepare("SELECT title FROM tracks UNION SELECT title FROM albums WHERE n>0").map_err(err)?;
        for r in q.query_map([], |r| r.get::<_, Option<String>>(0)).map_err(err)? {
            x.titles.insert(search::fold(&r.map_err(err)?.unwrap_or_default()));
        }
        Ok(x)
    }

    /// 這一段字是誰。寫法完全相同的優先，再來是新舊字、繁簡不同的，再來是別名與作品名稱的開頭。
    fn find(&self, k: &str, raw: &str) -> Vec<Ent> {
        let mut out: Vec<Ent> = Vec::new();
        if let Some(l) = self.exact.get(k) {
            let f = search::fold(raw);
            let same: Vec<&(Ent, String)> = l.iter().filter(|x| x.1 == f).collect();
            out.extend(if same.is_empty() { l.iter().map(|x| x.0.clone()).collect::<Vec<_>>() } else { same.into_iter().map(|x| x.0.clone()).collect() });
        }
        if out.is_empty() {
            out.extend(self.alias.get(k).into_iter().flatten().cloned());
        }
        if out.is_empty() && k.contains(['的', '之']) {
            out.extend(self.alias.get(&no(k)).into_iter().flatten().filter(|e| matches!(e, Ent::Works(_))).cloned());
        }
        // 「涼宮ハルヒ」是角色，也是兩部作品的開頭
        if !out.iter().any(|e| matches!(e, Ent::Works(_))) {
            out.extend(self.start.get(k).map(|s| Ent::Works(s.iter().copied().collect())));
        }
        out
    }

    /// 讀音。原本就是假名或英文字母的名字要寫得一樣，不能只是收成同一種拼法。
    fn read(&self, raw: &str) -> Option<(Vec<Ent>, bool)> {
        let (key, latin) = (romaji::key(raw), raw.is_ascii());
        let same = |e: &&Ent| {
            let l = self.label(e);
            if latin { !l.is_ascii() } else { !plain(&l).chars().all(|c| matches!(c, 'ぁ'..='ゟ')) }
        };
        let some = |m: &HashMap<String, Vec<Ent>>| m.get(&key).map(|l| l.iter().filter(same).cloned().collect::<Vec<_>>()).filter(|l| !l.is_empty());
        if key.len() < 3 {
            return None;
        }
        some(&self.read).map(|l| (l, true)).or_else(|| some(&self.part).filter(|l| l.len() <= FEW).map(|l| (l, false)))
    }

    fn label(&self, e: &Ent) -> String {
        match e {
            Ent::Person(i) => self.people.get(i).map(|p| p.0.clone()).unwrap_or_default(),
            Ent::Works(l) => l.iter().map(|i| self.works[*i].name.as_str()).collect::<Vec<_>>().join("、"),
        }
    }
}

// ---------- 句子裡的詞 ----------

#[derive(Clone, Copy, Debug, PartialEq)]
enum Flag {
    Heard,
    Unheard,
    Old,
    Liked,
    New,
    Ost,
    Inst,
    Live,
    Remix,
    Piano,
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Ent(Vec<Ent>),
    /// 看起來像別的詞，但有這個名字的
    Role(&'static str, bool),
    Theme(&'static [i64]),
    Flag(Flag),
    /// 年份的範圍
    Years(i64, i64),
    /// 怎麼看年份：以前、以後（含），之前、之後（不含）
    Side(&'static str),
    To,
    Not,
    NotAfter,
    And,
    Or,
    Together,
    Count(usize),
    Time(f64),
    Each,
    Most,
    Least,
    Order(&'static str),
    Save,
    Verb,
    Fill,
    /// 看不懂的
    What,
}

const OP: &[i64] = &[3003];
const ED: &[i64] = &[3004];
const IN: &[i64] = &[3005];
const BOTH: &[i64] = &[3003, 3004];
const ANY: &[i64] = &[3003, 3004, 3005];

static WORDS: LazyLock<HashMap<String, Tok>> = LazyLock::new(|| {
    let mut out = HashMap::new();
    let mut add = |t: Tok, s: &str| s.split('|').for_each(|w| { out.entry(plain(w)).or_insert(t.clone()); });
    add(Tok::Theme(OP), "片頭曲|片頭|片頭歌|開頭曲|開場曲|開場歌|op|ops|op曲|opテーマ|opソング|op主題歌|op歌|オープニング|オープニング曲|オープニングテーマ|オープニングソング|オープニング主題歌|opening|openings|opening theme|opening themes|opening song|opening songs|opening theme songs|opening theme song");
    add(Tok::Theme(ED), "片尾曲|片尾|片尾歌|結尾曲|ed|eds|ed曲|edテーマ|edソング|ed主題歌|ed歌|エンディング|エンディング曲|エンディングテーマ|エンディングソング|エンディング主題歌|ending|endings|ending theme|ending themes|ending song|ending songs|ending theme songs|ending theme song");
    add(Tok::Theme(IN), "插入歌|插入曲|插曲|挿入歌|挿入曲|挿入ソング|劇中歌|劇中曲|insert song|insert songs|inserts|insert");
    add(Tok::Theme(BOTH), "主題曲|主題歌|動畫主題曲|動畫主題歌|動漫主題曲|テーマソング|アニメ主題歌|theme song|theme songs|themes|anime themes|anime theme songs|片頭片尾|片頭片尾曲");
    add(Tok::Theme(ANY), "動畫歌|動畫歌曲|動漫歌|動漫歌曲|アニソン|アニメソング|アニメの歌|アニメの曲|アニメ曲|anison|anisong|anisongs|anime song|anime songs");
    add(Tok::Flag(Flag::Old), "很久沒聽|很久沒聽的|很久沒聽過|很久沒聽到|好久沒聽|好久沒聽過|很久沒播|很久沒放|許久沒聽|久沒聽|久未聽|太久沒聽|半年沒聽|しばらく聴いてない|しばらく聴いていない|しばらく聞いてない|しばらく聞いていない|最近聴いてない|最近聴いていない|最近聞いてない|久しく聴いてない|久しく聴いていない|長いこと聴いてない|長いこと聴いていない|ずっと聴いてない|not heard recently|not played recently|havent heard in a while|havent played in a while|not heard in a while|not played in a while|havent heard in a long time|havent listened to in a while");
    add(Tok::Flag(Flag::Unheard), "冇聽過|未聽過嘅|沒聽過的|尚未聽過|尚未播放|一次都沒聽過|一次也沒聽過|從沒播過|從來沒播過|從未播放|一度も聴いてない|一度も聴いていない|一度も聴いたことがない|一度も再生していない|まだ聴いたことがない|まだ聴いたことのない|havent listened to yet|ive not heard|i havent listened to|havent been played|沒聽過|還沒聽過|沒有聽過|還沒有聽過|從沒聽過|從來沒聽過|從未聽過|未聽過|未聽|沒聽|還沒聽|沒播過|還沒播過|沒播放過|沒有播過|沒有播放過|還沒播放過|未播放|未播放過|未播過|沒放過|沒碰過|まだ聴いてない|まだ聴いていない|聴いてない|聴いていない|まだ聞いてない|まだ聞いていない|聞いてない|聞いていない|聴いたことない|聴いたことのない|聴いたことがない|聞いたことない|聞いたことのない|聞いたことがない|未再生|未聴|unheard|unplayed|never played|never heard|not played|not heard|not yet played|not yet heard|havent heard|havent played|have not heard|have not played|havent listened to|i havent heard|i havent played|ive never heard|ive never played|i have never heard|i have not heard|i havent heard yet|havent heard yet|havent heard before|not played yet|not heard yet|never listened to");
    add(Tok::Flag(Flag::Heard), "聽過|聽過的|有聽過|有聽過的|已經聽過|播過|播放過|放過的|聴いた|聴いたことある|聴いたことのある|聴いたことがある|聞いたことある|聞いたことのある|聞いたことがある|再生済み|heard|played|already heard|already played|ive heard|i have heard|heard before|played before");
    add(Tok::Flag(Flag::Liked), "最愛|我的最愛|我最愛|最愛的|收藏|我收藏|收藏的|有收藏|喜歡|我喜歡|喜歡的|最喜歡|我最喜歡|按過愛心|加了愛心|お気に入り|お気に入りの|好きな|大好きな|favorite|favorites|favourite|favourites|liked|loved|my favorite|my favorites|my favourites|ive liked|i like|i love");
    add(Tok::Flag(Flag::New), "最近新加|最近新加的|最近剛加|最近剛加的|剛加的|剛加進來|剛加進來的|最近放進來的|最近收的|這個月加入|最近加入|最近新加入|最近加入音樂庫|新加入|剛加入|最新加入|最近新增|新增的|剛新增|最近加的|新加的|最近入庫|最近加進來|最近追加|最近追加した|最近追加された|新しく追加|新しく追加した|新しく入れた|最近入れた|追加したばかり|recently added|newly added|just added|new additions|added recently");
    add(Tok::Flag(Flag::Ost), "原聲帶|原聲|原聲碟|原聲集|原聲音樂|ost|osts|オリジナルサウンドトラック|サントラ|サウンドトラック|soundtrack|soundtracks|original soundtrack|配樂|劇伴|bgm");
    add(Tok::Flag(Flag::Inst), "オフボーカル|オフボーカル版|ボーカルなし|伴奏|伴奏版|伴奏帶|無人聲|無人聲版|off vocal|offvocal版|off vocal ver|off vocal version|カラオケ|カラオケ版|卡拉ok|karaoke|instrumental|instrumentals|instrumental version|inst|inst版|インスト|インスト版|インストゥルメンタル");
    add(Tok::Flag(Flag::Live), "現場|現場版|現場演唱|live|live版|live version|live versions|lives|ライブ|ライブ版|ライブ音源|ライブバージョン|ライヴ|ライヴ版|演唱會|演唱會版");
    add(Tok::Flag(Flag::Remix), "混音|混音版|remix|remixes|remix版|リミックス|リミックス版");
    add(Tok::Flag(Flag::Piano), "鋼琴版|鋼琴|piano|piano版|piano ver|piano version|piano versions|ピアノ|ピアノ版|ピアノバージョン|ピアノアレンジ");
    add(Tok::Role("composer", true), "composed by|music by|written and composed by|作曲是|作曲為|作曲的是");
    add(Tok::Role("composer", false), "做的曲|做的曲子|寫的曲|寫的曲子|作的曲子|譜的曲|作った曲|書いた曲|の作った曲|の書いた曲|作曲|作曲者|作曲家|譜曲|寫曲|作的曲|composer|composed|作曲した|作曲してる|作曲している|作曲した曲");
    add(Tok::Role("lyricist", true), "lyrics by|words by|written by|作詞是|作詞為|作詞的是");
    add(Tok::Role("lyricist", false), "作詞|作詞者|作詞家|填詞|寫詞|寫的詞|lyrics|lyricist|作詞した|作詞してる|作詞している|作詞した曲");
    add(Tok::Role("arranger", true), "arranged by|arrangement by|編曲是|編曲為");
    add(Tok::Role("arranger", false), "編曲|編曲者|編曲家|arranger|arranged|arrangement|編曲した|編曲してる|編曲している|編曲した曲");
    add(Tok::Role("artist", true), "sung by|performed by|vocals by|vocal by|演唱者是|歌手是");
    add(Tok::Role("artist", false), "唱|唱的|演唱|主唱|歌手|演出|演出者|演唱者|歌唱|獻唱|唱過|vocal|vocals|vocalist|singer|sung|sings|singing|artist|歌う|歌った|歌ってる|歌っている|歌唱|ボーカル|アーティスト");
    add(Tok::Role("voice", true), "voiced by|cv by");
    add(Tok::Role("voice", false), "聲優|聲優歌|配音|配音的|cv|声優|声優さん|voice actor|voice actress|voice actors|voiced|seiyuu|飾演|飾演的角色|配音的角色|演じる|演じた");
    add(Tok::Role("char", false), "角色|角色歌|角色曲|角色歌曲|キャラ|キャラクター|キャラソン|キャラクターソング|キャラクター曲|character|character song|character songs");
    add(Tok::Side("to"), "以前|及以前|或以前|まで|までの|以前の|until|till|up to|and earlier|and before|or earlier|or before");
    add(Tok::Side("from"), "以後|以來|以降|以降の|以後的|起|開始|之後到現在|到現在|至今|からの|からいま|從那以後|and later|or later|onwards|onward|and after|since");
    add(Tok::Side("before"), "之前|之前的|前|より前|より前の|よりも前|before|prior to|earlier than|早於");
    add(Tok::Side("after"), "之後|之後的|後|より後|より後の|よりも後|after|later than|晚於");
    add(Tok::To, "到|至|から|to|through|thru");
    add(Tok::Not, "唔要|唔好|唔聽|唔想聽|不過不要|避開|略過|剔除|拿掉|撇除|扣|不要|不要有|不要放|不要播|不要播放|不要聽|別放|別播|別|不播|不放|不聽|不含|不包含|不包括|不想聽|不想聽到|不是|除了|除去|除掉|扣掉|扣除|排除|排除掉|去掉|跳過|沒有|無|但不要|但是不要|可是不要|但別放|但排除|而不是|not|no|without|except|except for|excluding|exclude|but not|but no|not by|not from|other than|minus|skip|dont play|do not play|dont include");
    add(Tok::NotAfter, "じゃなくて|じゃなく|ではなくて|ではなく|でなくて|でもない|でもなく|以外なら|を外して|を外した|は外して|は抜いて|は無しで|無しで|はなしで|不用|不必|跳過|拿掉|排除|除掉|先不要|就免了|免了|以外|以外的|之外|之外的|除外|不算|都不要|就不要|以外の|以外で|以外全部|を除く|を除いて|を除いた|除く|除いて|は除外|は除く|を抜いて|抜き|抜きで|抜きの|なし|なしで|なしの|じゃない|ではない|でない|は要らない|はいらない|は嫌|excluded");
    add(Tok::And, "でも|同|同埋|和還有|和|跟|與|及|以及|還有|加|加上|と|and|plus|あと|それと|および");
    add(Tok::Or, "或|或者|或是|還是|or|か|または|もしくは|あるいは|其中一位|其中一個");
    add(Tok::Together, "一起|合作|共同|合唱|對唱|一同|都有|同時有|合作的|一起唱|一起唱的|一起做|共演|デュエット|一緒に|一緒の|両方|コラボ|コラボした|コラボ曲|together|both|collab|collaboration|collaborations|duet");
    add(Tok::Each, "每首|每一首|每首歌|單首|一首歌|每曲|各曲|1曲|一曲|each|each song|each track|per song|per track|歌長|長度|曲の長さ|長さ");
    add(Tok::Most, "以內|以內的|之內|以下|以下的|內|不超過|不要超過|不到|少於|小於|短於|最多|至多|未滿|以内|以内の|以下の|未満|未満の|までに|より短い|より短く|under|less than|shorter than|at most|max|maximum|no longer than|or less|or shorter|within|up to");
    add(Tok::Least, "以上|以上的|超過|多於|大於|長於|至少|最少|以上の|より長い|を超える|越え|over|more than|longer than|at least|min|or more|or longer|minimum");
    add(Tok::Order("random"), "隨機|隨機播放|隨機放|隨機播|隨機排序|亂數|亂數播放|打亂|打散|洗牌|shuffle|shuffled|shuffle play|random|randomly|in random order|シャッフル|シャッフルで|シャッフル再生|ランダム|ランダムに|ランダムで|ランダム再生");
    add(Tok::Order("new"), "從最新|從最新的|從最新的開始|最新的開始|新的開始|先放新的|最新|最新的|從新到舊|由新到舊|新到舊|從新的開始|新的在前|新的先|新しい順|新しい順に|新しい順で|新しいものから|新しい曲から|newest|newest first|latest|from newest|most recent|newest to oldest|new to old");
    add(Tok::Order("old"), "從最舊|從最舊的|從最舊的開始|從最早的開始|最舊的開始|舊的開始|先放舊的|最舊|最舊的|最早|最早的|從舊到新|由舊到新|舊到新|從舊的開始|舊的在前|舊的先|古い順|古い順に|古い順で|古いものから|古い曲から|年代順|年代順に|発売順|発売順に|照年份|照年份排|依年份|按年份|照年代|oldest|oldest first|from oldest|oldest to newest|old to new|chronological|in chronological order|chronologically");
    add(Tok::Order("plays"), "最多次|播放最多次|聽過最多次的|從最常聽的開始|最常聽的開始|最常聽|最常聽的|常聽|常聽的|最常播|最常播放|最常播的|聽最多|聽最多次|聽最多的|聽最多次的|播最多|播最多次|播放次數最多|よく聴く|よく聴いてる|よく聴いている|一番聴いた|一番聴いてる|いちばん聴いた|再生回数順|再生回数が多い|再生回数の多い|再生数順|よく再生する|most played|most listened|most listened to|top played|most heard|play count");
    add(Tok::Order("long"), "最長|最長的|從長到短|由長到短|長い順|長い順に|longest|longest first");
    add(Tok::Order("short"), "最短|最短的|從短到長|由短到長|短い順|短い順に|shortest|shortest first");
    add(Tok::Save, "整理成一個播放清單|整理成一份播放清單|整理成一個歌單|整理成一個清單|整理成一份歌單|整理成一份清單|整理成播放列表|整理成一個播放列表|整理成一張歌單|建一個清單|建立一個播放清單|建立一份播放清單|建立一個歌單|放進播放清單|放到播放清單|放進一個播放清單|放到一個播放清單|放進新的播放清單|弄成播放清單|弄成歌單|弄成一個歌單|弄個歌單|弄成一個播放清單|拿來做成歌單|拿來做成播放清單|拿來做成一個播放清單|生成一個播放清單|另存成播放清單|整理成|弄成|放進|存成播放清單|存成清單|存成歌單|存成一份播放清單|存成一份清單|存成一份歌單|存成一個播放清單|存成一個清單|存成一個歌單|存成一張歌單|存成播放列表|存到播放清單|存為播放清單|存為歌單|存起來|存下來|儲存成播放清單|儲存成清單|儲存為播放清單|做成播放清單|做成清單|做成歌單|做成一份播放清單|做成一份清單|做成一份歌單|做成一個播放清單|做成一個歌單|做一份播放清單|做一份清單|做一份歌單|做一個播放清單|做個播放清單|做個歌單|做個清單|做一個歌單|建立播放清單|建立歌單|建立清單|建一個播放清單|建一個歌單|建個歌單|建個播放清單|整理成播放清單|整理成歌單|整理成清單|變成播放清單|變成歌單|保存成播放列表|保存為播放列表|做成播放列表|生成播放列表|保存成歌單|保存為歌單|保存到播放列表|存成|存為|做成|播放清單|播放列表|歌單|清單|プレイリスト|プレイリストにして|プレイリストにする|プレイリストにしといて|プレイリストにしておいて|プレイリストに保存|プレイリストに保存して|プレイリストとして保存|プレイリストとして保存して|プレイリストを作って|プレイリスト作って|プレイリストを作成|プレイリスト作成|プレイリスト化|リストにして|save as playlist|save as a playlist|save to playlist|save it as a playlist|save them as a playlist|save it as playlist|save as|save to a playlist|and save as playlist|make a playlist|make a playlist of|make me a playlist|make me a playlist of|make playlist|make it a playlist|make this a playlist|create a playlist|create a playlist of|create playlist|as a playlist|as playlist|into a playlist|playlist|playlist of|save");
    add(Tok::Verb, "非聽|有沒有|有沒有什麼|有什麼|有無|好想聽|很想聽|超想聽|好想要聽|突然想聽|突然好想聽|想來點|ありますか|ありませんか|do you have|do you have any|have you got|got any|is there|is there any|are there|are there any|我想聽聽|可以放|可以播|能放|能播|幫忙放|幫忙播|想聽啲|我想聽啲|播啲|聽啲|放啲|播返|播下|聽下|給我聽|放給我聽|播給我聽|放來聽|來聽聽|聽吧|放吧|播吧|来点|開播|開始播|かけてほしい|聴いてみたい|聞いてみたい|流してほしい|再生お願い|播放|播|放|聽|播個|放個|放首|播首|我要聽|我想聽|想聽|我想要聽|想要聽|要聽|來聽|聽聽|聽聽看|聽一下|放一下|播一下|幫我放|幫我播|幫我播放|請放|請播|請播放|請幫我放|請幫我播放|來點|來些|來一些|來個|來首|來一首|來幾首|來|給我|放點|放些|放一些|放幾首|播點|播些|播一些|播幾首|聽點|聽些|隨便放|隨便來|隨便播|隨便放點|隨便來點|點播|再生|再生して|再生してください|かけて|かけてください|流して|流してください|流す|聴きたい|聞きたい|聴かせて|聞かせて|聴く|聴こう|聴かせてください|頂戴|ちょうだい|play|play me|put on|listen|listen to|lets listen to|i want to hear|i wanna hear|i want to listen to|i wanna listen to|i would like to hear|i want|hear|give me|queue|start playing|can you play|could you play|please play");
    add(Tok::Fill, "一次|一遍|哪些|哪幾首|就|謝謝你|謝謝您|感謝你|你|您|頼む|頼みます|頼んだ|やつ|もの|曲ある|曲ある?|ある曲|がある|不可|不管|無論|不論|是不是|要不要|好不好|行不行|不好意思|沒關係|不錯|不錯的|特別|突然|忽然|好想|很想|唄|呗|嘛|哦|噢|耶|唷|さん|さま|様|ちゃん|くん|先生|老師|小姐|氏|ありがとう|どうか|とか|thanks|thank you|pls|plz|把|安排|謝謝|多謝|感謝|謝啦|拜|現在|目前|今天|今晚|待會|之間|期間|這段期間|可以|可不可以|能不能|能|會|依序|依次|整理|收集|不過|其中|開始|繼續|好聽|好聽的|一首首|一首一首|連續|連著|直接|馬上|趕快|快|先|然後再|還要|另外|以及要|時代|時候|上班|們|他|她|他們|的那些|的那種|有關的|關於|嘅|啲|嚟|嚟聽|吓|係|嗰啲|呢啲|俾我|畀我|唔該|啦|咁|晒|囉|喎|咧|喲|欸|嘿|哈囉|的|歌|歌曲|曲|曲子|曲目|音樂|樂曲|那些|這些|這首歌|這首|那首|裡|裡面|裡的|裡面的|中|中的|當中|所|由|寫|寫的|創作|創作的|做的|作的|的歌|我|想|要|請|麻煩|拜託|幫忙|幫我|幫|一下|點|些|一些|幾首|所有|所有的|全部|全部的|全|通通|只要|只聽|只放|只播|只有|只想聽|只|就好|就行|好了|吧|啊|呢|了|啦|喔|嗎|有|是|那種|相關|相關的|有關|參與|參與的|負責|負責的|的作品|作品|動畫|動漫|動畫的|卡通|裡頭|並|並且|然後|而且|但|但是|可是|再|也|都|隨便|隨意|任意|出的|出|發行|發行的|推出的|發表的|時期|時期的|那年|那時候|當時|用|以|在|給|團體|的團|樂團|年份|從|自|自從|於|名稱|順序|順序播放|排序|排|排列|播放順序|開始放|開始播放|總共|總長|一共|合計|加起來|大約|大概|差不多|約|左右|版|版本|的版本|之類|之類的|看看|挑|挑選|選|選出|找|找出|前|頭|共\
|の|を|が|は|に|で|も|な|へ|や|から|曲|歌|うた|音楽|楽曲|ソング|ナンバー|だけ|のみ|だけの|だけで|全部|全て|すべて|全曲|して|した|する|してる|している|ください|下さい|お願い|お願いします|おねがい|ね|よ|かな|って|という|アニメ|作品|の曲|の歌|関連|関わった|関わってる|参加|参加した|担当|担当した|担当の|手がけた|書いた|作った|出た|出した|リリース|リリースされた|発売|発売の|中から|中で|中の|それ|これ|その|この|なんか|何か|適当に|適当|てきとうに|順番|順番に|順に|合計|くらい|ぐらい|ほど|分くらい|前後|バージョン|ver|version\
|the|a|an|of|by|from|for|some|any|song|songs|track|tracks|tune|tunes|music|me|my|please|that|which|which are|are|is|was|were|in|on|with|only|just|all|all the|every|all of|everything|i|it|them|this|these|those|his|her|their|anime|tv|show|series|released|released in|made|made by|wrote|done by|featuring|feat|ft|ones|stuff|worth|worth of|total|about|around|roughly|and also|also|then|but|list|named|called|sorted by year|by year|order|ordered|sort|sorted|first|top|years|year|era|something|anything|something by|anything by|something from|anything from|hey|can you|could you|would|like|to|as|minutes long|long|version of|written");
    out
});

/// 名稱裡有這些字，才算是那一種錄音。
static KINDS: LazyLock<[(Flag, Regex); 4]> = LazyLock::new(|| {
    let r = |s: &str| Regex::new(s).expect("內建的規則");
    [(Flag::Inst, r(r"(?i)off.?vocal|オフ[・\s]?ボーカル|vocal.?off|カラオケ|karaoke|instrumental|\binst\b|インスト(?:ゥルメンタル)?|伴奏|without vocal|w/o vocal|vocal.?less|-\s*off ver")),
     (Flag::Live, r(r"(?i)[(（\[【〔~～\-].*\blive\b|\blive (?:ver|at|in|tour|version|\d)|ライ[ブヴ]|現場")),
     (Flag::Remix, r(r"(?i)remix|リミックス|混音")), (Flag::Piano, r(r"(?i)piano|ピアノ|鋼琴"))]
});
static OST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)サウンド[・\s]*トラック|サントラ|sound\s*track|\bo\.?s\.?t\b|原聲|原声").expect("內建的規則"));

/// 從 `c[i..]` 讀一個數字：值、用了幾個字、是不是阿拉伯數字。
fn number(c: &[Ch]) -> Option<(f64, usize, bool)> {
    let mut n = 0;
    while n < c.len() && c[n].c.is_ascii_digit() && (n == 0 || c[n].sep.is_empty() || (c[n].sep == "." && c[n - 1].c.is_ascii_digit())) {
        n += 1;
    }
    if n > 0 {
        let s: String = c[..n].iter().enumerate().flat_map(|(i, x)| (i > 0 && x.sep == ".").then_some('.').into_iter().chain([x.c])).collect();
        return s.parse().ok().map(|v| (v, n, true));
    }
    let digit = |c: char| "零一二三四五六七八九".chars().position(|x| zh::base(x) == c).or(if c == zh::base('兩') || c == zh::base('両') { Some(2) } else { None }).map(|x| x as i64);
    let (mut total, mut now, mut last, mut run) = (0i64, 0i64, false, 0);
    while let Some(x) = c.get(n).filter(|x| n == 0 || x.sep.is_empty()) {
        if let Some(d) = digit(x.c) {
            now = if last { now * 10 + d } else { d };
            (last, run) = (true, run + 1);
        } else if let Some(u) = ['十', '百'].iter().position(|u| *u == x.c) {
            total += if last { now } else { 1 } * [10, 100][u];
            (now, last) = (0, false);
        } else {
            break;
        }
        n += 1;
    }
    (n > 0 && run < 5).then_some(((total + now) as f64, n, false))
}

/// 數字開頭的詞：年份、年代、首數、時間。
fn numeric(c: &[Ch], this: i64) -> Vec<(Tok, usize)> {
    let mut out = Vec::new();
    let next = |n: usize, words: &str| -> Option<usize> {
        words.split('|').filter_map(|w| {
            let w: Vec<char> = plain(w).chars().collect();
            let hit = c.len() >= n + w.len() && w.iter().enumerate().all(|(i, x)| c[n + i].c == *x);
            let end = n + w.len();
            // 英文字要到字尾
            let cut = !w.last().copied().is_some_and(wordy) || c.get(end).is_none_or(|x| !wordy(x.c) || !x.sep.is_empty());
            (hit && cut).then_some(end)
        }).max()
    };
    // 最近幾年、昭和幾年
    for (w, from) in [("昭和", 1926), ("平成", 1989), ("令和", 2019)] {
        if let Some(n) = next(0, w) {
            let last = [("昭和", 1989), ("平成", 2019)].iter().find(|x| x.0 == w).map_or(this, |x| x.1);
            if let Some((v, k, _)) = number(&c[n..]).filter(|x| x.0 < 1000.0) {
                if let Some(e) = next(n + k, "年") {
                    out.push((Tok::Years(from + v as i64 - 1, from + v as i64 - 1), e));
                }
            } else if let Some(e) = next(n, "元年") {
                out.push((Tok::Years(from, from), e));
            }
            out.push((Tok::Years(from, last), next(n, "時代|年間|年代").unwrap_or(n)));
        }
    }
    for w in ["最近|近|過去|這|ここ|直近|last|past|the last|the past|過去的|最近的"] {
        if let Some(n) = next(0, w) {
            if let Some((v, k, _)) = number(&c[n..]) {
                if let Some(e) = next(n + k, "年|年內|年間|年来|個年頭|years") {
                    out.push((Tok::Years(this - v as i64 + 1, this), e));
                }
            }
        }
    }
    for (w, y) in [("今年|這一年|this year", 0), ("去年|昨年|last year", -1), ("前年|一昨年", -2)] {
        out.extend(next(0, w).map(|n| (Tok::Years(this + y, this + y), n)));
    }
    for (w, t) in [("半小時|半個小時|半個鐘頭|30分|half an hour|half hour", 1800.0), ("一個半小時|一小時半|一個半鐘頭|1時間半|1小時半|一時間半|an hour and a half", 5400.0), ("an hour|one hour", 3600.0)] {
        out.extend(next(0, w).map(|n| (Tok::Time(t), n)));
    }
    for (w, n) in [("five", 5), ("ten", 10), ("twenty", 20), ("one", 1), ("three", 3)] {
        if let Some(k) = next(0, w).and_then(|k| next(k, "songs|song|tracks|track")) {
            out.push((Tok::Count(n), k));
        }
    }
    let Some((v, n, arabic)) = number(c) else { return out };
    let whole = v.fract() == 0.0;
    let y = v as i64;
    let digits = c[..n].iter().filter(|x| x.c.is_ascii_digit()).count();
    let full = (1900..=2099).contains(&y) && whole;
    // 兩位數：30 以上是 19xx
    let two = |y: i64| if y >= 30 { 1900 + y } else { 2000 + y };
    let short = whole && y < 100 && (digits == 2 || !arabic);
    if let Some(e) = next(n, "年代|年代的|年代初|s").filter(|e| *e > n + 1 || c.get(n).is_some_and(|x| x.c == 's')) {
        if full && y % 10 == 0 {
            out.push((Tok::Years(y, y + 9), e));
        } else if short && (y % 10 == 0 || !arabic && y < 10) {
            // 九〇年代、九十年代都是 90；〇〇年代是 2000
            let y = two(if !arabic && y < 10 && y > 0 { y * 10 } else { y });
            out.push((Tok::Years(y, y + 9), e));
        }
    }
    if full && c.get(n).is_none_or(|x| !x.c.is_ascii_digit() || !x.sep.is_empty()) {
        out.push((Tok::Years(y, y), next(n, "年|年度|年分|年的").unwrap_or(n)));
    } else if short {
        out.extend(next(n, "年|年的").map(|e| (Tok::Years(two(y), two(y)), e)));
    }
    if whole && (1..=100_000).contains(&y) {
        out.extend(next(n, "首|首歌|首曲子|首就好|曲|曲だけ|曲ほど|支|支歌|songs|song|tracks|track").map(|e| (Tok::Count(y as usize), e)));
    }
    if v > 0.0 && v < 6000.0 {
        if let Some(e) = next(n, "分鐘|分|分鐘的|分間|分鐘長|分間の|minutes|minute|mins|min") {
            // 3 分半、3 分 30 秒
            if let Some(h) = next(e, "半") {
                out.push((Tok::Time(v * 60.0 + 30.0), h));
            } else if let Some((s, k)) = number(&c[e..]).and_then(|(s, k, _)| Some((s, next(e + k, "秒|秒鐘|seconds")?))) {
                out.push((Tok::Time(v * 60.0 + s), k));
            }
            out.push((Tok::Time(v * 60.0), e));
        }
        if let Some(e) = next(n, "小時|個小時|個鐘頭|鐘頭|時間|hours|hour|hr|hrs|h|小時的") {
            if let Some(h) = next(e, "半") {
                out.push((Tok::Time(v * 3600.0 + 1800.0), h));
            } else if let Some((m, k)) = number(&c[e..]).and_then(|(m, k, _)| Some((m, next(e + k, "分鐘|分|minutes")?))) {
                out.push((Tok::Time(v * 3600.0 + m * 60.0), k));
            }
            out.push((Tok::Time(v * 3600.0), e));
        }
        if let Some(e) = next(n, "個半小時|個半鐘頭") {
            out.push((Tok::Time(v * 3600.0 + 1800.0), e));
        }
        out.extend(next(n, "秒|秒鐘|seconds|sec").map(|e| (Tok::Time(v), e)));
    }
    out
}

/// 切好的一個詞。
#[derive(Clone, Debug)]
struct Part {
    tok: Tok,
    from: usize,
    to: usize,
}

/// 整句切成詞：看不懂的字最少，其次詞的數目最少。
fn cut(s: &str, c: &[Ch], names: &Names, this: i64) -> Vec<Part> {
    let n = c.len();
    let mut best: Vec<(u32, usize, Tok)> = vec![(u32::MAX, 0, Tok::What); n + 1];
    best[0].0 = 0;
    let head = |i: usize| i == 0 || !c[i].sep.is_empty() || !wordy(c[i].c) || !wordy(c[i - 1].c) || c[i].c.is_ascii_digit() != c[i - 1].c.is_ascii_digit();
    let tail = |j: usize| j == n || !c[j].sep.is_empty() || !wordy(c[j].c) || !wordy(c[j - 1].c) || c[j].c.is_ascii_digit() != c[j - 1].c.is_ascii_digit();
    for i in 0..n {
        let (here, known) = (best[i].0, best[i].2 != Tok::What);
        if here == u32::MAX {
            continue;
        }
        let mut step = |j: usize, cost: u32, t: Tok| if here + cost < best[j].0 { best[j] = (here + cost, i, t) };
        step(i + 1, 1000, Tok::What);
        if !head(i) {
            continue;
        }
        let mut k = String::new();
        for j in i + 1..=n.min(i + NAME) {
            k.push(c[j - 1].c);
            if !tail(j) || (j < n && c[j].quote != c[i].quote && c[j - 1].quote == c[j].quote) {
                continue;
            }
            let quoted = c[i].quote > 0;
            // 引號裡的要整段是名稱
            if quoted && ((i > 0 && c[i - 1].quote == c[i].quote) || (j < n && c[j].quote == c[i].quote) || c[j - 1].quote != c[i].quote) {
                continue;
            }
            let raw = &s[c[i].at..c[j - 1].end];
            if !quoted {
                if let Some(t) = WORDS.get(&k) {
                    step(j, match t { Tok::Fill | Tok::Verb => 5, Tok::And | Tok::Or | Tok::To | Tok::Side(_) => 10, _ => 9 }, t.clone());
                }
                // 大寫的 IN 是插入歌，小寫的是介系詞
                if raw == "IN" {
                    step(j, 8, Tok::Theme(IN));
                }
            }
            let hit = names.find(&k, raw);
            if !hit.is_empty() {
                // 一個字的名字要和別的字分開
                let alone = j - i > 1 || wordy(c[i].c) || quoted || ((i == 0 || !c[i].sep.is_empty() || known) && (j == n || !c[j].sep.is_empty() || "的の唱作編".contains(c[j].c)));
                if alone {
                    step(j, 10, Tok::Ent(hit));
                }
                continue;
            }
            // 讀音：整段都是假名或英文字母
            if j - i >= 2 && c[i..j].iter().all(|x| x.c.is_ascii_alphabetic() || matches!(x.c, 'ぁ'..='ゟ')) {
                if let Some((l, whole)) = names.read(raw) {
                    step(j, if whole { 12 } else { 14 }, Tok::Ent(l));
                }
            } else if let Some(l) = names.family.get(&k).filter(|l| l.len() <= FEW) {
                step(j, 14, Tok::Ent(l.clone()));
            }
        }
        if c[i].quote == 0 {
            for (t, k) in numeric(&c[i..], this) {
                if tail(i + k) {
                    step(i + k, 9, t);
                }
            }
        }
    }
    let (mut out, mut j) = (Vec::new(), n);
    while j > 0 {
        let (_, i, t) = best[j].clone();
        out.push(Part { tok: t, from: i, to: j });
        j = i;
    }
    out.reverse();
    // 「とある」拆得成「と」「ある」，但不是那個意思：一整段假名只由零碎的詞湊成的，當作看不懂
    let mut i = 0;
    while i < out.len() {
        let mut j = i + 1;
        while j < out.len() && c[out[j].from].sep.is_empty() {
            j += 1;
        }
        let bits = |p: &Part| matches!(p.tok, Tok::Fill | Tok::And | Tok::Or | Tok::To | Tok::Verb | Tok::Side(_)) && p.to - p.from <= 2 && c[p.from..p.to].iter().all(|x| matches!(x.c, 'ぁ'..='ゟ'));
        if j - i > 1 && out[i..j].iter().all(bits) {
            out[i..j].iter_mut().for_each(|p| p.tok = Tok::What);
        }
        i = j;
    }
    // 連著看不懂的合成一段
    let mut all: Vec<Part> = Vec::new();
    for p in out {
        match all.last_mut() {
            Some(l) if l.tok == Tok::What && p.tok == Tok::What && c[p.from].sep.is_empty() => l.to = p.to,
            _ => all.push(p),
        }
    }
    all
}

// ---------- 條件 ----------

#[derive(Clone, Debug)]
struct Who {
    ent: Ent,
    roles: Vec<&'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    /// 都要有；沒有這樣的歌就其中一位
    Try,
    All,
    Any,
}

/// 用「和」「或」連著的幾個名字；每個名字可能指好幾個。
#[derive(Clone, Debug)]
struct Group {
    mode: Mode,
    names: Vec<(Vec<Ent>, Vec<&'static str>)>,
}

#[derive(Clone, Debug, Default)]
struct Ask {
    groups: Vec<Group>,
    works: Vec<Vec<Ent>>,
    themes: BTreeSet<i64>,
    years: Vec<(Option<i64>, Option<i64>)>,
    flags: Vec<Flag>,
    not: Vec<Cond>,
    n: Option<usize>,
    total: Option<f64>,
    each: (Option<f64>, Option<f64>),
    order: Option<&'static str>,
    save: Option<String>,
    verb: bool,
    /// 有「的歌」這類不影響意思的詞
    loose: bool,
    /// 名稱以外的詞有幾個
    said: usize,
    bad: Vec<String>,
}

/// 不要的一項。
#[derive(Clone, Debug)]
enum Cond {
    Ent(Vec<Ent>, Vec<&'static str>),
    Theme(&'static [i64]),
    Years(Option<i64>, Option<i64>),
    Flag(Flag),
}

/// 清單的名稱：叫「夜晚」、存成「夜晚」、存成夜晚歌單。拿掉名稱之後的句子，與名稱。
fn named(s: &str) -> (String, Option<String>) {
    static RULES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        const LIST: &str = r"(?:播放清單|播放清单|播放列表|歌單|歌单|清單|清单|列表|プレイリスト|リスト|playlist)";
        [
            // 叫「X」、named "X"
            r#"(?i)[\s，,、]*(?:名字|名稱|名称|名前)?\s*(?:就?叫做?|取名為?|命名為?|命名为?|名為|名为|名稱是|名字是|名称是|標題是|named|called|titled|名前は|タイトルは)\s*[:：]?\s*[「『"“']([^」』"”']{1,100})[」』"”'](?:で|に)?"#.to_string(),
            // 「X」というプレイリスト
            format!(r#"(?i)[「『"“]([^」』"”]{{1,100}})[」』"”]\s*(?:という(?:名前)?(?:の|で)?|って(?:いう)?(?:名前)?(?:の|で)?|の)\s*(?P<k>{LIST}\S*)$"#),
            // 存成「X」、存成播放清單「X」、save as "X"
            format!(r#"(?i)((?:存成|存為|存为|做成|保存成|保存為|保存为|save\s+(?:it\s+|them\s+)?(?:as|to))\s*(?:一份|一個|一个|個|个|a\s+)?\s*{LIST}?)\s*[:：]?\s*[「『"“']([^」』"”']{{1,100}})[」』"”']\s*{LIST}?"#),
            // 存成播放清單叫 X：後面整段都是名稱
            r"(?i)[\s，,、]*(?:就?叫做|就?叫|取名為?|命名為?|命名为?|名為|名为|named|called|titled)\s*[:：]?\s*([^\s「『].{0,99})$".to_string(),
            // 存成夜晚歌單
            r"(?i)(?:存成|存為|存为|做成|保存成|保存为)\s*([^\s「『，,、]{1,30}?)的?(?:播放清單|播放清单|播放列表|歌單|歌单|清單|清单)\s*$".to_string(),
        ].iter().map(|r| Regex::new(r).expect("內建的規則")).collect()
    });
    static WANTS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)存|清單|清单|歌單|歌单|列表|做成|保存|リスト|playlist|save").expect("內建的規則"));
    if !WANTS.is_match(s) {
        return (s.into(), None);
    }
    for (i, r) in RULES.iter().enumerate() {
        let Some(m) = r.captures(s) else { continue };
        let name = m.get(if i == 2 { 2 } else { 1 }).map_or("", |x| x.as_str()).trim().to_string();
        // 「存成一份清單」「存成播放清單」不是名稱
        if name.is_empty() || (i == 4 && (WORDS.contains_key(&plain(&format!("存成{name}清單"))) || ["一份", "一個", "一个", "個", "个", "新的", "一張", "播放"].contains(&name.as_str()))) {
            continue;
        }
        let whole = m.get(0).map_or(0..0, |x| x.range());
        let keep = match i { 1 => m.name("k").map_or("", |k| k.as_str()).to_string(), 2 => format!("{} 播放清單", ""), 4 => "存成播放清單".into(), _ => String::new() };
        return (format!("{} {keep} {}", &s[..whole.start], &s[whole.end..]), Some(name));
    }
    (s.into(), None)
}

fn read(s: &str, names: &Names, now: f64) -> (Ask, Vec<(String, Tok)>) {
    let s: String = s.nfkc().take(LONG * 2).collect();
    let (s, name) = named(&s);
    let c: Vec<Ch> = chars(&s).into_iter().take(LONG).collect();
    let this = year(now);
    let parts = cut(&s, &c, names, this);
    // give me 5 ED songs：數字後面隔了別的詞才是「songs」
    let raw = |p: &Part| &s[c[p.from].at..c[p.to - 1].end];
    let mut parts = parts;
    for i in 0..parts.len() {
        if parts[i].tok == Tok::What && raw(&parts[i]).len() <= 3 {
            if let (Ok(n @ 1..), true) = (raw(&parts[i]).parse(), parts[i + 1..].iter().take(4).any(|p| raw(p).to_lowercase().ends_with("songs") || raw(p).eq_ignore_ascii_case("tracks"))) {
                parts[i].tok = Tok::Count(n);
            }
        }
    }
    let mut a = Ask { save: name, ..Ask::default() };
    let debug = parts.iter().map(|p| (s[c[p.from].at..c[p.to - 1].end].to_string(), p.tok.clone())).collect();
    // 標點也算連接：、 & + × ・ /；逗號只連名字，不連「不要」後面的
    let sep = |p: &Part| c[p.from].sep.as_str();
    let joined = |p: &Part| sep(p).contains(['、', '&', '+', '×', '・', '/', '､']);
    let comma = |p: &Part| sep(p).contains([',', '，']);
    let mut t: Vec<(Tok, bool, bool, String)> = Vec::new(); // 詞、前面有空格、前面是逗號、原文
    for (i, p) in parts.iter().enumerate() {
        if i > 0 && joined(p) && !matches!(p.tok, Tok::And | Tok::Or) {
            // 「さくらの曲、坂本真綾以外で」：前一段已經說完了
            let ended = matches!(parts[i - 1].tok, Tok::Fill | Tok::Verb | Tok::What);
            t.push((Tok::And, false, false, if ended { "|".into() } else { String::new() }));
        }
        // 減號緊接著的不要
        let sp = sep(p);
        if sp.ends_with('-') && (i == 0 || sp.len() > 1) && !matches!(p.tok, Tok::Years(..) | Tok::What) {
            t.push((Tok::Not, true, false, "-".into()));
        }
        // 2005-2010、2005~2010
        if i > 0 && matches!(p.tok, Tok::Years(..)) && matches!(parts[i - 1].tok, Tok::Years(..)) && sp.trim().chars().all(|c| "-~〜～–—―−".contains(c)) && !sp.trim().is_empty() {
            t.push((Tok::To, false, false, String::new()));
        }
        let raw = &s[c[p.from].at..c[p.to - 1].end];
        if p.tok == Tok::What {
            a.bad.push(raw.to_string());
        }
        t.push((p.tok.clone(), !sp.is_empty(), comma(p), raw.to_string()));
    }
    a.verb = t.iter().any(|x| x.0 == Tok::Verb);
    a.said = t.iter().filter(|x| !matches!(x.0, Tok::Ent(_) | Tok::Fill | Tok::Verb | Tok::What | Tok::And | Tok::Or | Tok::To | Tok::Side(_))).count();
    // 「放 3 分鐘以內」的「放」、「的」都不影響後面怎麼接
    let mut l: Vec<(Tok, bool, bool, String)> = Vec::new();
    let (mut comma, mut space) = (false, false);
    a.loose = t.iter().any(|x| x.0 == Tok::Fill);
    for mut x in t {
        comma |= x.2;
        space |= x.1;
        if !matches!(x.0, Tok::Fill | Tok::Verb | Tok::What) {
            x.2 = std::mem::take(&mut comma);
            // 「LiSA 的歌不要」還是緊接著的；其他的，中間隔了別的詞也算有空格
            let far = std::mem::take(&mut space);
            x.1 |= far && x.0 != Tok::Not;
            l.push(x);
        }
    }
    behind(&mut l, &mut a.bad);
    // 「前 10 首」不是「以前」
    for i in (1..l.len()).rev() {
        if matches!(l[i].0, Tok::Count(_)) && matches!(l[i - 1].0, Tok::Side("before")) && !l[i - 1].3.is_ascii() {
            l.remove(i - 1);
        }
    }
    years(&mut l);
    lengths(&mut l, &mut a);
    // 身分接在哪個名字上
    let style = l.iter().position(|x| matches!(x.0, Tok::Role(..))).is_some_and(|r| !l[..r].iter().any(|x| matches!(x.0, Tok::Ent(_))));
    let mut roles: HashMap<usize, Vec<&'static str>> = HashMap::new();
    let mut i = 0;
    while i < l.len() {
        let Tok::Role(_, force) = l[i].0 else { i += 1; continue };
        let mut j = i;
        let mut mine: Vec<&'static str> = Vec::new();
        while j < l.len() {
            match l[j].0 {
                Tok::Role(r, _) => { if !mine.contains(&r) { mine.push(r) } }
                Tok::And if matches!(l.get(j + 1), Some((Tok::Role(..), ..))) => {}
                _ => break,
            }
            j += 1;
        }
        let ent = |k: Option<usize>| k.filter(|k| matches!(l.get(*k), Some((Tok::Ent(_), ..))));
        let before = ent(i.checked_sub(1)).filter(|k| !roles.contains_key(k));
        let after = ent(Some(j));
        let to = if force || (style && after.is_some()) { after.map(|k| (k, 1)) } else { before.map(|k| (k, -1)).or(after.map(|k| (k, 1))) };
        match to {
            Some((k, way)) => {
                // 「A 和 B 作曲」：連著的都算
                let mut k = k as i64;
                loop {
                    roles.entry(k as usize).or_default().extend(mine.iter().copied());
                    let next = k + way * 2;
                    if next < 0 || !matches!(l.get((k + way) as usize), Some((Tok::And | Tok::Or, ..))) || !matches!(l.get(next as usize), Some((Tok::Ent(_), ..))) || roles.contains_key(&(next as usize)) || way > 0 && matches!(l.get(next as usize + 1), Some((Tok::Role(..), ..))) {
                        break;
                    }
                    k = next;
                }
            }
            // 名字看不懂時，說那個名字就好
            None => if a.bad.is_empty() { a.bad.push(l[i..j].iter().map(|x| x.3.as_str()).collect()) },
        }
        i = j;
    }
    // 照順序收進條件
    let mut i = 0;
    let mut not = false; // 正在「不要」後面
    let mut open: Option<Mode> = None; // 剛剛的連接詞
    let mut last: Option<bool> = None; // 上一項是不是名字，而且還能接
    let (mut together, mut sung) = (false, false);
    // 這一項前面連著的都放進「不要」：X 以外
    let mut trail: Vec<Cond> = Vec::new();
    while i < l.len() {
        let (tok, _, comma, raw) = l[i].clone();
        let item = match &tok {
            Tok::Ent(e) => Some(Cond::Ent(e.clone(), roles.get(&i).cloned().unwrap_or_default())),
            Tok::Theme(u) => Some(Cond::Theme(u)),
            Tok::Flag(f) => Some(Cond::Flag(*f)),
            Tok::Years(x, y) => Some(Cond::Years((*x > i64::MIN).then_some(*x), (*y < i64::MAX).then_some(*y))),
            _ => None,
        };
        if let Some(item) = item {
            let linked = open.is_some();
            if !linked {
                // 「不要」只管緊接的一串
                if not && last.is_some() {
                    not = false;
                }
                trail.clear();
            }
            trail.push(item.clone());
            // 後面是「以外」的，等一下再放
            let mut k = i + 1;
            while matches!(l.get(k), Some((Tok::And | Tok::Or | Tok::Ent(_) | Tok::Theme(_) | Tok::Flag(_) | Tok::Years(..) | Tok::Role(..), ..))) && (matches!(l[k].0, Tok::And | Tok::Or | Tok::Role(..)) || matches!(l[k - 1].0, Tok::And | Tok::Or)) {
                // 頓號隔開的不同種東西是兩句話：「やなぎなぎの曲、ピアノ版以外で」
                let said = |i: usize| roles.get(&i);
                let own = (k + 1..l.len()).find(|n| matches!(l[*n].0, Tok::Ent(_))).is_some_and(|n| said(n).is_some() && said(i).is_some() && said(n) != said(i));
                if l[k].0 == Tok::And && (l[k].3 == "|" || l[k].3.is_empty() && own || l[k].3.is_empty() && !matches!(l[k - 1].0, Tok::Role(..)) && l.get(k + 1).is_some_and(|x| sort(&x.0) != sort(&l[k - 1].0))) {
                    break;
                }
                k += 1;
            }
            let out = matches!(l.get(k), Some((Tok::NotAfter, ..))) || (k + 1 == l.len() && matches!(l.get(k), Some((Tok::Not, ..))));
            if not || out {
                a.not.push(item);
            } else {
                a.take(item, if linked { open } else if comma && last == Some(true) { Some(Mode::Try) } else { None }, last == Some(true));
            }
            last = Some(matches!(tok, Tok::Ent(_)));
            open = None;
        } else {
            match tok {
                Tok::Not => (not, open, last) = (true, None, None),
                Tok::NotAfter => {
                    if trail.is_empty() {
                        a.bad.push(raw);
                    }
                    (not, open, last) = (false, None, None);
                }
                Tok::And => open = Some(Mode::Try),
                Tok::Or => open = Some(Mode::Any),
                Tok::Together => (together, sung) = (true, sung || raw.contains(['唱', '演']) || raw.contains("デュ") || raw == "duet"),
                Tok::Order(o) => a.order = Some(o),
                Tok::Count(n) => a.n = Some(n),
                Tok::Save => { a.save.get_or_insert_default(); }
                Tok::Side(_) | Tok::To => a.bad.push(raw),
                Tok::Most | Tok::Least | Tok::Each | Tok::Time(_) => a.bad.push(raw),
                _ => {}
            }
        }
        i += 1;
    }
    if together {
        a.groups.iter_mut().filter(|g| g.names.len() > 1).for_each(|g| {
            g.mode = Mode::All;
            if sung {
                g.names.iter_mut().filter(|n| n.1.is_empty()).for_each(|n| n.1.push("artist"));
            }
        });
    }
    a.bad.retain(|b| !b.is_empty());
    (a, debug)
}

/// 是哪一種東西：人和作品分開算。
fn sort(t: &Tok) -> u8 {
    match t {
        Tok::Ent(e) if e.iter().all(|x| matches!(x, Ent::Works(_))) => 1,
        Tok::Ent(_) => 2,
        Tok::Theme(_) => 3,
        Tok::Flag(_) => 4,
        Tok::Years(..) => 5,
        _ => 0,
    }
}

fn year(now: f64) -> i64 {
    // 只要年份：從 1970 年起算的天數換成年
    let d = (now / DAY) as i64 + 719_468;
    let era = d.div_euclid(146_097);
    let e = d.rem_euclid(146_097);
    let y = (e - e / 1460 + e / 36524 - e / 146_096) / 365;
    let doy = e - (365 * y + y / 4 - y / 100);
    y + era * 400 + i64::from((5 * doy + 2) / 153 >= 10)
}

type Item = (Tok, bool, bool, String);

/// 「現場版不要，伴奏也不要」：「不要」說的是前面那個。寫在前面、後面都說得通的，不要猜，不然會剛好放出不要的那些。
fn behind(l: &mut [Item], bad: &mut Vec<String>) {
    let item = |x: &Item| matches!(x.0, Tok::Ent(_) | Tok::Theme(_) | Tok::Flag(_) | Tok::Years(..) | Tok::Role(..));
    // 只能寫在前面的
    let fore = |r: &str| r.is_ascii() || ["除了", "不是", "不過", "不过", "但", "可是", "而", "無", "无", "没有", "沒有"].iter().any(|w| r.starts_with(w));
    // 後面的先看：「伴奏不要 現場不要」的第二個確定了，第一個也是一樣的寫法
    let mut style = false;
    for i in (1..l.len()).rev() {
        if l[i].0 != Tok::Not || l[i].3 == "-" || l[i].2 || !item(&l[i - 1]) {
            continue;
        }
        let (tight, fore) = (!l[i].1, fore(&l[i].3));
        let back = match l.get(i + 1) {
            None => true,
            Some(x) if x.2 => true,
            _ if fore => false,
            // 首數、順序、存成清單不能不要；「麻枝准 不要 隨機 Lia」說的是後面的 Lia
            Some((Tok::Count(_) | Tok::Order(_) | Tok::Save, ..)) => tight || !l[i + 1..].iter().any(item),
            Some((Tok::Time(_) | Tok::Most | Tok::Least | Tok::Each, ..)) => {
                // 「不要 5 分鐘以上的」
                if !tight { bad.push(l[i].3.clone()) }
                tight
            }
            Some(x) if tight && x.1 && item(x) => {
                if !style { bad.push(l[i].3.clone()) }
                true
            }
            _ => false,
        };
        if back {
            l[i].0 = Tok::NotAfter;
            style |= tight;
        }
    }
}

/// 2005 到 2010、2010 年以後、since 2010。
fn years(l: &mut Vec<Item>) {
    let mut i = 0;
    while i < l.len() {
        let Tok::Years(a, b) = l[i].0 else { i += 1; continue };
        if let (Some((Tok::To, ..)), Some((Tok::Years(_, d), ..))) = (l.get(i + 1), l.get(i + 2)) {
            let d = *d;
            if d >= a {
                l[i].0 = Tok::Years(a, d);
                l.drain(i + 1..i + 3);
                // 2005 年から 2010 年まで
                if matches!(l.get(i + 1), Some((Tok::Side("to"), ..))) {
                    l.remove(i + 1);
                }
                i += 1;
                continue;
            }
        }
        let side = |s: &str| match s { "to" => (i64::MIN, b), "from" => (a, i64::MAX), "before" => (i64::MIN, a - 1), _ => (b + 1, i64::MAX) };
        if let Some((Tok::Side(s), ..)) = l.get(i + 1) {
            let (x, y) = side(s);
            l[i].0 = Tok::Years(x, y);
            l.remove(i + 1);
        } else if matches!(l.get(i + 1), Some((Tok::To, _, _, r)) if r == "から") {
            l[i].0 = Tok::Years(a, i64::MAX);
            l.remove(i + 1);
        } else if let Some((Tok::Side(s), _, _, raw)) = i.checked_sub(1).and_then(|k| l.get(k)) {
            // 英文的寫在前面
            if raw.is_ascii() || raw.contains(['早', '晚']) {
                let (x, y) = side(s);
                l[i].0 = Tok::Years(x, y);
                l.remove(i - 1);
                continue;
            }
        }
        i += 1;
    }
    // 2005 年以後 2010 年以前、2005 年以後到 2010 年：中間那一段。寫「或」的不是
    let mut i = 0;
    while i < l.len() {
        let n = if matches!(l.get(i + 1), Some((Tok::To | Tok::And, ..))) { i + 2 } else { i + 1 };
        let to = matches!(l.get(i + 1), Some((Tok::To, ..)));
        if let (Tok::Years(a, b), Some((Tok::Years(c, d), ..))) = (&l[i].0, l.get(n)) {
            if let Some((x, y)) = if to && *b == i64::MAX && *d < i64::MAX && a <= d { Some((*a, *d)) } else { between((*a, *b), (*c, *d)) } {
                l[i].0 = Tok::Years(x, y);
                l.drain(i + 1..=n);
                continue;
            }
        }
        i += 1;
    }
}

/// 一個只有起點、一個只有終點，而且中間有重疊：重疊的那一段。
fn between(p: (i64, i64), q: (i64, i64)) -> Option<(i64, i64)> {
    let (from, to) = if p.1 == i64::MAX { (p, q) } else { (q, p) };
    (from.1 == i64::MAX && to.0 == i64::MIN && from.0 > i64::MIN && to.1 < i64::MAX && from.0 <= to.1).then_some((from.0, to.1))
}

/// 時間：每首多長，或全部加起來多長。
fn lengths(l: &mut Vec<Item>, a: &mut Ask) {
    const SHORT: f64 = 15.0 * 60.0;
    let mut i = 0;
    while i < l.len() {
        let is = |k: Option<usize>, t: &Tok| k.and_then(|k| l.get(k)).is_some_and(|x| x.0 == *t);
        match l[i].0 {
            Tok::Time(t) => {
                let (before, after) = (i.checked_sub(1), Some(i + 1));
                let side = [(before, Tok::Most), (after, Tok::Most), (before, Tok::Least), (after, Tok::Least)].into_iter().find(|x| is(x.0, &x.1));
                let (mut from, mut to) = (i, i + 1);
                if let Some((k, _)) = &side {
                    (from, to) = (from.min(k.unwrap_or(i)), to.max(k.unwrap_or(i) + 1));
                }
                let each = is(from.checked_sub(1), &Tok::Each) || is(Some(to), &Tok::Each);
                match side.map(|x| x.1) {
                    Some(Tok::Least) => a.each.0 = Some(t),
                    Some(_) if each || t <= SHORT => a.each.1 = Some(t),
                    _ if each => a.each.1 = Some(t),
                    _ => a.total = Some(t),
                }
                if is(from.checked_sub(1), &Tok::Each) {
                    from -= 1;
                } else if is(Some(to), &Tok::Each) {
                    to += 1;
                }
                l.drain(from..to);
                i = from;
            }
            // 10 首以內、最多 10 首
            Tok::Count(_) => {
                if is(Some(i + 1), &Tok::Most) {
                    l.remove(i + 1);
                } else if is(i.checked_sub(1), &Tok::Most) {
                    l.remove(i - 1);
                    continue;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
}

impl Ask {
    /// 收進一項。`link` 是和前一項的連接詞；`near` 是前一項也是名字。
    fn take(&mut self, c: Cond, link: Option<Mode>, near: bool) {
        match c {
            Cond::Theme(u) => self.themes.extend(u),
            Cond::Years(a, b) => {
                // 中間隔了別的條件的「2005 年以後 LiSA 2010 年以前」
                let full = |y: (Option<i64>, Option<i64>)| (y.0.unwrap_or(i64::MIN), y.1.unwrap_or(i64::MAX));
                match self.years.last_mut().filter(|_| link != Some(Mode::Any)) {
                    Some(y) if between(full(*y), full((a, b))).is_some() => *y = between(full(*y), full((a, b))).map_or(*y, |(x, z)| (Some(x), Some(z))),
                    _ => self.years.push((a, b)),
                }
            }
            Cond::Flag(f) => if !self.flags.contains(&f) { self.flags.push(f) },
            Cond::Ent(e, roles) => {
                // 只可能是作品的放一起；可能是人的先當成人，之後兩種都試
                if e.iter().all(|x| matches!(x, Ent::Works(_))) {
                    self.works.push(e);
                    return;
                }
                match (link, self.groups.last_mut()) {
                    (Some(m), Some(g)) if near => {
                        if m == Mode::Any {
                            g.mode = Mode::Any;
                        } else if g.names.len() == 1 {
                            g.mode = Mode::Try;
                        }
                        g.names.push((e, roles));
                    }
                    _ => self.groups.push(Group { mode: Mode::All, names: vec![(e, roles)] }),
                }
            }
        }
    }

    fn filters(&self) -> bool {
        (self.order.is_some() && (self.n.is_some() || self.total.is_some())) || !self.groups.is_empty() || !self.works.is_empty() || !self.themes.is_empty() || !self.years.is_empty() || !self.flags.is_empty() || !self.not.is_empty() || self.each != (None, None)
    }
}

// ---------- 找歌 ----------

/// 選定每個名字指的是誰之後的條件。
#[derive(Clone, Debug)]
struct Plan {
    who: Vec<(Mode, Vec<Who>)>,
    works: BTreeSet<usize>,
}

struct Songs<'a> {
    db: &'a Connection,
    names: &'a Names,
    now: f64,
    themes: Vec<themes::Theme>,
    credits: HashMap<i64, Vec<(i64, String, bool, bool)>>,
    works: HashMap<usize, HashSet<i64>>,
    flags: HashMap<u8, HashSet<i64>>,
}

impl Songs<'_> {
    fn ids(&self, sql: &str) -> Result<HashSet<i64>> {
        Ok(lib::ids(self.db, sql, vec![])?.into_iter().collect())
    }

    /// 這個人在哪些歌、是什麼身分：歌、身分、是唱成別的角色、這個人自己是那個角色。
    fn credits(&mut self, id: i64) -> Result<&[(i64, String, bool, bool)]> {
        if !self.credits.contains_key(&id) {
            let mut q = self.db.prepare_cached("SELECT track_id,role,person_id=?1 AND char_id IS NOT NULL,COALESCE(char_id=?1,0) FROM credits WHERE person_id=?1 OR char_id=?1").map_err(err)?;
            let l = q.query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).map_err(err)?.collect::<rusqlite::Result<Vec<_>>>().map_err(err)?;
            self.credits.insert(id, l);
        }
        Ok(&self.credits[&id])
    }

    /// 一個人，每一種身分都要有。
    fn by(&mut self, id: i64, roles: &[&str]) -> Result<HashSet<i64>> {
        let is = self.names.people.get(&id).is_some_and(|p| p.1);
        let l = self.credits(id)?;
        let one = |r: &str| -> HashSet<i64> {
            l.iter().filter(|x| match r {
                "voice" => x.2 || (is && x.3),
                // 說「角色」的是聲優時，說的是他唱的角色歌
                "char" => x.3 || (!is && x.2),
                r => x.1 == r && !x.3 || (r == "artist" && x.3),
            }).map(|x| x.0).collect()
        };
        let mut it = roles.iter().map(|r| one(r));
        Ok(match it.next() {
            None => l.iter().map(|x| x.0).collect(),
            Some(first) => it.fold(first, |a, b| a.intersection(&b).copied().collect()),
        })
    }

    fn work(&mut self, i: usize) -> Result<&HashSet<i64>> {
        if !self.works.contains_key(&i) {
            let l = works::tracks(self.db, &self.names.works[i])?.into_iter().collect();
            self.works.insert(i, l);
        }
        Ok(&self.works[&i])
    }

    /// 是片頭曲、片尾曲或插入歌的。說了作品時，要是那部作品的。
    fn theme(&self, uses: &[i64], works: Option<&BTreeSet<usize>>) -> Result<HashSet<i64>> {
        static SAID: LazyLock<[(i64, Regex); 3]> = LazyLock::new(|| {
            let r = |s: &str| Regex::new(s).expect("內建的規則");
            [(3003, r(r"(?i)オープニング|\bOP\b|opening")), (3004, r(r"(?i)エンディング|\bED\b|ending")), (3005, r(r"挿入歌|劇中歌"))]
        });
        let keys: Option<HashSet<&str>> = works.map(|w| w.iter().map(|i| self.names.works[*i].key.as_str()).collect());
        let mut out: HashSet<i64> = self.themes.iter().filter(|t| t.uses.iter().any(|u| uses.contains(u)) && keys.as_ref().is_none_or(|k| k.contains(t.key.as_str()))).map(|t| t.id).collect();
        // 曲名自己寫明的：TVアニメ「X」オープニングテーマ
        let mut q = self.db.prepare_cached("SELECT id,title FROM tracks WHERE instr(title,'「')>0 OR instr(title,'『')>0").map_err(err)?;
        for r in q.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))).map_err(err)? {
            let (id, title) = r.map_err(err)?;
            let Some(w) = judge::song_work(&title) else { continue };
            let Some((_, rest)) = title.split_once(&w) else { continue };
            if keys.as_ref().is_none_or(|k| k.contains(judge::tkey(&w).as_str())) && SAID.iter().any(|(u, r)| uses.contains(u) && r.is_match(rest)) && !KINDS[0].1.is_match(&title) {
                out.insert(id);
            }
        }
        Ok(out)
    }

    fn years(&self, l: &[(Option<i64>, Option<i64>)]) -> Result<HashSet<i64>> {
        let c: Vec<String> = l.iter().map(|(a, b)| format!("(a.year>0 AND a.year BETWEEN {} AND {})", a.unwrap_or(1), b.unwrap_or(9999))).collect();
        self.ids(&format!("SELECT t.id FROM tracks t{} JOIN albums a ON a.id=COALESCE(s.main,t.album_id) WHERE {}", lib::DISCS, c.join(" OR ")))
    }

    fn flag(&mut self, f: Flag) -> Result<&HashSet<i64>> {
        if !self.flags.contains_key(&(f as u8)) {
            let l = match f {
                Flag::Heard | Flag::Unheard => {
                    let on: HashSet<i64> = lib::ids(self.db, &format!("SELECT t.id FROM tracks t WHERE t.path IN (SELECT path FROM ({}) WHERE n>0)", heard_paths()), vec![])?.into_iter().collect();
                    if f == Flag::Heard { on } else { self.ids("SELECT id FROM tracks")?.into_iter().filter(|i| !on.contains(i)).collect() }
                }
                Flag::Old => self.ids(&format!("SELECT t.id FROM tracks t JOIN (SELECT path,MAX(at) last FROM plays GROUP BY path) k ON k.path=t.path WHERE k.last<{}", self.now - 182.0 * DAY))?,
                Flag::Liked => self.ids("SELECT t.id FROM tracks t JOIN likes k ON k.path=t.path")?,
                Flag::New => self.ids(&format!("SELECT id FROM tracks WHERE added>={}", self.now - 30.0 * DAY))?,
                Flag::Ost | Flag::Inst | Flag::Live | Flag::Remix | Flag::Piano => {
                    let (sql, r) = match KINDS.iter().find(|k| k.0 == f) {
                        Some(k) => ("SELECT id,title FROM tracks", &k.1),
                        None => ("SELECT t.id,a.title FROM tracks t JOIN albums a ON a.id=t.album_id", &*OST),
                    };
                    let mut q = self.db.prepare_cached(sql).map_err(err)?;
                    let mut rows = q.query([]).map_err(err)?;
                    let mut out = HashSet::new();
                    while let Some(x) = rows.next().map_err(err)? {
                        if x.get_ref(1).map_err(err)?.as_str().is_ok_and(|t| r.is_match(t)) {
                            out.insert(x.get(0).map_err(err)?);
                        }
                    }
                    out
                }
            };
            self.flags.insert(f as u8, l);
        }
        Ok(&self.flags[&(f as u8)])
    }

    /// 符合的歌，還沒排序；第二個是「和」最後當成「或」了沒有。
    fn find(&mut self, a: &Ask, p: &Plan) -> Result<(HashSet<i64>, bool)> {
        let mut sets: Vec<HashSet<i64>> = Vec::new();
        if !p.works.is_empty() {
            let mut all = HashSet::new();
            for i in &p.works {
                all.extend(self.work(*i)?);
            }
            sets.push(all);
        }
        if !a.themes.is_empty() {
            let u: Vec<i64> = a.themes.iter().copied().collect();
            sets.push(self.theme(&u, Some(&p.works).filter(|w| !w.is_empty()))?);
        }
        if !a.years.is_empty() {
            sets.push(self.years(&a.years)?);
        }
        for f in &a.flags {
            sets.push(self.flag(*f)?.clone());
        }
        if a.each != (None, None) {
            sets.push(self.ids(&format!("SELECT id FROM tracks WHERE dur>0 AND dur BETWEEN {} AND {}", a.each.0.unwrap_or(0.0), a.each.1.unwrap_or(1e9)))?);
        }
        let mut out: HashSet<i64> = HashSet::new();
        for c in &a.not {
            match c {
                Cond::Ent(e, roles) => for e in e {
                    match e {
                        Ent::Person(i) => out.extend(self.by(*i, roles)?),
                        Ent::Works(l) => for i in l { out.extend(self.work(*i)?) },
                    }
                },
                Cond::Theme(u) => out.extend(self.theme(u, None)?),
                Cond::Years(x, y) => out.extend(self.years(&[(*x, *y)])?),
                Cond::Flag(f) => out.extend(self.flag(*f)?),
            }
        }
        // 先看其他條件，「和」才知道有沒有都有的歌
        let start = sets.into_iter().reduce(|a, b| a.intersection(&b).copied().collect());
        let start = match start { Some(s) => s, None => self.ids("SELECT id FROM tracks")? };
        let mut now: HashSet<i64> = start.difference(&out).copied().collect();
        let mut any = false;
        for (mode, l) in &p.who {
            let each: Vec<HashSet<i64>> = l.iter().map(|w| match w.ent { Ent::Person(i) => self.by(i, &w.roles), _ => Ok(HashSet::new()) }).collect::<Result<_>>()?;
            let all = |now: &HashSet<i64>| now.iter().filter(|i| each.iter().all(|e| e.contains(i))).copied().collect::<HashSet<_>>();
            let one = |now: &HashSet<i64>| now.iter().filter(|i| each.iter().any(|e| e.contains(i))).copied().collect::<HashSet<_>>();
            now = match mode {
                Mode::All => all(&now),
                Mode::Any => { any |= l.len() > 1; one(&now) }
                Mode::Try => {
                    let x = all(&now);
                    if x.is_empty() { any |= l.len() > 1; one(&now) } else { x }
                }
            };
        }
        Ok((now, any))
    }
}

fn heard_paths() -> String {
    format!("SELECT path,n FROM {}", crate::brought::counts("COUNT(*)"))
}

/// 排好順序；同一張專輯的其他版本不重複放。
fn arrange(db: &Connection, a: &Ask, ids: HashSet<i64>, rng: &mut fastrand::Rng) -> Result<(Vec<i64>, f64)> {
    let (homes, hidden) = (discs::homes(db)?, editions::hidden(db)?);
    let mut q = db.prepare_cached(&format!("SELECT t.id,t.album_id,COALESCE(t.dur,0),COALESCE(a.year,0) FROM json_each(?) j JOIN tracks t ON t.id=j.value{} JOIN albums a ON a.id=COALESCE(s.main,t.album_id) ORDER BY {}", lib::DISCS, lib::ORDER)).map_err(err)?;
    let mut l: Vec<(i64, i64, f64, i64)> = q.query_map([json!(ids.into_iter().collect::<Vec<_>>()).to_string()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
    l.iter_mut().for_each(|x| x.1 = homes.get(&x.1).copied().unwrap_or(x.1));
    let here: HashSet<i64> = l.iter().map(|x| x.1).collect();
    l.retain(|x| hidden.get(&x.1).is_none_or(|m| !here.contains(m)));
    let limited = a.n.is_some() || a.total.is_some();
    match a.order {
        Some("random") => rng.shuffle(&mut l),
        None if limited => rng.shuffle(&mut l),
        Some("old") => l.sort_by_key(|x| (x.3 == 0, x.3)),
        Some("long") => l.sort_by(|a, b| b.2.total_cmp(&a.2)),
        Some("short") => l.sort_by(|a, b| a.2.total_cmp(&b.2)),
        Some("plays") => {
            let mut n: HashMap<i64, i64> = HashMap::new();
            let mut q = db.prepare_cached(&format!("SELECT t.id,k.n FROM ({}) k JOIN tracks t ON t.path=k.path", heard_paths())).map_err(err)?;
            for r in q.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(err)? {
                let (id, k): (i64, i64) = r.map_err(err)?;
                n.insert(id, k);
            }
            l.retain(|x| n.contains_key(&x.0));
            l.sort_by_key(|x| std::cmp::Reverse(n.get(&x.0).copied().unwrap_or(0)));
        }
        _ => {}
    }
    if let Some(most) = a.total {
        let mut sum = 0.0;
        l.retain(|x| { let ok = x.2 > 0.0 && sum + x.2 <= most; if ok { sum += x.2 } ok });
    }
    if let Some(n) = a.n {
        l.truncate(n);
    }
    let dur = l.iter().map(|x| x.2).sum();
    Ok((l.into_iter().map(|x| x.0).collect(), dur))
}

fn use_name(u: i64) -> &'static str {
    match u { 3003 => "op", 3004 => "ed", _ => "in" }
}

fn flag_name(f: Flag) -> (&'static str, bool) {
    match f { Flag::Heard => ("heard", true), Flag::Unheard => ("heard", false), Flag::Old => ("old", true), Flag::Liked => ("liked", true), Flag::New => ("new", true), Flag::Ost => ("ost", true), Flag::Inst => ("inst", true), Flag::Live => ("live", true), Flag::Remix => ("remix", true), Flag::Piano => ("piano", true) }
}

/// 理解成什麼，寫成畫面與題目都看得懂的樣子（`core/tests/fixtures/say/README.md`）。
fn shown(names: &Names, a: &Ask, p: &Plan, any: bool) -> Value {
    let mut m = Map::new();
    let who = |e: &Ent, roles: &[&str]| -> Vec<Value> { if roles.is_empty() { vec![json!([names.label(e), "any"])] } else { roles.iter().map(|r| json!([names.label(e), r])).collect() } };
    let list: Vec<Value> = p.who.iter().flat_map(|g| &g.1).flat_map(|w| who(&w.ent, &w.roles)).collect();
    if !list.is_empty() {
        m.insert("who".into(), json!(list));
        if any {
            m.insert("who_or".into(), json!(true));
        }
    }
    if !p.works.is_empty() {
        m.insert("work".into(), json!(p.works.iter().map(|i| &names.works[*i].name).collect::<Vec<_>>()));
    }
    if !a.themes.is_empty() {
        m.insert("theme".into(), json!(a.themes.iter().map(|u| use_name(*u)).collect::<Vec<_>>()));
    }
    if !a.years.is_empty() {
        m.insert("years".into(), json!(a.years));
    }
    for f in &a.flags {
        let (k, v) = flag_name(*f);
        m.insert(k.into(), json!(v));
    }
    let mut not = Map::new();
    let mut add = |k: &str, v: Vec<Value>| { if let Some(l) = not.entry(k).or_insert(json!([])).as_array_mut() { v.into_iter().for_each(|v| if !l.contains(&v) { l.push(v) }) } };
    let mut on = Vec::new();
    for c in &a.not {
        match c {
            Cond::Ent(e, roles) => for e in e {
                match e {
                    Ent::Person(_) => add("who", who(e, roles)),
                    Ent::Works(l) => add("work", l.iter().map(|i| json!(names.works[*i].name)).collect()),
                }
            },
            Cond::Theme(u) => add("theme", u.iter().map(|u| json!(use_name(*u))).collect()),
            Cond::Years(x, y) => add("years", vec![json!([x, y])]),
            Cond::Flag(f) => on.push(flag_name(*f)),
        }
    }
    on.into_iter().for_each(|(k, v)| drop(not.insert(k.into(), json!(v))));
    if !not.is_empty() {
        m.insert("not".into(), Value::Object(not));
    }
    let mut put = |k: &str, v: Option<Value>| if let Some(v) = v { m.insert(k.into(), v); };
    put("n", a.n.map(|n| json!(n)));
    put("total", a.total.map(|n| json!(n as i64)));
    put("each", (a.each != (None, None)).then(|| json!([a.each.0.map(|x| x as i64), a.each.1.map(|x| x as i64)])));
    put("order", a.order.map(|o| json!(o)));
    put("save", a.save.as_ref().map(|s| if s.is_empty() { json!(true) } else { json!(s) }));
    Value::Object(m)
}

/// 每個名字挑一個意思的所有組合。
fn plans(a: &Ask) -> Vec<Plan> {
    let mut out = vec![Plan { who: Vec::new(), works: BTreeSet::new() }];
    let each = |out: &mut Vec<Plan>, e: &[Ent], f: &dyn Fn(&mut Plan, &Ent)| {
        let old = std::mem::take(out);
        for p in old {
            for e in e {
                if out.len() < 64 {
                    let mut p = p.clone();
                    f(&mut p, e);
                    out.push(p);
                }
            }
        }
    };
    for w in &a.works {
        each(&mut out, w, &|p, e| if let Ent::Works(l) = e { p.works.extend(l) });
    }
    for g in &a.groups {
        out.iter_mut().for_each(|p| p.who.push((g.mode, Vec::new())));
        for (e, roles) in &g.names {
            // 說了身分的一定是人
            let e: Vec<Ent> = e.iter().filter(|x| roles.is_empty() || matches!(x, Ent::Person(_))).cloned().collect();
            each(&mut out, &e, &|p, e| match e {
                Ent::Works(l) => p.works.extend(l),
                Ent::Person(_) => if let Some(g) = p.who.last_mut() { g.1.push(Who { ent: e.clone(), roles: roles.clone() }) },
            });
        }
        out.iter_mut().for_each(|p| p.who.retain(|g| !g.1.is_empty()));
    }
    out
}

/// 這句話要播什麼。只是平常的搜尋時是 `null`。`found` 是平常的搜尋找不找得到每個詞都有的。
pub fn say(db: &Connection, names: &Names, q: &str, now: f64, found: impl Fn() -> bool, rng: &mut fastrand::Rng) -> Result<Value> {
    if q.chars().count() > LONG || !q.contains(char::is_alphanumeric) {
        return Ok(Value::Null);
    }
    // 整句就是歌名、專輯名：在找那一首
    let whole = search::fold(q);
    if names.titles.contains(&whole) {
        return Ok(Value::Null);
    }
    let (a, parts) = read(q, names, now);
    let entities = parts.iter().filter(|p| matches!(p.1, Tok::Ent(_))).count();
    // 只有一個名字，或只說了播放、隨機
    let asked = a.said > 0 || a.verb || entities > 1 || (entities == 1 && a.said > 0);
    let stuck = (a.said > 0 || (a.verb || a.loose) && entities > 0 || a.verb && a.loose) && !a.bad.is_empty();
    if stuck {
        // 說得夠清楚才提：有別的詞，而且平常的搜尋找不到
        return Ok(if found() { Value::Null } else { json!({"kind": "stuck", "bad": a.bad}) });
    }
    if !a.bad.is_empty() || !asked || (!a.filters() && !(a.verb && (a.n.is_some() || a.total.is_some()))) {
        return Ok(Value::Null);
    }
    let mut s = Songs { db, names, now, themes: themes::themes(db, "1", &[])?, credits: HashMap::new(), works: HashMap::new(), flags: HashMap::new() };
    let all = plans(&a);
    let mut hits: Vec<(Plan, HashSet<i64>, bool)> = Vec::new();
    for p in &all {
        let (ids, any) = s.find(&a, p)?;
        if !ids.is_empty() && !hits.iter().any(|h| h.1 == ids) {
            hits.push((p.clone(), ids, any));
        }
    }
    // 只有一個詞、又沒說要播的，排在原本的結果後面
    let first = a.verb || entities + a.said > 1;
    match hits.len() {
        0 => Ok(all.first().map_or(Value::Null, |p| json!({"kind": "empty", "ask": shown(names, &a, p, a.groups.iter().any(|g| g.names.len() > 1 && g.mode != Mode::All)), "first": first}))),
        1 => {
            let (p, ids, any) = hits.remove(0);
            let ask = shown(names, &a, &p, any);
            let (ids, dur) = arrange(db, &a, ids, rng)?;
            if ids.is_empty() {
                return Ok(json!({"kind": "empty", "ask": ask, "first": first}));
            }
            Ok(json!({"kind": "play", "ask": ask, "ids": ids, "n": ids.len(), "dur": dur, "first": first}))
        }
        _ => {
            let mut list = Vec::new();
            for (p, ids, any) in hits.into_iter().take(8) {
                let kinds: Vec<Value> = p.who.iter().flat_map(|g| &g.1).map(|w| json!(["person", names.label(&w.ent)])).chain(p.works.iter().map(|i| json!(["work", names.works[*i].name]))).collect();
                let ask = shown(names, &a, &p, any);
                let (ids, dur) = arrange(db, &a, ids, rng)?;
                if !ids.is_empty() {
                    list.push(json!({"ask": ask, "is": kinds, "ids": ids, "n": ids.len(), "dur": dur}));
                }
            }
            Ok(json!({"kind": "pick", "list": list, "first": first}))
        }
    }
}

/// 切成什麼詞，測試與找問題用。
#[doc(hidden)]
pub fn explain(names: &Names, q: &str, now: f64) -> String {
    let (a, p) = read(q, names, now);
    format!("{} ⇒ {a:?}", p.iter().map(|(s, t)| format!("[{s}:{t:?}]")).collect::<Vec<_>>().join(""))
}

/// 一首歌都沒有的字，不必看。
pub fn worth(q: &str) -> bool {
    q.contains(char::is_alphanumeric) && q.split(text::is_space).count() < 40
}
