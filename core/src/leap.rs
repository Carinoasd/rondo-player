//! TAK 整軌從中間開始：不必從頭讀到那裡。
//!
//! 播放核心讀 TAK 沒有索引，點整軌的第十首要從頭讀過去，慢的網路上要十秒，24/96 更久；量音量時每一首都再讀一次。
//! 這裡把前面換成一個很小的替身檔（每一格只留開頭），後面接原檔要的那一段。播放核心只數有幾格，時間完全不變，
//! 要播的那一格之後都是真的聲音。怎麼找到那一格見 `tags/tak.rs` 的 `skip`。
//!
//! 只是比較快的走法：做不出來、播放核心不收，都要退回原檔。
use crate::db::lock;
use crate::tags;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::Mutex;

/// 給播放核心的名稱。聲音前面多了標籤時從第 `at` 個位元組開始，它自己不一定會跳過。
pub(crate) fn from(song: &Path, at: u64) -> String {
    let song = song.to_string_lossy();
    if at > 0 { format!("slice://{at}@{}", crate::library::long(&song)) } else { crate::library::playable(&song) }
}

/// 省不到這麼多就不必。
const LEAST: u64 = 4 << 20;
/// 同時最多幾個替身檔：播放一兩個，其他是手機、播放機與量音量的。70 分鐘的整軌一個約 270 KB。
const MOST: usize = 24;

static HOME: Mutex<Option<PathBuf>> = Mutex::new(None);
static LIVE: AtomicUsize = AtomicUsize::new(0);
static MADE: AtomicUsize = AtomicUsize::new(0);
/// 播放核心還沒放開、刪不掉的，下次再刪
static LEFT: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// 替身檔放在哪裡；沒有設定就不用這個方法。上次留下的一律清掉。
pub fn home(data: &Path) {
    let dir = data.join("leap");
    let _ = std::fs::remove_dir_all(&dir);
    *lock(&HOME) = Some(dir);
}

/// 一個用替身開頭的檔案。不用了就刪掉替身。
#[derive(Debug)]
pub struct Leap {
    file: PathBuf,
    /// 給播放核心的網址
    url: String,
    /// 從檔案的第幾秒開始是真的聲音
    pub since: f64,
}

impl Leap {
    /// 要從 `song` 的第 `at` 秒開始時。不是 TAK、不划算、做不出來的都是 None。會讀檔案。
    pub fn new(song: &Path, at: f64) -> Option<Self> {
        if at <= 0.0 || tags::ext(&song.file_name()?.to_string_lossy()) != "tak" {
            return None;
        }
        let dir = lock(&HOME).clone()?;
        let real = crate::library::long(song.to_str()?);
        let s = tags::skip(song, at, LEAST)?;
        lock(&LEFT).retain(|f| std::fs::remove_file(f).is_err_and(|e| e.kind() != std::io::ErrorKind::NotFound));
        if LIVE.fetch_add(1, SeqCst) >= MOST {
            LIVE.fetch_sub(1, SeqCst);
            return None;
        }
        // 從這裡開始，不管怎麼離開都由 `Drop` 收拾
        // 音樂資料夾可能包含 Rondo 自己的資料夾：不用音檔的副檔名，才不會被當成一首歌
        let file = dir.join(format!("{:016x}.tmp", fastrand::u64(..)));
        let head = crate::library::long(&file.to_string_lossy());
        let me = Self { url: format!("lavf://concat:{head}|subfile,,start,{},end,{},,:{real}", s.from, s.end.unwrap_or(0)), file, since: s.since };
        // 直線是 `concat` 用來分開兩段的
        if real.contains('|') || head.contains('|') {
            return None;
        }
        let wrote = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&me.file, &s.head));
        if let Err(e) = wrote {
            crate::log(&format!("無法寫入暫存檔：{e}"));
            return None;
        }
        MADE.fetch_add(1, SeqCst);
        Some(me)
    }

    /// 開程式以來做過幾個（測試用）。
    #[doc(hidden)]
    pub fn made() -> usize {
        MADE.load(SeqCst)
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    /// 播放核心把這種網址當成網路上的，不關掉的話會一直往前抓整個檔案。
    pub(crate) const ARG: &'static str = "--cache=no";
}

impl Drop for Leap {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, SeqCst);
        if std::fs::remove_file(&self.file).is_err_and(|e| e.kind() != std::io::ErrorKind::NotFound) {
            lock(&LEFT).push(std::mem::take(&mut self.file));
        }
    }
}
