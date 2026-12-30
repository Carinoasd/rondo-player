//! 首頁、專輯、人物、曲目這些整份的回答：資料沒有變就給上次的，不必重算。
use crate::db::lock;
use crate::library::{self as lib, Result};
use axum::body::Bytes;
use rusqlite::Connection;
use std::collections::HashMap;
use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};

/// 這份回答看的東西現在是什麼樣子；相同就不必重算。
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Mark(u64);

/// 最多留幾份；每份可能有一兩 MB。
const MOST: usize = 8;

/// 音樂庫本身（歌、專輯、人物、更正）只在登記過的工作裡改，不在這裡；其他會自己變的，看有沒有真的變。
/// 存佇列、音量、歌詞、響度都會寫資料庫，不能每次都整份重算。
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Part {
    Plays,
    Likes,
    /// 線上補的封面
    Art,
    /// 人物的照片
    Photo,
    /// 線上查到的排序寫法
    Sort,
}

/// 每一份看哪些；不認得的一律當作全部都看。
fn parts(key: &str) -> Option<&'static [Part]> {
    Some(match key.split(' ').next().unwrap_or_default() {
        "tracks" => &[],
        "albums" => &[Part::Plays, Part::Art],
        "people" => &[Part::Plays, Part::Photo],
        "home" => &[Part::Plays, Part::Art, Part::Photo],
        "stats" => &[Part::Plays, Part::Likes, Part::Art, Part::Photo],
        "yomi" => &[Part::Sort],
        _ => return None,
    })
}

fn look(db: &Connection, part: Part) -> rusqlite::Result<u64> {
    let mut h = DefaultHasher::new();
    let sql = match part {
        Part::Plays => "SELECT * FROM (SELECT COUNT(*),MAX(rowid),TOTAL(at) FROM plays),(SELECT COUNT(*),TOTAL(id) FROM pl_heard WHERE gone IS NULL)",
        Part::Likes => "SELECT COUNT(*),MAX(at),TOTAL(at) FROM likes",
        Part::Art => "SELECT key,cover FROM x_art",
        Part::Photo => "SELECT key,json_extract(data,'$.photo.cover') FROM x_item WHERE kind='wiki' AND state='ok'",
        Part::Sort => "SELECT COUNT(*),MAX(at),TOTAL(at),TOTAL(LENGTH(data)) FROM x_item WHERE kind='person' AND state='ok'",
    };
    let mut q = db.prepare_cached(sql)?;
    let (n, mut rows) = (q.column_count(), q.query([])?);
    while let Some(r) = rows.next()? {
        for i in 0..n {
            lib::cell(r.get_ref(i)?).to_string().hash(&mut h);
        }
    }
    Ok(h.finish())
}

#[derive(Default)]
struct Eye {
    /// 只用來看別的連線寫過沒有，自己從來不寫，記號才準
    db: Option<Connection>,
    /// 兩個資料庫的變動記號，與那時看過的
    at: (i64, i64),
    seen: HashMap<Part, u64>,
}

pub(crate) struct Again {
    path: PathBuf,
    eye: Mutex<Eye>,
    /// 最近用過的在後面
    kept: Mutex<Vec<(String, Mark, Bytes)>>,
    turns: [Mutex<()>; 8],
    /// 讀音存過幾批
    pub read: AtomicUsize,
}

impl Again {
    pub fn new(path: PathBuf) -> Self {
        Self { path, eye: Mutex::default(), kept: Mutex::default(), turns: Default::default(), read: AtomicUsize::new(0) }
    }

    /// 現在的記號。要在讀資料之前拿：讀到一半有人寫入，留下的就對不上，下次會重算。
    /// `scans` 是第幾次掃描；`jobs` 是登記過幾件會改音樂庫的工作，正在做的時候是空的，那時什麼變了都算。
    pub fn mark(&self, key: &str, scans: usize, jobs: Option<usize>) -> Result<Mark> {
        let mut eye = lock(&self.eye);
        if eye.db.is_none() {
            eye.db = Some(lib::connect(&self.path)?);
        }
        let Eye { db: Some(db), at, seen } = &mut *eye else { return Err("沒有連線".into()) };
        let version = |name: &str| db.query_row(&format!("PRAGMA {name}.data_version"), [], |r| r.get(0)).map_err(|e| e.to_string());
        let now = (version("main")?, version("ext")?);
        // 音樂庫一直在寫，線上資料的不必跟著重看
        let same = (at.0 == now.0, at.1 == now.1);
        seen.retain(|p, _| if matches!(p, Part::Plays | Part::Likes) { same.0 } else { same.1 });
        *at = now;
        let mut h = DefaultHasher::new();
        (scans, jobs).hash(&mut h);
        if key == "yomi" {
            self.read.load(Ordering::SeqCst).hash(&mut h);
        }
        if key == "home" {
            // 「最近三個月」與每天換一批會跟著時間變
            ((lib::now() / 600.0) as i64).hash(&mut h);
        }
        match parts(key).filter(|_| jobs.is_some()) {
            Some(list) => for p in list {
                let x = match seen.get(p) {
                    Some(x) => *x,
                    None => *seen.entry(*p).or_insert(look(db, *p).map_err(|e| e.to_string())?),
                };
                x.hash(&mut h);
            },
            None => now.hash(&mut h),
        }
        Ok(Mark(h.finish()))
    }

    /// 正在算同一份時，等它算好就有，不必兩邊都算。
    pub fn turn(&self, key: &str) -> MutexGuard<'_, ()> {
        lock(&self.turns[BuildHasherDefault::<DefaultHasher>::default().hash_one(key) as usize % self.turns.len()])
    }

    pub fn get(&self, key: &str, mark: Mark) -> Option<Bytes> {
        let mut kept = lock(&self.kept);
        let i = kept.iter().position(|x| x.0 == key && x.1 == mark)?;
        let x = kept.remove(i);
        let data = x.2.clone();
        kept.push(x);
        Some(data)
    }

    pub fn put(&self, key: String, mark: Mark, data: Bytes) {
        let mut kept = lock(&self.kept);
        kept.retain(|x| x.0 != key);
        if kept.len() >= MOST {
            kept.remove(0);
        }
        kept.push((key, mark, data));
    }
}
