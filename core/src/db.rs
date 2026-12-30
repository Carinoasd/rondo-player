//! 資料庫連線：查詢各用各的，寫入集中在一個執行緒。
use crate::library as lib;
use rusqlite::{Connection, TransactionBehavior};
use std::io::Read;
use std::path::PathBuf;
use std::sync::{mpsc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use tokio::sync::oneshot;

type Result<T> = std::result::Result<T, String>;

/// 最多留幾條閒置的查詢連線；一時湧入的要求做完就關掉，不永遠佔著記憶體與檔案
pub(crate) const IDLE: usize = 8;

type Job = Box<dyn FnOnce(&mut Connection) + Send>;

/// 查詢各用各的連線；寫入集中在一個執行緒，掃描佔住資料庫時介面也不會停住。
pub struct Db {
    path: PathBuf,
    idle: Mutex<Vec<Connection>>,
    write: Option<mpsc::Sender<Job>>,
    thread: Option<JoinHandle<()>>,
}

/// 等寫入做完、連線關掉。還原備份換檔時不能還有人開著。
impl Drop for Db {
    fn drop(&mut self) {
        self.write = None;
        if let Some(t) = self.thread.take().filter(|t| t.thread().id() != std::thread::current().id()) {
            let _ = t.join();
        }
    }
}

impl Db {
    pub fn open(path: PathBuf) -> Result<Self> {
        let mut db = lib::open(&path)?;
        // 先讀後寫的交易，中途有別的連線（掃描）寫入就會馬上失敗，不會等；一開始就排隊才會等
        db.set_transaction_behavior(TransactionBehavior::Immediate);
        let (write, jobs) = mpsc::channel::<Job>();
        let thread = std::thread::spawn(move || {
            for job in jobs {
                // 一件出錯不能讓之後的都存不進去：最愛、播放紀錄、佇列全靠這個執行緒
                if crate::steady::attempt("存檔", || job(&mut db)).is_none() && !db.is_autocommit() {
                    let _ = db.execute_batch("ROLLBACK");
                }
            }
        });
        Ok(Self { path, idle: Mutex::default(), write: Some(write), thread: Some(thread) })
    }

    pub(crate) fn path(&self) -> &std::path::Path {
        &self.path
    }

    pub fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let kept = lock(&self.idle).pop();
        let db = match kept {
            Some(db) => db,
            None => lib::connect(&self.path)?,
        };
        let r = f(&db);
        let mut idle = lock(&self.idle);
        if idle.len() < IDLE {
            idle.push(db);
        }
        r
    }

    fn send(&self, job: Job) {
        let _ = self.write.as_ref().map(|w| w.send(job));
    }

    /// 排進寫入執行緒，不等結果。
    pub fn post(&self, f: impl FnOnce(&Connection) -> Result<()> + Send + 'static) {
        self.send(Box::new(move |db| {
            if let Err(e) = f(db) {
                crate::log(&format!("寫入資料庫失敗：{e}"));
            }
        }));
    }

    pub async fn write(&self, f: impl FnOnce(&Connection) -> Result<()> + Send + 'static) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.send(Box::new(move |db| drop(tx.send(f(db)))));
        rx.await.map_err(|_| "沒有存到，請再試一次".to_string())?
    }
}

/// 把整個檔案順著讀一遍，讓系統放進記憶體；`stop` 為真時提早結束。
/// 剛開機時查詢要跳著讀好幾千頁，一頁一頁等硬碟；順著讀整份反而快。已經在記憶體裡時只是多讀一次，幾十毫秒。
pub(crate) fn warm(path: &std::path::Path, stop: impl Fn() -> bool) {
    let Ok(mut f) = std::fs::File::open(path) else { return };
    let mut buf = vec![0; 1 << 20];
    // 很大的檔案不全讀，免得佔住硬碟太久
    for _ in 0..512 {
        if stop() || !matches!(f.read(&mut buf), Ok(n) if n > 0) {
            break;
        }
    }
    if cfg!(unix) {
        std::mem::forget(f); // 這裡一關，SQLite 在同一個檔案上的鎖會跟著不見
    }
}

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_burst_does_not_keep_its_connections() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("library.db");
        drop(crate::ext::store::Store::open(&path).unwrap());
        let db = Db::open(path).unwrap();
        let all = std::sync::Barrier::new(40);
        std::thread::scope(|s| {
            for _ in 0..40 {
                s.spawn(|| db.read(|c| {
                    all.wait();
                    c.query_row("SELECT 1", [], |_| Ok(())).map_err(|e| e.to_string())
                }).unwrap());
            }
        });
        let n = lock(&db.idle).len();
        assert!((1..=IDLE).contains(&n), "留著 {n} 條");
    }

    /// 一件寫入出錯（連續好幾次也一樣），之後的照樣存，做到一半的不留。
    #[tokio::test]
    async fn a_broken_write_does_not_stop_the_others() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Db::open(tmp.path().join("library.db")).unwrap();
        let add = |db: &Connection, p: &str| db.execute("INSERT INTO likes VALUES(?,1)", [p]).map(drop).map_err(|e| e.to_string());
        for i in 0..5 {
            let r = db.write(move |db| {
                db.execute_batch("BEGIN IMMEDIATE").unwrap();
                add(db, &format!("壞 {i}"))?;
                panic!("故意")
            }).await;
            assert_eq!(r, Err("沒有存到，請再試一次".into()));
        }
        for i in 0..100 {
            db.post(move |db| add(db, &format!("好 {i}")));
        }
        db.write(|_| Ok(())).await.unwrap();
        let n = |p: &'static str| db.read(move |db| db.query_row("SELECT COUNT(*) FROM likes WHERE path LIKE ?", [p], |r| r.get::<_, i64>(0)).map_err(|e| e.to_string())).unwrap();
        assert_eq!((n("好%"), n("壞%")), (100, 0));
    }

    /// 先讀後寫的交易，途中掃描剛好也在寫：要等，不能失敗。
    #[test]
    fn writes_wait_for_a_scan() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("library.db");
        let db = Db::open(path.clone()).unwrap();
        let mut other = lib::connect(&path).unwrap();
        let scan = other.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
        scan.execute("INSERT INTO plays VALUES('甲',1)", []).unwrap();
        let (tx, rx) = mpsc::channel();
        db.send(Box::new(move |db| {
            let r = (|| {
                let t = db.unchecked_transaction()?;
                let n: i64 = t.query_row("SELECT COUNT(*) FROM plays", [], |r| r.get(0))?;
                std::thread::sleep(std::time::Duration::from_millis(300));
                t.execute("INSERT INTO plays VALUES('乙',?)", [n])?;
                t.commit()
            })();
            tx.send(r.map_err(|e: rusqlite::Error| e.to_string())).unwrap();
        }));
        std::thread::sleep(std::time::Duration::from_millis(100));
        scan.commit().unwrap();
        assert_eq!(rx.recv().unwrap(), Ok(()));
    }

    /// 3.54 之前，配上頁面大小不同的 WAL 時會讀到未初始化的記憶體（RUSTSEC-2026-0459）。
    #[test]
    fn sqlite_has_wal_fix() {
        assert!(rusqlite::version_number() >= 3_054_000, "{}", rusqlite::version());
    }
}
