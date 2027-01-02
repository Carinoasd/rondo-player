//! Rondo 的核心：讀 tag、音樂庫、播放控制、本機伺服器。行為以 `rondo/*.py` 為準。
use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;

pub mod compare;
pub mod backup;
pub mod watch;
pub mod upkeep;
pub mod versions;
pub mod brought;
pub mod alarm;
pub mod scans;
pub mod season;
pub mod browse;
mod charset;
pub mod chain;
pub mod checkup;
pub mod cover;
pub mod cue;
pub mod daily;
pub mod db;
pub mod desk;
pub mod discs;
pub mod edit;
pub mod editions;
pub mod eq;
pub mod export;
pub mod ext;
pub mod feed;
pub mod folders;
pub mod import;
pub mod guard;
pub mod index;
pub mod lang;
pub mod library;
pub mod leap;
pub mod health;
pub mod jobs;
pub mod loudness;
pub mod moved;
pub mod mute;
pub mod names;
pub mod offline;
pub mod outputs;
pub mod place;
pub mod player;
pub use player::far;
pub mod power;
pub mod playlist;
pub mod playlist_api;
pub mod queue;
pub mod quiz;
pub mod radio;
pub mod remote;
mod renamed;
pub mod romaji;
pub mod rule;
pub mod report;
pub mod say;
pub mod search;
pub mod sacd;
pub mod server;
pub mod signal;
pub mod stats;
pub mod steady;
pub mod sticker;
pub mod stream;
pub mod shell;
pub mod share;
pub mod snapshot;
pub mod sofa;
pub mod sync;
pub mod tags;
pub mod text;
pub mod tidy;
pub mod tint;
pub mod undo;
mod again;
pub mod away;
pub mod yomi;
pub mod zone;
pub mod trouble;
pub mod update;
pub mod welcome;
pub mod works;
pub mod wave;

static LOG: OnceLock<PathBuf> = OnceLock::new();

/// 指定記錄檔；沒有指定時寫到標準錯誤。
pub fn log_to(path: PathBuf) {
    // 記錄檔只留最近的內容，不會無限長大；換新的時候留著前一份
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 1 << 20) {
        let old = path.with_extension("old.log");
        let _ = std::fs::remove_file(&old);
        if std::fs::rename(&path, &old).is_err() {
            let _ = std::fs::remove_file(&path);
        }
    }
    let _ = LOG.set(path);
    steady::install();
}

/// 記錄檔所在的資料夾，也就是放資料的地方。
pub fn log_folder() -> Option<PathBuf> {
    LOG.get()?.parent().map(PathBuf::from)
}

pub fn log(msg: &str) {
    match LOG.get() {
        Some(p) => {
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
                let _ = writeln!(f, "{:.0} {msg}", library::now());
            }
        }
        None => eprintln!("{msg}"),
    }
}
