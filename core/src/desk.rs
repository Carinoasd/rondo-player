//! 桌面整合需要的部分：目前播放的內容、媒體鍵、關閉視窗時要不要留在系統匣。與作業系統無關，外殼負責接上。
use crate::library as lib;
use crate::server::App;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::time::sleep;

/// 給系統媒體控制顯示的內容。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Now {
    /// 沒有歌時是空的
    pub id: Option<i64>,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub cover: Option<PathBuf>,
    pub playing: bool,
    pub pos: f64,
    pub dur: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Key {
    Play,
    Pause,
    Toggle,
    Next,
    Prev,
    Seek(f64),
    /// 比現在大聲或小聲多少
    Volume(f64),
}

/// 全域快速鍵。名稱給介面顯示。
pub const HOTKEYS: [(&str, Key); 5] = [("Ctrl Alt 空白鍵", Key::Toggle), ("Ctrl Alt ←", Key::Prev), ("Ctrl Alt →", Key::Next), ("Ctrl Alt ↑", Key::Volume(5.0)), ("Ctrl Alt ↓", Key::Volume(-5.0))];

/// 系統匣的狀態。
#[derive(Default)]
pub struct Tray {
    /// 關閉視窗時留在系統匣
    pub keep: AtomicBool,
    /// 問系統圖示現在是不是真的在；不在的話不能留著，否則使用者關不掉
    pub there: OnceLock<Box<dyn Fn() -> bool + Send + Sync>>,
    /// 全域快速鍵
    pub keys: AtomicBool,
    /// 登記或取消快速鍵，回傳被別的程式占用的
    pub hot: OnceLock<Box<dyn Fn(bool) -> Vec<String> + Send + Sync>>,
    pub taken: Mutex<Vec<String>>,
    /// 換了語言，把選單上的字重寫
    pub named: OnceLock<Box<dyn Fn() + Send + Sync>>,
    /// 換成迷你播放器或換回來
    pub mini: OnceLock<Box<dyn Fn(bool) + Send + Sync>>,
}

impl Tray {
    pub fn load(v: Option<Value>) -> Self {
        let v = v.unwrap_or_default();
        Self { keep: AtomicBool::new(v["tray"] == true), keys: AtomicBool::new(v["keys"] == true), ..Self::default() }
    }

    fn there(&self) -> bool {
        self.there.get().is_some_and(|f| f())
    }

    /// 沒有視窗也不自動結束。
    pub fn holds(&self) -> bool {
        self.keep.load(Ordering::SeqCst) && self.there()
    }

    pub fn json(&self) -> Value {
        json!({"tray": self.keep.load(Ordering::SeqCst), "available": self.there(), "mini": self.mini.get().is_some(),
               "keys": self.keys.load(Ordering::SeqCst), "hot": self.hot.get().is_some(), "taken": *self.taken.lock().unwrap_or_else(|e| e.into_inner())})
    }

    pub fn saved(&self) -> Value {
        json!({"tray": self.keep.load(Ordering::SeqCst), "keys": self.keys.load(Ordering::SeqCst)})
    }

    /// 照設定登記或取消快速鍵。
    pub fn apply_keys(&self) {
        if let Some(f) = self.hot.get() {
            let taken = f(self.keys.load(Ordering::SeqCst));
            *self.taken.lock().unwrap_or_else(|e| e.into_inner()) = taken;
        }
    }
}

impl App {
    pub async fn press(&self, key: Key) {
        let p = &self.player;
        let r = match key {
            Key::Play => p.set_playing(true).await,
            Key::Pause => p.set_playing(false).await,
            Key::Toggle => p.toggle().await,
            Key::Next => p.next().await,
            Key::Prev => p.prev().await,
            Key::Seek(t) => p.seek(t).await,
            Key::Volume(d) => self.volume_by(d).await,
        };
        if let Err(e) = r {
            crate::log(&format!("媒體鍵：{e}"));
        }
    }

    pub async fn now(self: &Arc<Self>) -> Now {
        let s = self.player.state();
        let Some(id) = s["track"].as_i64() else { return Now::default() };
        let t = self.query(move |db| lib::tracks_by_id(db, &[id])).await.unwrap_or_default().into_iter().next().unwrap_or_default();
        let text = |k: &str| t[k].as_str().unwrap_or_default().to_string();
        let dur = s["dur"].as_f64().filter(|d| *d > 0.0).or_else(|| t["dur"].as_f64()).unwrap_or(0.0);
        Now {
            id: Some(id),
            title: text("title"),
            artist: text("artist"),
            album: text("album"),
            cover: t["cover"].as_str().map(|c| self.cover_file(c)).filter(|f| f.is_file()),
            playing: s["playing"] == true,
            pos: s["pos"].as_f64().unwrap_or(0.0),
            dur,
        }
    }

    /// 內容、狀態或位置有變時告訴外殼；播放中每五秒也更新一次位置。
    pub async fn follow_now(self: Arc<Self>, mut each: impl FnMut(&Now)) {
        let (mut pulse, mut quit) = (self.pulse(), self.leaving());
        let mut last = None;
        loop {
            pulse.borrow_and_update();
            let now = self.now().await;
            if last.as_ref() != Some(&now) {
                each(&now);
            }
            let playing = now.playing;
            last = Some(now);
            tokio::select! {
                r = pulse.changed() => if r.is_err() { return },
                _ = sleep(Duration::from_secs(5)), if playing => {}
                _ = async { drop(quit.wait_for(|q| *q).await) } => return,
            }
        }
    }
}
