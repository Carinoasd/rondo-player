//! 同名的有好幾部時，專輯說的是哪一部：把 AniList、Wikidata、Bangumi 查到的放在一起看。
//! 只看已經存下的，不連線也不改存著的內容；使用者自己選過的不經過這裡。
use super::judge::{self, tkey, Hint};
use super::store::Item;
use crate::db::lock;
use regex::Regex;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

/// 查到的資料是照哪一版規則存的。舊的沒有這個記號，看起來可能不對的才再問一次。
pub const RULE: i64 = 1;

/// 專輯說的不是動畫、遊戲或影視本身，是同名的舞台劇、朗讀劇這些。
fn staged(title: &str, name: &str) -> bool {
    static OTHER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)舞台|ステージ|\bstage\b|演劇|ミュージカル|\bmusical\b|歌劇|歌舞伎|スペクタクル|劇団|音楽劇|朗読|リーディング|プラネタリウム|パチスロ|パチンコ|ドラマ(?:CD|ＣＤ)|(?:^|[^ビ])小説|絵本|漫画|コミック").expect("內建的規則"));
    static SCREEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)アニメ|映画|劇場|ゲーム|anime|OVA").expect("內建的規則"));
    let rest = title.replacen(name, " ", 1);
    OTHER.is_match(&rest) && !SCREEN.is_match(&rest)
}

/// 復刻盤寫的是現在的年份，看不出是哪一部。
fn again(title: &str) -> bool {
    static AGAIN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)復刻|再発|再販|リマスター|remaster|reissue|リイシュー|アンコール|周年|anniversary|廉価|新装|animex|hqcd|shm-cd|blu-spec|アナログ|カセット|\bLP\b").expect("內建的規則"));
    AGAIN.is_match(title)
}

/// 一張專輯的名稱說了什麼。
#[derive(Clone, Copy)]
struct Title {
    staged: bool,
    again: bool,
    kind: Option<&'static str>,
    screen: Option<&'static str>,
}

impl Title {
    /// 每一頁都要看，所以看過的記著；只跟名稱有關，不會過時。
    fn read(title: &str, name: &str) -> Self {
        static SEEN: LazyLock<Mutex<HashMap<(String, String), Title>>> = LazyLock::new(Mutex::default);
        let key = (title.to_string(), name.to_string());
        if let Some(x) = lock(&SEEN).get(&key) {
            return *x;
        }
        let kind = judge::work_kind(title);
        let x = Self { staged: staged(title, name), again: again(title), kind, screen: if kind.is_some() { None } else { judge::screen_of(title) } };
        let mut seen = lock(&SEEN);
        if seen.len() > 20000 {
            seen.clear();
        }
        seen.insert(key, x);
        x
    }
}

/// 提到這部作品的專輯說了什麼。
#[derive(Clone, Debug, Default)]
pub struct Said {
    pub kind: Option<&'static str>,
    /// 復刻盤的不算
    pub years: Vec<i64>,
    /// 每一張都是舞台劇這些
    pub staged: bool,
}

impl Said {
    pub fn of(name: &str, albums: &[(&str, Option<i64>)]) -> Self {
        let mine: Vec<(Title, Option<i64>)> = albums.iter().map(|a| (Title::read(a.0, name), a.1)).filter(|a| !a.0.staged).collect();
        let mut kinds: Vec<&str> = mine.iter().filter_map(|a| a.0.kind).collect();
        kinds.dedup();
        // 只說是電影的，要每一張都這樣說才算
        let mut screens: Vec<_> = mine.iter().map(|a| a.0.screen).collect();
        screens.dedup();
        Self {
            kind: match (&kinds[..], &screens[..]) { ([one], _) => Some(*one), ([], [one]) => *one, _ => None },
            years: mine.iter().filter(|a| !a.0.again).filter_map(|a| a.1).filter(|y| *y > 1900).collect(),
            staged: !albums.is_empty() && mine.is_empty(),
        }
    }

    pub fn hint(&self) -> Hint {
        Hint { kind: self.kind, year: self.years.iter().min().copied() }
    }

    /// 專輯比作品晚幾年；有好幾張時看最近的那一張，比作品早的是負的。
    fn gap(&self, year: i64) -> Option<i64> {
        self.years.iter().map(|y| y - year).filter(|n| *n >= 0).min().or(self.years.iter().map(|y| y - year).max())
    }

    fn near(&self, x: &Value) -> bool {
        year(x).and_then(|y| self.gap(y)).is_some_and(|n| (0..=2).contains(&n))
    }
}

fn kind(x: &Value) -> &str {
    x["kind"].as_str().unwrap_or_default()
}

fn year(x: &Value) -> Option<i64> {
    x["year"].as_i64()
}

/// 是不是同一部：種類相同（Wikidata 把動畫電影也算電影），年份差不多。
pub fn same(a: &Value, b: &Value) -> bool {
    let film = |x: &Value, y: &Value| kind(x) == "film" && y["cinema"] == true;
    (kind(a) == kind(b) || film(a, b) || film(b, a)) && year(a).zip(year(b)).is_none_or(|(a, b)| (a - b).abs() <= 1)
}

/// 專輯與認出的那一部有多合。
#[derive(Clone, Copy, PartialEq, Debug)]
enum Fit {
    /// 種類、年份或製作的人對得上，就是它
    Firm,
    /// 說得通，但別部也可能
    Loose,
    /// 只有名稱相同
    Weak,
}

fn fit(said: &Said, x: &Value) -> Fit {
    let (kind, sure) = (kind(x), x["sure"] == true);
    // 專輯寫「映画」，配到的卻是電視動畫；寫連續劇的配到電影
    let odd = match said.kind {
        Some("映画") => kind == "tv" || (kind == "anime" && x["format"].as_str().is_some_and(|f| f != "MOVIE")),
        Some("tv") => kind == "film",
        Some("film") => kind == "tv",
        _ => false,
    };
    if odd {
        return Fit::Weak;
    }
    let Some(gap) = year(x).map(|y| said.gap(y)) else { return if said.years.is_empty() { Fit::Firm } else { Fit::Weak } };
    // Wikidata 常把動畫電影寫成電影
    let stated = said.kind == Some(kind) || (said.kind == Some("anime") && kind == "film") || (said.kind == Some("映画") && (kind == "film" || x["format"] == "MOVIE"));
    match gap {
        None => Fit::Firm,
        Some(0..=2) if stated || sure => Fit::Firm,
        Some(0..=2) => Fit::Loose,
        // 比作品早的多半是別部：遊戲的原聲帶，後來才做成動畫。寫明是動畫的是先出的主題曲
        Some(n) if n < 0 && said.kind == Some("anime") && kind == "anime" => Fit::Firm,
        _ if sure => Fit::Loose,
        _ => Fit::Weak,
    }
}

/// `b` 是不是 `x` 的續集：都是動畫，名稱後面多了別的字。只多了年份或「1st season」的是重製版。
fn later(key: &str, x: &Value, b: &Value) -> bool {
    let name = tkey(b["title"].as_str().unwrap_or_default());
    kind(x) == "anime" && kind(b) == "anime" && name.strip_prefix(key).is_some_and(|more| !more.is_empty() && !judge::remade(more, year(b)))
}

/// 認出的是哪一部。
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum From {
    AniList,
    Wikidata,
    Bangumi,
}

pub struct Which<'a> {
    pub one: Option<(From, &'a Value)>,
    /// 名稱以外沒有別的佐證，值得再問問 Bangumi
    pub doubt: bool,
}

/// 種類與年份。
type Made = (String, i64);

/// 三個來源存著的；沒有查過的是 None。
#[derive(Clone, Copy, Default)]
pub struct Found<'a> {
    pub anime: Option<&'a Item>,
    pub work: Option<&'a Item>,
    pub bangumi: Option<&'a Item>,
}

fn ok(x: Option<&Item>) -> Option<&Value> {
    x.filter(|x| x.state == "ok").map(|x| &x.data)
}

impl<'a> Found<'a> {
    /// 只看 AniList 與 Wikidata，都有時以 AniList 為主。
    fn first(&self) -> Option<(From, &'a Value)> {
        ok(self.anime).map(|x| (From::AniList, x)).or(ok(self.work).map(|x| (From::Wikidata, x)))
    }

    /// 給 Bangumi 的線索：確定的那一部，以及別的同名的。
    pub fn clue(&self, key: &str, said: &Said) -> (Option<Made>, Vec<Made>) {
        let of = |x: &Value| Some((kind(x).to_string(), year(x)?));
        let first = self.first().map(|x| x.1);
        let known = first.filter(|x| fit(said, x) == Fit::Firm).and_then(of);
        // Wikidata 列的都是同名的；AniList 列的只是相近
        let none = |x: Option<&'a Item>| x.filter(|x| x.state != "ok").into_iter().flat_map(|x| x.options.as_array().into_iter().flatten());
        let mut others: Vec<_> = none(self.anime).filter(|o| tkey(o["title"].as_str().unwrap_or_default()) == key).chain(none(self.work)).filter_map(of).collect();
        if known.is_none() {
            others.extend(first.and_then(of));
        }
        (known, others)
    }

    /// 三邊放在一起看，專輯說的是哪一部；分不出來就是空白。
    pub fn settle(&self, key: &str, said: &Said) -> Which<'a> {
        let done = |one, doubt| Which { one, doubt };
        if said.staged {
            return done(None, false);
        }
        let theirs = ok(self.bangumi);
        let Some((from, x)) = self.first() else { return done(theirs.map(|b| (From::Bangumi, b)), true) };
        let fit = fit(said, x);
        if fit == Fit::Firm {
            return done(Some((from, x)), false);
        }
        let (sure, gap) = (x["sure"] == true, year(x).and_then(|y| said.gap(y)));
        let new = |x: Option<&Item>| x.is_some_and(|x| x.data["rule"].as_i64() >= Some(RULE));
        // 名稱相同、年份更合的另一部
        let mut rivals: Vec<(From, &Value)> = ok(self.work).into_iter().chain(self.work.filter(|x| x.state != "ok").into_iter().flat_map(|x| x.options.as_array().into_iter().flatten())).map(|o| (From::Wikidata, o))
            .chain(self.anime.filter(|x| x.state != "ok").into_iter().flat_map(|x| x.options.as_array().into_iter().flatten()).filter(|o| tkey(o["title"].as_str().unwrap_or_default()) == key).map(|o| (From::AniList, o)))
            .filter(|o| said.near(o.1) && judge::kind_fits(said.kind, kind(o.1)) && !same(x, o.1)).collect();
        if said.kind == Some("映画") && rivals.iter().any(|o| kind(o.1) == "film") {
            rivals.retain(|o| kind(o.1) == "film");
        }
        let far = gap.is_some_and(|n| n > 2);
        let one = match (theirs, &rivals[..]) {
            // 同一批人後來又做了同名的另一部
            (_, [_, ..]) if far && (sure || theirs.is_some_and(|b| same(x, b))) => None,
            // 專輯比它還早，剛好有另一部是那時候的
            (_, [o]) if o.0 == From::Wikidata && gap.is_some_and(|n| n < 0) => Some(*o),
            (Some(b), _) if same(x, b) => Some((from, x)),
            // 寫明是動畫，對到的是「3rd season」：還是同一個系列
            (Some(b), _) if said.kind == Some("anime") && later(key, x, b) => Some((from, x)),
            // 兩部都說得通：Bangumi 那一部要有專輯上的人
            (Some(b), _) if fit == Fit::Loose => if sure { None } else if b["sure"] == true { Some((From::Bangumi, b)) } else { Some((from, x)) },
            (Some(b), _) => Some((From::Bangumi, b)),
            (None, [o]) if o.0 == From::Wikidata && fit == Fit::Weak => Some(*o),
            (None, [_, ..]) if fit == Fit::Weak => None,
            // 沒有別部可以比。舊的紀錄還沒照新規則問過，先留著
            _ if fit == Fit::Loose || !new(self.anime.or(self.work)) => Some((from, x)),
            _ if gap.is_some_and(|n| n < 0) => None,
            // 寫的是電影，認出的卻是好幾年前的電視動畫
            _ if said.kind == Some("映画") && kind(x) != "film" && x["format"] != "MOVIE" && new(self.bangumi) => None,
            _ => Some((from, x)),
        };
        done(one, fit == Fit::Weak)
    }

    /// 以前照舊規則存的，現在看起來可能不對：再問一次。`kind` 是哪一種紀錄。
    pub fn outdated(&self, kind: &str, said: &Said) -> bool {
        let old = |x: Option<&Item>| x.is_some_and(|x| x.by != "user" && x.tries == 0 && x.data["rule"].is_null());
        let odd = |x: Option<&Value>| x.is_some_and(|x| said.staged || fit(said, x) == Fit::Weak);
        match kind {
            "anime" => old(self.anime) && odd(ok(self.anime)),
            "work" => old(self.work) && odd(ok(self.work)),
            "bgm:work" => old(self.bangumi) && odd(self.first().map(|x| x.1)),
            _ => false,
        }
    }
}
