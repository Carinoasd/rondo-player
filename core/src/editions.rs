//! 同一張專輯的不同版本（一般盤、限定盤、Hi-Res、重製版）歸在一起。
//!
//! 自動歸類要名稱去掉版本字樣後相同、演出者相同、而且曲目與曲長對得上；差一點就不歸，由使用者自己合併。
//! 使用者決定過的存在 `lb_edition`，以專輯的鍵對應；`lb_same` 是推導出來的結果，隨時可以重算。
//! 多片套裝（`discs.rs`）先合起來，再和別的比，所以一套算一個版本，`lb_same` 裡只有它的第一片。
use crate::discs::{self, Clue, Set};
use crate::library::{self as lib, Result};
use crate::text::{norm, strip};
use regex::Regex;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

/// `grp`：NULL 自動、空字串單獨一張、其他是使用者合併的一組。`main` 是選為主要版本的時間。
pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS lb_edition(key TEXT PRIMARY KEY, grp TEXT, main REAL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS lb_same(album_id INTEGER PRIMARY KEY, main INT);
CREATE INDEX IF NOT EXISTS lb_same_main ON lb_same(main);
";

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

// ---------- 名稱裡的版本字樣 ----------

/// 不管在不在括號裡都算版本字樣的。
const WORDS: &str = r"(?:(?:完全|初回|期間|数量|会場|店舗|通販|劇場|配信|生産|受注|限定|通常|特装|豪華|特別|デラックス|アニメ|アーティスト|キャラクター|ジャケット)+(?:盤|版|仕様)(?: ?(?:type[- ]?)?[a-z]\b)?|(?:super |limited |regular |standard |deluxe |special |expanded |first press(?:ing)? |collector'?s |anime |artist |production )+(?:edition|version|press(?:ing)?)|(?:\d{4}年? ?)?(?:digital(?:ly)? )?(?:re-?master(?:ed|ing)?|リマスター|リマスタリング)(?: ?(?:edition|version|盤|版|音源))?(?: ?\d{4})?|\d+(?:st|nd|rd|th) anniversary(?: (?:deluxe |remastered |special )?edition)?|\d+周年(?:記念)?(?:盤|版|エディション)|hi-?res(?:olution)?(?: audio)?|ハイレゾ(?:音源|版)?)";
/// 只有在括號裡才算的：放在外面可能是名稱的一部分（例如「ドラマCD」）。
const TECH: &str = r"(?:初回|初回限定|初回生産限定|期間限定|限定|通常|type[- ]?[a-z]\b|[a-z]タイプ|\d{2,3}(?:\.\d)? ?k?hz|\d{1,2} ?-?bits?|\d{2}/\d{2,3}\b|flac|dsd ?\d*|mqa|alac|aac|mp3|wav|lossless|web|(?:hybrid )?sacd(?: ?hybrid)?|shm-?cd|blu-?spec ?(?:cd)?2?|u?hqcd|(?:cd ?\+ ?)?(?:dvd|blu-?ray|bd)(?: ?付き?)?|bonus tracks?(?: version| edition)?|ボーナストラック(?:付き?)?)";
/// 括號裡的品番、數位發行的字尾。只用來對名稱，不表示內容會不同，所以不放寬曲目的條件。
const CATALOG: &str = r"[A-Z]{2,5}-\d{3,6}(?:[~〜～]\d{1,6})?";
const DIGITAL: &str = r"Single|EP";

/// 去掉版本字樣的名稱，以及被去掉的部分。
pub fn plain(title: &str) -> (String, Vec<String>) {
    static BRACKET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[(\[【〔<〈]([^()\[\]【】〔〕<>〈〉]*)[)\]】〕>〉]").expect("內建的規則"));
    static INNER: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!("(?i){WORDS}|{TECH}")).expect("內建的規則"));
    static OUTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"(?i)(?:^|[\s\-~〜～:/_|・]+)({WORDS})[\s\-~〜～]*$|\s(type[- ][a-z])$")).expect("內建的規則"));
    static CODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"[(\[]({CATALOG})[)\]]|\s-\s({DIGITAL})$")).expect("內建的規則"));
    const GAP: &[char] = &[' ', ',', '/', '&', '+', '・', '-', '_', ':', '.', '、', '~', '〜', '|'];
    let text: String = title.nfkc().collect();
    let mut marks = Vec::new();
    let text = CODE.replace_all(&text, |c: &regex::Captures| {
        marks.extend(c.iter().skip(1).flatten().map(|m| m.as_str().to_string()));
        " "
    }).into_owned();
    let mut s = BRACKET.replace_all(&text, |c: &regex::Captures| {
        if !INNER.is_match(&c[1]) {
            return c[0].to_string();
        }
        let rest = INNER.replace_all(&c[1], " ");
        let rest = rest.trim_matches(|x: char| GAP.contains(&x) || x.is_whitespace());
        if rest.is_empty() {
            marks.push(strip(&c[1]).to_string());
            return " ".into();
        }
        // 「(Vol.2 限定盤)」去掉限定盤，但 Vol.2 要留著
        marks.extend(INNER.find_iter(&c[1]).map(|m| m.as_str().to_string()));
        format!("({rest})")
    }).into_owned();
    while let Some(m) = OUTER.captures(&s) {
        marks.extend(m.iter().skip(1).flatten().map(|x| x.as_str().to_string()));
        s.truncate(m.get(0).expect("整段").start());
    }
    let s = strip(&s).to_string();
    if s.is_empty() { (text, Vec::new()) } else { (s, marks) }
}

/// 只比字母、數字與文字；標點的寫法常常不同。
pub(crate) fn letters(s: &str) -> String {
    let t: String = norm(s).chars().filter(|c| c.is_alphanumeric() || *c == 'ー').collect();
    if t.is_empty() { norm(s) } else { t }
}

/// 第幾集、第幾卷。
pub(crate) fn volumes(s: &str) -> BTreeSet<String> {
    static VOL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:vol(?:ume)?|no|part|season|episode|ep|第|#|＃)[.\s]*(\d+)|(\d+)\s*(?:巻|集|期|枚目)|([上中下前後])\s*(?:巻|編)").expect("內建的規則"));
    let t: String = s.nfkc().collect();
    let r = VOL.captures_iter(&t).filter_map(|c| c.iter().skip(1).flatten().next().map(|m| m.as_str().trim_start_matches('0').to_string())).collect();
    r
}

// ---------- 比對 ----------

pub(crate) struct Track {
    key: String,
    /// 客座演出者；一邊沒寫時不算不同
    feat: String,
    pub dur: f64,
    /// 「Track 01」這種名稱什麼都證明不了
    vague: bool,
}

impl Track {
    /// 不含數字的歌名：「第1話」和「第2話」相同。
    pub fn bare(&self) -> String {
        self.key.chars().filter(|c| !c.is_numeric()).collect()
    }
}

pub(crate) struct Album {
    pub id: i64,
    pub title: String,
    pub core: String,
    marked: bool,
    /// 數位發行的單曲
    single: bool,
    volumes: BTreeSet<String>,
    pub who: BTreeSet<i64>,
    pub text: String,
    added: f64,
    pub n: i64,
    pub quality: i64,
    /// 有放不出來的歌（版權鎖、要密碼）
    locked: bool,
    pub tracks: Vec<Track>,
    grp: Option<String>,
    main: Option<f64>,
    /// 名稱拿掉第幾片之後；同一套的都相同
    pub stem: String,
    /// 使用者合併、拆開、選過版本，合成一張，或在整理頁忽略過的：不自動排成多片
    pub touched: bool,
    /// 使用者排成多片的哪一套
    pub boxed: Option<String>,
    pub clue: Clue,
    /// 多片套裝合起來的，每一片各有幾首
    discs: Vec<usize>,
}

impl Album {
    /// 整張的曲目，以及多片套裝裡每一片的。
    fn parts(&self) -> Vec<&[Track]> {
        let (mut out, mut rest) = (vec![&self.tracks[..]], &self.tracks[..]);
        for n in &self.discs {
            let (disc, more) = rest.split_at(*n);
            out.push(disc);
            rest = more;
        }
        out
    }
}

/// 「Track 01」這種等於沒有名稱的；`key` 是 `letters` 之後的。
pub(crate) fn vague(key: &str) -> bool {
    static VAGUE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:track|トラック|曲|audio|title|無題|untitled|music|m)?\d*$").expect("內建的規則"));
    VAGUE.is_match(key)
}

/// 「副歌 (Instrumental)」「副歌 -off vocal ver.-」是同一種；前面的「01. 」和曲號相同時不算名稱。
fn track(title: &str, no: i64, dur: f64) -> Track {
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\d{1,3})(?:\.\s*|\s*[-_)]\s*)(\S.*)$").expect("內建的規則"));
    static BACKING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)[\s(\[\-~〜～]+(?:original |オリジナル[・ ]?)?(?:instrumental|inst\.?|off[- ]?vocal|karaoke|カラオケ)(?: ?(?:ver(?:sion|\.)?|mix|バージョン))?[\s)\]\-~〜～]*$").expect("內建的規則"));
    static FEAT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)[\s(\[]+(?:feat(?:uring|\.)|ft\.)\s*([^()\[\]]+)[)\]]?").expect("內建的規則"));
    let mut t = plain(title).0;
    if let Some(c) = NUMBER.captures(&t).filter(|c| c[1].parse() == Ok(no)) {
        t = c[2].to_string();
    }
    let backing = BACKING.find(&t).map(|m| m.start()).filter(|n| *n > 0);
    if let Some(n) = backing {
        t.truncate(n);
    }
    let feat = FEAT.captures(&t).map(|c| letters(&c[1])).unwrap_or_default();
    let mut key = letters(&FEAT.replace(&t, ""));
    let vague = vague(&key);
    if backing.is_some() {
        key.push_str("|inst");
    }
    Track { vague, key, feat, dur }
}

/// 名稱前後寫的專輯演出者：「海へ / 甲」「甲 - 海へ」。
fn without_artist(title: &str, artist: &str) -> String {
    let who = letters(artist);
    let cut = |s: &str, x: &str| (!who.is_empty() && !s.trim().is_empty() && letters(x) == who).then(|| s.trim().to_string());
    [" / ", " - "].iter().find_map(|sep| title.rsplit_once(sep).and_then(|(a, b)| cut(a, b)).or_else(|| title.split_once(sep).and_then(|(a, b)| cut(b, a)))).unwrap_or_else(|| title.into())
}

fn pair(a: &Track, b: &Track) -> bool {
    let off = (a.dur - b.dur).abs();
    a.key == b.key && (a.feat == b.feat || a.feat.is_empty() || b.feat.is_empty()) && a.dur > 0.0 && b.dur > 0.0 && off <= if a.vague { 1.0 } else { (a.dur.max(b.dur) * 0.02).max(3.0) }
}

/// 有把握是同一張專輯的不同版本。
pub(crate) fn alike(a: &Album, b: &Album) -> bool {
    kin(a, b) && like(a, b, &a.tracks, &b.tracks)
}

/// 名稱、演出者與集數對得上。
fn kin(a: &Album, b: &Album) -> bool {
    if a.core.is_empty() || a.core != b.core || a.who != b.who || (a.who.is_empty() && a.text != b.text) {
        return false;
    }
    a.volumes.is_empty() || b.volumes.is_empty() || a.volumes == b.volumes
}

/// 曲目與曲長對得上。
fn like(a: &Album, b: &Album, x: &[Track], y: &[Track]) -> bool {
    let (small, large) = if x.len() <= y.len() { (x, y) } else { (y, x) };
    if small.is_empty() {
        return false;
    }
    let mut used = vec![false; large.len()];
    let mut lost = Vec::new();
    let mut heard = 0.0;
    for t in small {
        match large.iter().enumerate().position(|(i, x)| !used[i] && pair(t, x)) {
            Some(i) => { used[i] = true; heard += t.dur }
            None => lost.push(t),
        }
    }
    let hits = small.len() - lost.len();
    let (s, l) = (small.len(), large.len());
    if small.iter().any(|t| t.vague) {
        return hits == s && s == l && s > 1 && pair(&small[0], &large[0]);
    }
    // 曲目完全相同，只是順序不同
    if hits == s && s == l && s > 2 {
        return true;
    }
    // 主打歌（第一首）不同就不是同一張
    if !pair(&small[0], &large[0]) {
        return false;
    }
    // 「第1話」和「第2話」：對不上的只差在數字，是不同集
    if lost.iter().any(|t| large.iter().zip(&used).any(|(x, u)| !u && t.key != x.key && t.key.contains(char::is_numeric) && x.key.contains(char::is_numeric) && t.bare() == x.bare())) {
        return false;
    }
    // 只有主打歌的數位單曲
    if s == 1 && l <= 4 && (a.single || b.single) {
        return true;
    }
    // 對上的只是片頭片尾時不算
    if heard * 2.0 < small.iter().map(|t| t.dur).sum::<f64>() {
        return false;
    }
    // 小的那張整張都在大的裡面
    let inside = hits == s && (s * 2 >= l || s >= 6 && s * 3 >= l);
    // 單曲的各種盤常常只有副歌曲不同；名稱有寫是哪種盤時可以放寬
    let most = hits >= 2 && s * 2 >= l && if a.marked || b.marked { hits * 2 >= s } else { hits * 3 >= s * 2 };
    inside || most
}

static CODE_ONLY: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!("^(?:{CATALOG}|{DIGITAL})$")).expect("內建的規則"));

fn load(db: &Connection) -> rusqlite::Result<Vec<Album>> {
    let mut all: BTreeMap<i64, Album> = BTreeMap::new();
    let mut q = db.prepare("SELECT a.id,a.title,COALESCE(a.artist,''),COALESCE(a.folder,''),COALESCE(a.added,0),a.n,e.grp,e.main,e.key IS NOT NULL OR COALESCE(b.box LIKE '-%',0),b.box,a.year FROM albums a LEFT JOIN lb_edition e ON e.key=a.key LEFT JOIN lb_box b ON b.key=a.key WHERE a.n>0")?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let (title, folder): (String, String) = (r.get(1)?, r.get(3)?);
        let (core, marks) = plain(&title);
        let (bare, core, single) = (core.len(), without_artist(&core, &r.get::<_, String>(2)?), marks.iter().any(|m| m == "Single"));
        let name = folder.rsplit(std::path::MAIN_SEPARATOR).next().unwrap_or_default();
        // 名稱本身就有集數時，看名稱；沒有才看資料夾
        let volumes = Some(volumes(&title)).filter(|v| !v.is_empty()).unwrap_or_else(|| volumes(name));
        let key = letters(&core);
        let stem = if marks.is_empty() && core.len() == bare && discs::clean(&title) { key.clone() } else { discs::name(&title) };
        all.insert(r.get(0)?, Album { id: r.get(0)?, core: key, marked: marks.iter().any(|m| !CODE_ONLY.is_match(m)), single, volumes, who: BTreeSet::new(), text: norm(&r.get::<_, String>(2)?),
            added: r.get(4)?, n: r.get(5)?, quality: 0, locked: false, tracks: Vec::new(), grp: r.get(6)?, main: r.get(7)?, stem, title, touched: r.get(8)?, boxed: r.get(9)?, clue: Clue::new(folder, r.get(10)?), discs: Vec::new() });
    }
    let (mut same, mut set): (HashMap<&str, usize>, HashMap<&str, usize>) = Default::default();
    all.values().for_each(|a| { *same.entry(&a.core).or_default() += 1; *set.entry(&a.stem).or_default() += 1; });
    // 名稱獨一無二又沒有合併過的，不必讀曲目
    let near: HashSet<i64> = all.values().filter(|a| !a.stem.is_empty() && set[a.stem.as_str()] > 1 || a.boxed.is_some()).map(|a| a.id).collect();
    let want: HashSet<i64> = all.values().filter(|a| near.contains(&a.id) || same[a.core.as_str()] > 1 || a.grp.as_ref().is_some_and(|g| !g.is_empty())).map(|a| a.id).collect();
    crate::index::put_ids(db, "i_album", want.into_iter())?;
    let mut q = db.prepare("SELECT album_id,person_id FROM album_artists WHERE album_id IN (SELECT id FROM i_album)")?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        if let Some(a) = all.get_mut(&r.get(0)?) {
            a.who.insert(r.get(1)?);
        }
    }
    let mut q = db.prepare(&format!("SELECT album_id,title,COALESCE(dur,0),ext,COALESCE(bits,0),COALESCE(rate,0),COALESCE(no,0),COALESCE(disc,1),{} FROM tracks t WHERE album_id IN (SELECT id FROM i_album) ORDER BY disc,no,title,id", crate::tags::BARRED))?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let Some(a) = all.get_mut(&r.get(0)?) else { continue };
        let (ext, bits, rate): (String, i64, i64) = (r.get(3)?, r.get(4)?, r.get(5)?);
        // 和首頁的音質分級相同：DSD、高解析、無損、有損
        a.quality = a.quality.max(if ext == "dsf" || ext == "dff" || ext == "iso" { 3 } else if bits > 16 || bits > 0 && rate > 48000 { 2 } else { (bits > 0) as i64 });
        a.locked |= r.get::<_, Option<bool>>(8)? == Some(true);
        a.tracks.push(track(&r.get::<_, String>(1)?, r.get(6)?, r.get(2)?));
        *a.clue.songs.entry(r.get(7)?).or_default() += 1;
        a.clue.form = (ext, rate, bits);
    }
    // 整理頁（`tidy.rs`）合成一張的、按過忽略的，也是使用者決定的
    let mut done: Vec<i64> = db.prepare("SELECT DISTINCT t.album_id FROM lb_edit e JOIN files f ON f.path=e.key JOIN tracks t ON t.id=f.id WHERE e.kind='track' AND e.field='into'")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    let skip: Vec<String> = db.prepare("SELECT key FROM lb_skip WHERE kind='split'")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    let mut q = db.prepare("SELECT id FROM albums WHERE key=?")?;
    for key in skip.iter().flat_map(|k| k.split('\n')) {
        done.extend(q.query_row([key], |r| r.get::<_, i64>(0)).optional()?);
    }
    // 第幾片的線索只看第一首的 tag
    let mut q = db.prepare("SELECT t.album_id,f.tags FROM i_album i JOIN tracks t ON t.id=(SELECT MIN(id) FROM tracks WHERE album_id=i.id) JOIN files f ON f.id=t.id")?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        if let Some(a) = all.get_mut(&r.get(0)?).filter(|a| near.contains(&a.id)) {
            a.clue.read(&r.get::<_, Option<String>>(1)?.unwrap_or_default());
            if a.clue.few() {
                a.clue.blank = discs::blank(db, a.id)?;
            }
        }
    }
    // 會自己加進使用者合併的那一組的，也照舊
    let own: Vec<&Album> = all.values().filter(|a| a.grp.as_ref().is_some_and(|g| !g.is_empty())).collect();
    done.extend(all.values().filter(|a| near.contains(&a.id) && own.iter().any(|x| alike(x, a))).map(|a| a.id));
    done.iter().for_each(|id| if let Some(a) = all.get_mut(id) { a.touched = true });
    Ok(all.into_values().filter(|a| !a.tracks.is_empty()).collect())
}

/// 多片套裝合成一張來比，編號是第一片的。
fn units(all: Vec<Album>, sets: &[Set]) -> Vec<Album> {
    let mut all: Vec<Option<Album>> = all.into_iter().map(Some).collect();
    let mut out = Vec::new();
    for s in sets {
        let by = s.artist.and_then(|i| all[i].as_ref()).map(|a| (a.who.clone(), a.text.clone()));
        let mut discs = s.list.iter().filter_map(|x| all[x.0].take());
        let Some(mut a) = discs.next() else { continue };
        a.discs.push(a.tracks.len());
        for b in discs {
            a.discs.push(b.tracks.len());
            a.tracks.extend(b.tracks);
            (a.n, a.quality, a.locked, a.marked, a.main) = (a.n + b.n, a.quality.max(b.quality), a.locked || b.locked, a.marked || b.marked, if a.main > b.main { a.main } else { b.main });
        }
        (a.who, a.text) = by.unwrap_or_else(|| (BTreeSet::new(), norm("Various Artists")));
        a.core = letters(&without_artist(&plain(&s.title).0, &a.text));
        a.volumes = Some(volumes(&s.title)).filter(|v| !v.is_empty()).unwrap_or_else(|| volumes(&discs::unmarked(a.clue.folder())));
        out.push(a);
    }
    out.extend(all.into_iter().flatten());
    out.sort_by_key(|a| a.id);
    out
}

/// 多片套裝和別的比時，和其中一片對得上就是它的版本，但是其中一張要有另一張全部的歌：歸在一起之後，才不會有歌只在別的分頁裡。
fn fits(a: &Album, b: &Album) -> bool {
    if a.discs.is_empty() && b.discs.is_empty() {
        return alike(a, b);
    }
    let inside = |s: &Album, l: &Album| {
        let mut used = vec![false; l.tracks.len()];
        s.tracks.iter().all(|t| l.tracks.iter().enumerate().position(|(i, x)| !used[i] && pair(t, x)).map(|i| used[i] = true).is_some())
    };
    kin(a, b) && a.parts().iter().any(|x| b.parts().iter().any(|y| like(a, b, x, y))) && (inside(a, b) || inside(b, a))
}

/// 分組。先放使用者合併的，其他的要和組裡每一張都對得上才加入；多片套裝不會自己加進使用者合併的。
fn cluster(all: Vec<Album>) -> Vec<Vec<Album>> {
    let (mut forced, mut auto): (BTreeMap<String, Vec<Album>>, BTreeMap<String, Vec<Album>>) = Default::default();
    let mut loose = Vec::new();
    for a in all {
        match a.grp.as_deref() {
            Some("") => {}
            Some(g) => forced.entry(g.into()).or_default().push(a),
            None => loose.push(a),
        }
    }
    let mut forced: Vec<Vec<Album>> = forced.into_values().collect();
    for a in loose {
        match forced.iter_mut().find(|g| a.discs.is_empty() && g.iter().any(|x| fits(x, &a))) {
            Some(g) => g.push(a),
            None => auto.entry(a.core.clone()).or_default().push(a),
        }
    }
    for list in auto.into_values() {
        let mut groups: Vec<Vec<Album>> = Vec::new();
        for a in list {
            match groups.iter_mut().find(|g| g.iter().all(|x| fits(x, &a))) {
                Some(g) => g.push(a),
                None => groups.push(vec![a]),
            }
        }
        forced.extend(groups);
    }
    forced.retain(|g| g.len() > 1);
    forced
}

/// 內容完全一樣的專輯：曲數相同，每一首的名稱與長度都對得上。使用者說過不是同一張的不算。
pub fn twins(db: &Connection) -> Result<Vec<Vec<i64>>> {
    let mut by: BTreeMap<String, Vec<Vec<Album>>> = BTreeMap::new();
    let all = load(db).map_err(err)?;
    let sets = discs::find(&all);
    for a in units(all, &sets).into_iter().filter(|a| a.grp.as_deref() != Some("")) {
        let groups = by.entry(a.core.clone()).or_default();
        let same = |x: &Album| x.tracks.len() == a.tracks.len() && alike(x, &a) && x.tracks.iter().zip(&a.tracks).all(|(p, q)| pair(p, q));
        match groups.iter_mut().find(|g| same(&g[0])) {
            Some(g) => g.push(a),
            None => groups.push(vec![a]),
        }
    }
    Ok(by.into_values().flatten().filter(|g| g.len() > 1).map(|g| g.iter().map(|a| a.id).collect()).collect())
}

/// 使用者選的；沒選就取每一首都放得出來、音質最好、曲數最多、最早加入的，再來是一般盤。有多片套裝時要內容完整，先看曲數。
fn main_of(g: &[Album]) -> i64 {
    let f = |x: f64| Reverse((x * 1000.0) as i64);
    let sets = g.iter().any(|a| !a.discs.is_empty());
    g.iter().max_by_key(|a| (a.main.map(|m| (m * 1000.0) as i64), !a.locked, if sets { a.n } else { 0 }, a.quality, a.n, f(a.added), !a.marked, Reverse(a.id))).map_or(0, |a| a.id)
}

/// 重新歸類。
pub fn group(db: &mut Connection) -> Result<()> {
    let tx = db.transaction().map_err(err)?;
    regroup(&tx)?;
    tx.commit().map_err(err)
}

/// 重新歸類，先看多片套裝，再看版本；和原本相同就不寫。
/// 要和改動的索引放在同一個交易裡：中間關掉的話，歸類指到的那一張可能已經沒有歌，整組都看不到。
pub(crate) fn regroup(db: &Connection) -> Result<()> {
    type Disc = (i64, i64, i64, Option<i64>, String, Option<i64>);
    let all = load(db).map_err(err)?;
    let sets = discs::find(&all);
    let mut parts: Vec<Disc> = sets.iter().flat_map(|s| s.list.iter().enumerate().map(|(i, x)| (all[x.0].id, all[s.list[0].0].id, i as i64, x.1, s.title.clone(), s.artist.map(|i| all[i].id)))).collect();
    parts.sort_unstable();
    let mut new: BTreeMap<i64, i64> = BTreeMap::new();
    for g in cluster(units(all, &sets)) {
        let main = main_of(&g);
        new.extend(g.iter().map(|a| (a.id, main)));
    }
    let old: BTreeMap<i64, i64> = db.prepare("SELECT album_id,main FROM lb_same").map_err(err)?.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
    let was: Vec<Disc> = db.prepare("SELECT album_id,main,pos,no,title,artist FROM lb_disc ORDER BY album_id").map_err(err)?.query_map([], |r| r.try_into()).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
    if old == new && was == parts {
        return Ok(());
    }
    db.execute_batch("DELETE FROM lb_same; DELETE FROM lb_disc;").map_err(err)?;
    for (id, main) in new {
        db.execute("INSERT INTO lb_same VALUES(?,?)", [id, main]).map_err(err)?;
    }
    for d in parts {
        db.execute("INSERT INTO lb_disc(album_id,main,pos,no,title,artist) VALUES(?,?,?,?,?,?)", d).map_err(err)?;
    }
    Ok(())
}

// ---------- 查詢與修改 ----------

/// 不是主要版本的專輯 → 主要版本。清單只顯示主要版本。
pub fn hidden(db: &Connection) -> Result<HashMap<i64, i64>> {
    let mut q = db.prepare_cached("SELECT album_id,main FROM lb_same WHERE album_id<>main").map_err(err)?;
    let r = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(err)?.collect::<rusqlite::Result<_>>();
    r.map_err(err)
}

pub fn map(db: &Connection) -> Result<Value> {
    Ok(Value::Object(hidden(db)?.into_iter().map(|(a, m)| (a.to_string(), json!(m))).collect::<Map<_, _>>()))
}

/// 這張專輯的各個版本，主要的在前；多片套裝算一個，寫的是第一片。
pub(crate) fn members(db: &Connection, id: i64) -> Result<Vec<i64>> {
    let id = discs::whole(db, id)?[0];
    let mut list = lib::ids(db, "SELECT album_id FROM lb_same WHERE main=(SELECT main FROM lb_same WHERE album_id=?) ORDER BY album_id<>main,album_id", vec![id.into()])?;
    if list.is_empty() {
        list.push(id);
    }
    Ok(list)
}

/// 這張專輯的全部版本，主要的在前；只有一個版本時也列出自己。多片套裝另外有每一片的名字。
pub fn view(db: &Connection, id: i64) -> Result<Option<Value>> {
    let whole = discs::whole(db, id)?;
    let list = members(db, id)?;
    let (mut out, mut first) = (Vec::new(), None);
    for (i, a) in list.iter().enumerate() {
        let ids = discs::whole(db, *a)?;
        let Some(mut x) = lib::head(db, &ids)? else { continue };
        let sound = lib::rows(db, "SELECT MAX(rate) rate,MAX(bits) bits,(SELECT ext FROM tracks WHERE album_id IN (SELECT value FROM json_each(?1)) GROUP BY ext ORDER BY COUNT(*) DESC LIMIT 1) ext
            FROM tracks WHERE album_id IN (SELECT value FROM json_each(?1))", vec![json!(ids).to_string().into()])?.pop();
        if let (Some(m), Some(Value::Object(s))) = (x.as_object_mut(), sound) {
            m.extend(s);
        }
        let folder = x["folder"].take();
        let name = folder.as_str().unwrap_or_default().rsplit(std::path::MAIN_SEPARATOR).next().unwrap_or_default();
        let title = x["title"].as_str().unwrap_or_default().to_string();
        let marks = [title.as_str(), name].into_iter().map(|t| plain(t).1).find(|m| !m.is_empty()).unwrap_or_default();
        x["label"] = json!(marks.join(" "));
        x["main"] = json!(i == 0);
        // 名稱和主要版本一樣的，畫面用這些來分
        if list.len() > 1 {
            let (extra, no, code) = if ids.len() > 1 { (None, None, None) } else { discs::hint(db, *a, name, &title)? };
            let stem = discs::name(&title);
            (x["same"], x["extra"], x["no"], x["code"]) = (json!(*first.get_or_insert_with(|| stem.clone()) == stem), json!(extra), json!(no), json!(code));
        }
        x.as_object_mut().map(|m| m.remove("folder"));
        out.push(x);
    }
    let own: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM albums a WHERE a.id=?1 AND (EXISTS(SELECT 1 FROM lb_edition e WHERE e.key=a.key AND e.grp IS NOT NULL) OR EXISTS(SELECT 1 FROM lb_box b WHERE b.key=a.key)))", [whole[0]], |r| r.get(0)).map_err(err)?;
    let (discs, parts) = discs::names(db, &whole)?;
    Ok((!out.is_empty()).then_some(json!({"list": out, "by": if own { "user" } else { "auto" }, "box": whole.len() > 1, "discs": discs, "parts": parts})))
}

/// 一張專輯在 `lb_edition` 與 `lb_box` 裡的樣子。
type Choice = (i64, Option<(Option<String>, Option<f64>)>, Option<String>);

/// 一次修改的前後，用來復原。
pub struct Back {
    before: Vec<Choice>,
    after: Vec<Choice>,
}

fn choices(db: &Connection, ids: impl Iterator<Item = i64>) -> Result<Vec<Choice>> {
    let mut q = db.prepare_cached("SELECT a.id,e.key IS NOT NULL,e.grp,e.main,b.box FROM albums a LEFT JOIN lb_edition e ON e.key=a.key LEFT JOIN lb_box b ON b.key=a.key WHERE a.id=? AND a.n>0").map_err(err)?;
    ids.filter_map(|id| q.query_row([id], |r| Ok((r.get(0)?, r.get::<_, bool>(1)?.then_some((r.get(2)?, r.get(3)?)), r.get(4)?))).optional().map_err(err).transpose()).collect()
}

/// `do`：merge 合成一組、split 各自獨立、main 選為主要版本、auto 回到自動；
/// box 排成多片（這一組版本是同一套）、tabs 改成版本、apart 拆回各片。
pub fn change(db: &mut Connection, what: &str, ids: &[i64]) -> Result<Back> {
    if ids.is_empty() || ids.len() > 500 {
        return Err("沒有選專輯".into());
    }
    let mut units = Vec::new();
    for id in ids {
        for u in if matches!(what, "split" | "tabs" | "apart") { vec![discs::whole(db, *id)?[0]] } else { members(db, *id)? } {
            if !units.contains(&u) {
                units.push(u);
            }
        }
    }
    if what == "auto" {
        // 一起拆開的，也一起回到自動
        units.extend(held_by(db, &units)?);
        units.extend(lib::ids(db, "SELECT a.id FROM lb_box b JOIN albums a ON a.key=b.key WHERE a.n>0 AND b.box IN (SELECT b.box FROM albums a JOIN lb_box b ON b.key=a.key WHERE a.id IN (SELECT value FROM json_each(?)))", vec![json!(units).to_string().into()])?);
    }
    let mut all = discs::every(db, &units)?;
    let count = all.len();
    let many = if what == "merge" { units.len() } else { all.len() } > 1;
    // 只拆開其中一個版本時，留下來的那一套也要記下來：有一片的版本是決定過的，就不自動排了（`discs::keep_pairs`）
    let mut left = Vec::new();
    if matches!(what, "split" | "apart") {
        for id in ids {
            for u in members(db, *id)?.into_iter().filter(|u| !units.contains(u)) {
                left.extend(Some(discs::whole(db, u)?).filter(|l| l.len() > 1 && !left.contains(l)));
            }
        }
        all.extend(left.iter().flatten());
    }
    let now = lib::now();
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(err)?;
    let mut keys: Vec<(i64, String)> = Vec::new();
    for id in &all {
        keys.push((*id, tx.query_row("SELECT key FROM albums WHERE id=? AND n>0", [id], |r| r.get(0)).optional().map_err(err)?.ok_or("找不到這張專輯")?));
    }
    let before = choices(&tx, all.iter().copied())?;
    release(&tx, &all)?;
    let set = |key: &str, grp: Option<&str>| tx.execute("INSERT INTO lb_edition(key,grp) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET grp=excluded.grp", params![key, grp]).map(drop).map_err(err);
    let put = |ids: &[i64], off: &str| keys.iter().filter(|x| ids.contains(&x.0)).try_for_each(|(_, k)| tx.execute("INSERT OR REPLACE INTO lb_box VALUES(?,?)", params![k, format!("{off}{now:.3}-{}", ids[0])]).map(drop)).map_err(err);
    let clear = || keys.iter().try_for_each(|(_, k)| tx.execute("DELETE FROM lb_box WHERE key=?", [k]).map(drop)).map_err(err);
    // 決定過版本的不再自動排；本來就是一套的要記下來，才不會因此散掉
    if matches!(what, "merge" | "split" | "main") {
        for u in &units {
            let own = discs::whole(&tx, *u)?;
            if own.len() > 1 {
                put(&own, "")?;
            }
        }
    }
    left.iter().try_for_each(|l| put(l, ""))?;
    match what {
        "merge" if many => {
            let name = format!("{now:.3}-{}", keys[0].0);
            for (_, k) in &keys {
                set(k, Some(&name))?;
            }
        }
        "split" => {
            for (_, k) in &keys[..count] {
                set(k, Some(""))?;
                tx.execute("UPDATE lb_edition SET main=NULL WHERE key=?", [k]).map_err(err)?;
            }
        }
        "apart" if many => {
            put(&all[..count], "-")?;
            for (_, k) in &keys[..count] {
                tx.execute("UPDATE lb_edition SET grp='',main=NULL WHERE key=? AND grp<>''", [k]).map_err(err)?;
            }
        }
        "main" => {
            let first = discs::whole(&tx, ids[0])?[0];
            for (id, k) in &keys {
                let on = (*id == first).then_some(now);
                tx.execute("INSERT INTO lb_edition(key,main) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET main=excluded.main", params![k, on]).map_err(err)?;
            }
        }
        "auto" => {
            for (_, k) in &keys {
                tx.execute("DELETE FROM lb_edition WHERE key=?", [k]).map_err(err)?;
            }
            clear()?;
        }
        "box" if many => put(&all, "")?,
        "tabs" if many => {
            clear()?;
            // 本來就合在同一組的照舊
            let grp = before[0].1.as_ref().and_then(|e| e.0.clone()).filter(|g| !g.is_empty());
            if grp.is_none() || before.iter().any(|b| b.1.as_ref().and_then(|e| e.0.as_ref()) != grp.as_ref()) {
                let name = format!("{now:.3}-{}", keys[0].0);
                for (_, k) in &keys {
                    set(k, Some(&name))?;
                }
            }
        }
        _ => return Err("要選兩張以上的專輯".into()),
    }
    let mut before = before;
    if what == "split" {
        hold(&tx, &units, &mut all, &mut before)?;
    }
    let after = choices(&tx, all.iter().copied())?;
    regroup(&tx)?;
    tx.commit().map_err(err)?;
    Ok(Back { before, after })
}

/// 拆開一個版本時，為了不讓別張跟著換組而定下來的：專輯的鍵 → 拆開的那一張的鍵。放在 `kv`，舊版不看它。
const HELD: &str = "lb_held";

fn held(db: &Connection) -> Map<String, Value> {
    lib::kv_get(db, HELD).and_then(|v| v.as_object().cloned()).unwrap_or_default()
}

/// 當初拆開 `units` 時定下來的那幾張：回到自動時要一起放開，才會回到原本的樣子。
fn held_by(db: &Connection, units: &[i64]) -> Result<Vec<i64>> {
    let keys: HashSet<String> = choices_keys(db, units)?.into_values().collect();
    let with: Vec<String> = held(db).into_iter().filter(|(_, v)| v.as_str().is_some_and(|v| keys.contains(v))).map(|x| x.0).collect();
    lib::ids(db, "SELECT id FROM albums WHERE n>0 AND key IN (SELECT value FROM json_each(?)) ORDER BY id", vec![json!(with).to_string().into()])
}

fn choices_keys(db: &Connection, ids: &[i64]) -> Result<HashMap<i64, String>> {
    let mut q = db.prepare_cached("SELECT id,key FROM albums WHERE id IN (SELECT value FROM json_each(?))").map_err(err)?;
    let r = q.query_map([json!(ids).to_string()], |r| Ok((r.get(0)?, r.get(1)?))).map_err(err)?.collect::<rusqlite::Result<_>>();
    r.map_err(err)
}

/// 每一組版本，照主要版本分；單獨的不在裡面。
fn together(db: &Connection) -> Result<HashMap<i64, BTreeSet<i64>>> {
    let mut all: HashMap<i64, BTreeSet<i64>> = HashMap::new();
    let mut q = db.prepare_cached("SELECT main,album_id FROM lb_same").map_err(err)?;
    for r in q.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(err)? {
        let (main, id) = r.map_err(err)?;
        all.entry(main).or_default().insert(id);
    }
    Ok(all.into_values().flat_map(|g| g.clone().into_iter().map(move |id| (id, g.clone()))).collect())
}

/// 拆出 `gone` 之後，其餘的重新歸類可能換一種分法：原本和它同一組的，改跟別張在一起，就從清單上不見了。
/// 換了組的照原本的定下來，沒有換的不動。
fn hold(tx: &Connection, gone: &[i64], all: &mut Vec<i64>, before: &mut Vec<Choice>) -> Result<()> {
    let old = together(tx)?;
    let was = |id: i64| old.get(&id).map_or_else(|| BTreeSet::from([id]), |g| g.iter().copied().filter(|x| !gone.contains(x)).collect());
    let near: BTreeSet<i64> = gone.iter().flat_map(|id| was(*id)).filter(|x| !gone.contains(x)).collect();
    let sets = discs::sets(tx)?;
    let mut done: BTreeSet<i64> = gone.iter().copied().collect();
    for _ in 0..8 {
        regroup(tx)?;
        let now = together(tx)?;
        let moved: BTreeSet<i64> = now.keys().chain(old.keys()).copied().filter(|id| !done.contains(id) && now.get(id).cloned().unwrap_or_else(|| BTreeSet::from([*id])) != was(*id)).collect();
        // 先定同一組剩下的，多半這樣就夠了
        let first: BTreeSet<i64> = moved.intersection(&near).copied().collect();
        let pick = if first.is_empty() { moved } else { first };
        if pick.is_empty() {
            break;
        }
        for g in pick.iter().map(|id| was(*id)).collect::<BTreeSet<_>>() {
            let ids: Vec<i64> = g.iter().flat_map(|u| sets.get(u).cloned().unwrap_or_else(|| vec![*u])).collect();
            let fresh: Vec<i64> = ids.iter().copied().filter(|id| !all.contains(id)).collect();
            before.extend(choices(tx, fresh.iter().copied())?);
            all.extend(fresh);
            let keys = choices_keys(tx, &ids)?;
            let kept: Option<String> = tx.query_row("SELECT grp FROM lb_edition WHERE grp<>'' AND key IN (SELECT value FROM json_each(?))", [json!(keys.values().collect::<Vec<_>>()).to_string()], |r| r.get(0)).optional().map_err(err)?;
            let name = if g.len() > 1 { kept.unwrap_or_else(|| format!("{:.3}-{}", lib::now(), ids[0])) } else { String::new() };
            for u in &g {
                for id in sets.get(u).map_or(std::slice::from_ref(u), |l| l.as_slice()) {
                    tx.execute("INSERT INTO lb_edition(key,grp) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET grp=excluded.grp", params![keys[id], name]).map_err(err)?;
                    // 本來就是一套的要記下來，才不會因此散掉
                    if sets.contains_key(u) {
                        tx.execute("INSERT OR IGNORE INTO lb_box VALUES(?,?)", params![keys[id], format!("{:.3}-{u}", lib::now())]).map_err(err)?;
                    }
                }
            }
            let mut map = held(tx);
            let by = choices_keys(tx, &gone[..1])?.into_values().next().unwrap_or_default();
            map.extend(keys.into_values().map(|k| (k, json!(by))));
            lib::kv_set(tx, HELD, &Value::Object(map))?;
            done.extend(g);
        }
    }
    Ok(())
}

/// 使用者自己改過、或復原了，就不再跟著當初拆開的那一張。
fn release(db: &Connection, ids: &[i64]) -> Result<()> {
    let (mut map, keys) = (held(db), choices_keys(db, ids)?);
    let n = map.len();
    map.retain(|k, _| !keys.values().any(|x| x == k));
    if map.len() < n { lib::kv_set(db, HELD, &Value::Object(map)) } else { Ok(()) }
}

/// 復原一次修改。之後又改過就不動。
pub fn undo(db: &mut Connection, back: &Back) -> Result<()> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(err)?;
    if choices(&tx, back.after.iter().map(|x| x.0))? != back.after {
        return Err("之後又改過，沒有復原".into());
    }
    release(&tx, &back.before.iter().map(|x| x.0).collect::<Vec<_>>())?;
    for (id, edition, own) in &back.before {
        let key: String = tx.query_row("SELECT key FROM albums WHERE id=?", [id], |r| r.get(0)).map_err(err)?;
        tx.execute("DELETE FROM lb_edition WHERE key=?", [&key]).map_err(err)?;
        tx.execute("DELETE FROM lb_box WHERE key=?", [&key]).map_err(err)?;
        if let Some((grp, main)) = edition {
            tx.execute("INSERT INTO lb_edition(key,grp,main) VALUES(?,?,?)", params![key, grp, main]).map_err(err)?;
        }
        if let Some(b) = own {
            tx.execute("INSERT INTO lb_box VALUES(?,?)", params![key, b]).map_err(err)?;
        }
    }
    regroup(&tx)?;
    tx.commit().map_err(err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_edition_words_are_removed() {
        for (title, core, marked) in [
            ("アルバム(初回限定盤)", "アルバム", true), ("アルバム【初回生産限定盤A】", "アルバム", true), ("アルバム 通常盤", "アルバム", true), ("アルバム ~期間生産限定盤~", "アルバム", true),
            ("Album [Deluxe Edition]", "Album", true), ("Album (2019 Remaster)", "Album", true), ("Album - Remastered", "Album", true), ("Album [FLAC 24bit/96kHz]", "Album", true), ("Album（ハイレゾ）", "Album", true),
            ("Album (30th Anniversary Edition)", "Album", true), ("Album (CD+Blu-ray)", "Album", true), ("アルバム(Vol.2 限定盤)", "アルバム(Vol.2)", true),
            ("アルバム Vol.1", "アルバム Vol.1", false), ("作品名 ドラマCD", "作品名 ドラマCD", false), ("Album (Live)", "Album (Live)", false), ("Album (Instrumental)", "Album (Instrumental)", false),
            ("アルバム Type-A", "アルバム", true), ("Song - Single", "Song", true), ("Song - EP", "Song", true), ("[ABCD-1234] アルバム", "アルバム", true), ("アルバム (ABCD-1234~5)", "アルバム", true), ("アルバム (SACD Hybrid)", "アルバム", true),
            ("計画 (ABC-1)", "計画 (ABC-1)", false), ("My Single", "My Single", false), ("Blood Type", "Blood Type", false), ("限定盤", "限定盤", false), ("カラオケ盤", "カラオケ盤", false), ("Album II", "Album II", false), ("Special", "Special", false),
        ] {
            let (c, m) = plain(title);
            assert_eq!((c.as_str(), !m.is_empty()), (core, marked), "{title} {m:?}");
        }
    }

    #[test]
    fn volumes_are_found() {
        let v = |s: &str| volumes(s).into_iter().collect::<Vec<_>>();
        assert_eq!((v("曲集 Vol.01"), v("第2巻"), v("上巻"), v("Album")), (vec!["1".into()], vec!["2".into()], vec!["上".into()], vec![]));
    }
}
