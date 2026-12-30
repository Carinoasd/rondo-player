//! 自製的模擬音樂庫：規模、專輯種類、人物關係仿照真實的動畫音樂庫，內容全部虛構。
//!
//! 每首歌有一個「圈子」（同一批作品、作者、歌手），只有評測知道，程式讀不到；用來判斷推薦合不合適。
use fastrand::Rng;
use rondo_core::library as lib;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::HashMap;

pub const TRACKS: usize = 50_306;
const SCENES: usize = 24;
const DAY: f64 = 86400.0;

pub struct Song {
    pub title: String,
    pub artist: String,
    pub album: usize,
    /// 圈子
    pub scene: usize,
    /// 同一首歌的不同版本、收錄在不同專輯，編號相同
    pub song: usize,
    pub kind: Kind,
    pub plays: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Vocal,
    Score,
    Off,
    Drama,
}

pub struct World {
    pub db: Connection,
    /// 位置加一就是曲目編號
    pub songs: Vec<Song>,
    pub albums: Vec<(String, String)>,
    pub singers: Vec<String>,
    /// 使用者喜歡每個圈子的程度，總和為一
    pub taste: Vec<f64>,
    pub now: f64,
    _dir: tempfile::TempDir,
}

pub fn list(v: &Value, k: &str) -> Vec<String> {
    v[k].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(str::to_string)).collect()
}

/// 越前面的越常被選到。
fn zipf(r: &mut Rng, n: usize, s: f64) -> usize {
    ((n as f64).powf(r.f64().powf(s)) - 1.0) as usize % n
}

struct Maker {
    r: Rng,
    v: HashMap<&'static str, Vec<String>>,
    n: usize,
    out: Vec<(Value, f64)>,
    songs: Vec<Song>,
    albums: Vec<(String, String)>,
    songno: usize,
}

struct Made {
    title: String,
    credits: Value,
    song: usize,
    scene: usize,
}

impl Maker {
    fn any(&mut self, k: &'static str) -> String {
        let l = &self.v[k];
        l[self.r.usize(..l.len())].clone()
    }

    fn name(&mut self) -> String {
        match self.r.usize(..100) {
            0..=5 => self.any("latin") + ["", " ", "2", "-", "x"][self.r.usize(..5)] + &self.any("latin")[..1],
            6..=9 => self.any("given"),
            _ => self.any("family") + if self.r.bool() { "" } else { " " } + &self.any("given"),
        }
    }

    fn title(&mut self) -> String {
        let (a, b, c) = (self.any("words"), self.any("words"), self.any("words"));
        match self.r.usize(..14) {
            0 => a,
            1..=3 => format!("{a}の{b}"),
            4 => format!("{a}と{b}"),
            5 => format!("{a}〜{b}〜"),
            6 => format!("{a}、{b}。"),
            7 => format!("{a} {b}"),
            8 => format!("{a}・{b}"),
            9 => format!("{a}が{b}になる前に"),
            10 => format!("{a}の{b}と{c}"),
            11 => format!("{a}{b}"),
            12 => format!("{a}☆{b}!"),
            _ => format!("{a}に{b}を"),
        }
    }

    fn album(&mut self, title: String, artist: &str) -> usize {
        self.albums.push((title, artist.into()));
        self.albums.len() - 1
    }

    #[allow(clippy::too_many_arguments)]
    fn put(&mut self, album: usize, no: usize, m: &Made, title: String, artists: &[String], dur: f64, year: usize, kind: Kind, genre: &str) {
        if self.songs.len() >= self.n {
            return;
        }
        let (name, who) = self.albums[album].clone();
        let mut t = json!({"ok": true, "title": title, "artist": artists, "album": name, "albumartist": [who], "track": no, "disc": 1, "year": year, "dur": dur, "rate": 44100, "bits": 16, "genre": genre});
        if self.r.usize(..100) >= 9 { // 有些檔案沒有寫製作人員
            t.as_object_mut().unwrap().extend(m.credits.as_object().unwrap().clone());
        }
        let added = 1.6e9 + album as f64 * 5000.0;
        self.out.push((t, added));
        self.songs.push(Song { title, artist: artists.join(", "), album, scene: m.scene, song: m.song, kind, plays: 0 });
    }
}

struct Work {
    name: String,
    scene: usize,
    chars: Vec<(String, usize)>,
    bgm: usize,
}

/// `vocab`：用詞與特別放進去的歌。`n`：總曲數。
pub fn make(vocab: &Value, seed: u64, n: usize) -> World {
    let keys = ["family", "given", "latin", "units", "chars", "words", "works"];
    let plant = vocab["plant"].as_array().cloned().unwrap_or_default();
    let mut m = Maker { r: Rng::with_seed(seed), v: keys.iter().map(|k| (*k, list(vocab, k))).collect(), n: n - plant.len(), out: Vec::new(), songs: Vec::new(), albums: Vec::new(), songno: 0 };
    let scale = (n as f64 / TRACKS as f64).sqrt().max(0.1);
    let of = |x: f64| ((x * scale) as usize).max(SCENES * 2);
    // 歌手與作者各有主要的圈子，少數人跨圈
    let mut seen = std::collections::HashSet::new();
    let mut names = |m: &mut Maker, n: usize| -> Vec<(String, usize)> { (0..n).map(|i| {
        let mut s = m.name();
        for k in 0.. {
            if seen.insert(rondo_core::names::key(&s)) { break }
            s = m.name() + &if k > 20 { m.any("given") } else { String::new() };
        }
        (s, i % SCENES)
    }).collect() };
    let mut singers = names(&mut m, of(2400.0));
    let writers = names(&mut m, of(1500.0));
    for (i, u) in list(vocab, "units").into_iter().enumerate() {
        let at = (i * 7 + 3) % singers.len();
        singers[at].0 = u;
    }
    let by = |l: &[(String, usize)]| (0..SCENES).map(|s| l.iter().enumerate().filter(|x| x.1 .1 == s).map(|x| x.0).collect::<Vec<_>>()).collect::<Vec<_>>();
    let (sing, write) = (by(&singers), by(&writers));
    let who = |r: &mut Rng, l: &[Vec<usize>], s: usize| { let s = if r.usize(..100) < 14 { r.usize(..SCENES) } else { s }; l[s][zipf(r, l[s].len(), 1.0)] };
    let base = list(vocab, "works");
    let works: Vec<Work> = (0..of(700.0)).map(|i| {
        let scene = m.r.usize(..SCENES);
        let name = base.get(i).cloned().unwrap_or_else(|| {
            let (a, b, c) = (m.any("words"), m.any("words"), m.any("chars"));
            match m.r.usize(..6) { 0 => format!("{a}の{c}"), 1 => format!("{c}と{a}の{b}"), 2 => format!("{a}×{b}"), 3 => format!("{a}・{b}"), 4 => format!("{}は{a}を知らない", c), _ => format!("{b}{a}学園") }
        });
        let chars = (0..m.r.usize(4..12)).map(|_| (m.any("chars"), who(&mut m.r, &sing, scene))).collect();
        Work { name, scene, chars, bgm: who(&mut m.r, &write, scene) }
    }).collect();
    let mut hits: Vec<Vec<(Made, String, f64, usize)>> = (0..singers.len()).map(|_| Vec::new()).collect();
    const GENRE: [&str; 6] = ["Anime", "Anime", "アニメ", "J-Pop", "Game", "Soundtrack"];
    while m.songs.len() < m.n {
        let w = zipf(&mut m.r, works.len(), 0.8);
        let work = &works[w];
        let year = 1996 + (w * 7 + m.r.usize(..4)) % 29;
        let genre = GENRE[m.r.usize(..6)];
        let kind = m.r.usize(..1000);
        let made = |m: &mut Maker, scene: usize, own: Option<usize>| -> Made {
            let c = own.unwrap_or_else(|| who(&mut m.r, &write, scene));
            let l = who(&mut m.r, &write, scene);
            let a = if m.r.usize(..10) < 5 { c } else { who(&mut m.r, &write, scene) };
            m.songno += 1;
            Made { title: m.title(), credits: json!({"composer": [writers[c].0], "lyricist": [writers[l].0], "arranger": [writers[a].0]}), song: m.songno, scene }
        };
        let vocal = |m: &mut Maker| 180.0 + m.r.f64() * 130.0;
        if kind < 500 { // 主題歌單曲
            let s = who(&mut m.r, &sing, work.scene);
            let n = 2 + m.r.usize(..2);
            let songs: Vec<Made> = (0..n).map(|_| made(&mut m, work.scene, None)).collect();
            let title = match m.r.usize(..4) { 0 => format!("TVアニメ「{}」OP主題歌「{}」", work.name, songs[0].title), 1 => format!("{} / {}", songs[0].title, songs[1].title), _ => songs[0].title.clone() };
            let a = m.album(title, &singers[s].0);
            let art = [singers[s].0.clone()];
            for (i, x) in songs.iter().enumerate() {
                let d = vocal(&mut m);
                m.put(a, i + 1, x, x.title.clone(), &art, d, year, Kind::Vocal, genre);
            }
            for (i, x) in songs.iter().enumerate() {
                let d = vocal(&mut m);
                m.put(a, n + i + 1, x, format!("{} (Instrumental)", x.title), &art, d, year, Kind::Off, genre);
            }
            for x in songs {
                hits[s].push((x, singers[s].0.clone(), 240.0, year));
            }
        } else if kind < 645 { // 角色歌
            let k = m.r.usize(..work.chars.len());
            let (c, s) = work.chars[k].clone();
            let vol = m.r.usize(1..9);
            let a = m.album(format!("TVアニメ「{}」キャラクターソングCD Vol.{vol} {c}", work.name), &format!("{c} (CV. {})", singers[s].0));
            let art = [format!("{c} (CV. {})", singers[s].0)];
            for i in 0..2 {
                let x = made(&mut m, work.scene, None);
                let d = vocal(&mut m);
                m.put(a, i + 1, &x, x.title.clone(), &art, d, year, Kind::Vocal, genre);
                m.put(a, i + 3, &x, format!("{} (off vocal ver.)", x.title), &art, d, year, Kind::Off, genre);
                hits[s].push((x, art[0].clone(), d, year));
            }
        } else if kind < 770 { // 原聲帶
            let c = &writers[work.bgm].0;
            let more = ["", " Vol.2", "2"][m.r.usize(..3)];
            let a = m.album(format!("TVアニメ「{}」オリジナルサウンドトラック{more}", work.name), c);
            for i in 0..m.r.usize(20..34) {
                let mut x = made(&mut m, work.scene, Some(work.bgm));
                x.credits = json!({"composer": [c]});
                let d = 50.0 + m.r.f64() * 150.0;
                m.put(a, i + 1, &x, x.title.clone(), std::slice::from_ref(c), d, year, Kind::Score, "Soundtrack");
            }
        } else if kind < 920 { // 個人專輯
            let scene = work.scene;
            let s = who(&mut m.r, &sing, scene);
            let title = m.title();
            let a = m.album(title, &singers[s].0);
            for i in 0..m.r.usize(10..14) {
                let x = made(&mut m, scene, None);
                let mut art = vec![singers[s].0.clone()];
                if m.r.usize(..10) == 0 {
                    art.push(singers[who(&mut m.r, &sing, scene)].0.clone());
                }
                let d = vocal(&mut m);
                m.put(a, i + 1, &x, x.title.clone(), &art, d, year, Kind::Vocal, "J-Pop");
                hits[s].push((x, singers[s].0.clone(), d, year));
            }
        } else if kind < 945 { // 精選：重複收錄以前的歌
            let s = zipf(&mut m.r, singers.len(), 0.5);
            let mut old = std::mem::take(&mut hits[s]);
            if old.len() >= 8 {
                m.r.shuffle(&mut old);
                let more = ["Collection", "ALBUM", "〜歌の軌跡〜"][m.r.usize(..3)];
                let a = m.album(format!("{} BEST {more}", singers[s].0), &singers[s].0);
                for (i, (x, art, d, y)) in old.iter().take(28).enumerate() {
                    m.put(a, i + 1, x, x.title.clone(), std::slice::from_ref(art), *d, (*y + 3).min(2025), Kind::Vocal, genre);
                }
            }
            hits[s] = old;
        } else if kind < 985 { // 合輯
            let a = m.album(format!("ゲーム『{}』ボーカルコレクション", work.name), "Various Artists");
            for i in 0..m.r.usize(10..17) {
                let k = m.r.usize(..work.chars.len());
            let (c, s) = work.chars[k].clone();
                let x = made(&mut m, work.scene, None);
                let d = vocal(&mut m);
                m.put(a, i + 1, &x, x.title.clone(), &[format!("{c} (CV. {})", singers[s].0)], d, year, Kind::Vocal, "Game");
                hits[s].push((x, singers[s].0.clone(), d, year));
            }
        } else { // 廣播劇
            let a = m.album(format!("ドラマCD「{}」", work.name), "Various Artists");
            let art: Vec<String> = work.chars.iter().take(4).map(|(c, s)| format!("{c} (CV. {})", singers[*s].0)).collect();
            for i in 0..m.r.usize(4..9) {
                let mut x = made(&mut m, work.scene, None);
                x.credits = json!({});
                m.put(a, i + 1, &x, format!("ドラマ 第{}話 {}", i + 1, x.title), &art, 700.0, year, Kind::Drama, "Anime");
            }
        }
    }
    // 特別放進去的歌
    m.n = n;
    let mut fixed = Vec::new();
    for p in &plant {
        let who = list(p, "albumartist").join(", ");
        let name = p["album"].as_str().unwrap().to_string();
        let a = m.albums.iter().rposition(|x| x.0 == name && x.1 == who).unwrap_or_else(|| m.album(name, &who));
        m.songno += 1;
        let title = p["title"].as_str().unwrap().to_string();
        m.songs.push(Song { title: title.clone(), artist: list(p, "artist").join(", "), album: a, scene: a % SCENES, song: m.songno, kind: Kind::Vocal, plays: 0 });
        m.out.push((json!({"ok": true, "title": title, "artist": p["artist"], "album": m.albums[a].0, "albumartist": p["albumartist"], "composer": p["composer"], "lyricist": p["lyricist"], "arranger": p["arranger"], "year": p["year"], "track": 1, "disc": 1, "dur": 240, "genre": "Anime"}), 1.6e9));
        fixed.push((m.songs.len() - 1, p["plays"].as_u64().unwrap_or(0) as usize));
    }
    // 使用者：偏好少數圈子與其中的幾個人，兩年份的播放紀錄；有些以前常聽、最近半年沒聽
    let now = lib::now();
    let mut taste = vec![0.0; SCENES];
    for (i, w) in [0.34, 0.2, 0.13, 0.09].into_iter().enumerate() {
        taste[(seed as usize * 5 + i * 7) % SCENES] = w;
    }
    taste.iter_mut().for_each(|t| *t += 0.24 / SCENES as f64);
    let love: Vec<f64> = (0..m.albums.len()).map(|_| m.r.f64().powi(3)).collect();
    let pool: Vec<usize> = (0..m.n - plant.len()).filter(|i| m.songs[*i].kind == Kind::Vocal).collect();
    let mut plays: Vec<(usize, f64)> = Vec::new();
    let total = n / 7;
    let faded: Vec<bool> = (0..m.albums.len()).map(|_| m.r.usize(..4) == 0).collect();
    while plays.len() < total {
        let i = pool[m.r.usize(..pool.len())];
        let s = &m.songs[i];
        if m.r.f64() < taste[s.scene] * 2.5 * love[s.album] {
            for _ in 0..1 + zipf(&mut m.r, 25, 1.0) {
                let old = m.r.f64() * 730.0;
                plays.push((i, now - if faded[s.album] { 190.0 + old * 0.7 } else { old } * DAY));
            }
        }
    }
    for (i, k) in fixed {
        plays.extend((0..k).map(|j| (i, now - (3.0 + j as f64) * DAY)));
    }
    let dir = tempfile::tempdir().unwrap();
    let mut db = lib::connect(&dir.path().join("library.db")).unwrap();
    let tx = db.transaction().unwrap();
    let path = |i: usize| format!("/虛構/{:05}/{i:05}.flac", m.songs[i].album);
    for (i, (t, added)) in m.out.iter().enumerate() {
        tx.prepare_cached("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,?)").unwrap().execute(params![path(i), t.to_string(), added]).unwrap();
    }
    let mut count = vec![0; m.songs.len()];
    for (i, at) in &plays {
        count[*i] += 1;
        tx.prepare_cached("INSERT INTO plays VALUES(?,?)").unwrap().execute(params![path(*i), at]).unwrap();
    }
    for (i, c) in count.iter().enumerate().filter(|x| *x.1 >= 9) {
        tx.execute("INSERT INTO likes VALUES(?,?)", params![path(i), now - *c as f64 * DAY]).unwrap();
    }
    tx.commit().unwrap();
    lib::rebuild(&mut db, &[]).unwrap();
    count.iter().enumerate().for_each(|(i, c)| m.songs[i].plays = *c);
    World { db, songs: m.songs, albums: m.albums, singers: singers.into_iter().map(|s| s.0).collect(), taste, now, _dir: dir }
}
