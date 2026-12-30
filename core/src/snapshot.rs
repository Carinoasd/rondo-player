//! 兩個資料庫的成對備份與還原。用 SQLite 的備份功能：來源開著也完整，寫回去是一個交易，中途斷電仍是原本的內容。
use crate::library::{kv_get, kv_set};
use rusqlite::{backup::Backup, Connection};
use std::fs;
use std::path::Path;
use std::time::Duration;

type Result<T> = std::result::Result<T, String>;

pub const FILES: [&str; 2] = ["library.db", "external.db"];

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn copy(from: &Path, to: &Path) -> Result<()> {
    let src = Connection::open_with_flags(from, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE).map_err(err)?;
    let mut dst = Connection::open(to).map_err(err)?;
    for db in [&src, &dst] {
        db.busy_timeout(Duration::from_secs(10)).map_err(err)?;
    }
    Backup::new(&src, &mut dst).and_then(|b| b.run_to_completion(5000, Duration::ZERO, None)).map_err(err)
}

/// 讀得到，而且結構沒有壞。
pub fn check(db: &Path) -> Result<()> {
    let c = Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(err)?;
    match c.query_row("PRAGMA quick_check(1)", [], |r| r.get::<_, String>(0)).map_err(err)?.as_str() {
        "ok" => Ok(()),
        e => Err(e.to_string()),
    }
}

/// 把 `data` 的資料庫存到 `to`。確認備份讀得到之後才算數。
pub fn save(data: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to).map_err(err)?;
    for name in FILES {
        let from = data.join(name);
        if !from.exists() {
            continue;
        }
        let tmp = to.join(format!("{name}.tmp"));
        let _ = fs::remove_file(&tmp);
        copy(&from, &tmp)?;
        {
            let db = Connection::open(&tmp).map_err(err)?;
            db.query_row("PRAGMA journal_mode=DELETE", [], |_| Ok(())).map_err(err)?; // 備份只有一個檔案
        }
        check(&tmp).map_err(|e| format!("備份讀不回來：{e}"))?;
        fs::File::options().write(true).open(&tmp).and_then(|f| f.sync_all()).map_err(err)?;
        fs::rename(&tmp, to.join(name)).map_err(err)?;
    }
    Ok(())
}

/// 用 `from` 的備份換掉 `data` 的資料庫；現在的內容先存到 `aside`。資料庫必須沒有人在用。
pub fn restore(data: &Path, from: &Path, aside: &Path) -> Result<()> {
    for name in FILES.iter().filter(|n| from.join(n).exists()) {
        check(&from.join(name)).map_err(|e| format!("備份 {name} 已損壞：{e}"))?;
    }
    fs::create_dir_all(aside).map_err(err)?;
    // 之後撤銷過的手機不能因為還原又連得上
    let phones = Connection::open_with_flags(data.join("library.db"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok().and_then(|db| kv_get(&db, "remote"));
    for name in FILES {
        let (now, old) = (data.join(name), from.join(name));
        // 壞到讀不出來的，連同還沒併進去的部分原樣留下
        let raw = || -> Result<()> {
            for end in ["", "-wal", "-shm"] {
                let f = data.join(format!("{name}{end}"));
                if f.exists() {
                    fs::copy(&f, aside.join(format!("{name}{end}"))).map_err(err)?;
                }
            }
            Ok(())
        };
        if now.exists() && (copy(&now, &aside.join(name)).is_err() || check(&aside.join(name)).is_err()) {
            let _ = fs::remove_file(aside.join(name));
            raw()?;
        }
        if !old.exists() {
            continue; // 更新前沒有這個檔案；新版建立的留著也無妨
        }
        if copy(&old, &now).is_err() || check(&now).is_err() {
            for end in ["-wal", "-shm", ""] {
                let f = data.join(format!("{name}{end}"));
                if f.exists() {
                    fs::remove_file(&f).map_err(err)?;
                }
            }
            copy(&old, &now)?;
        }
    }
    if let Some(p) = phones {
        kv_set(&Connection::open(data.join("library.db")).map_err(err)?, "remote", &p)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library as lib;
    use serde_json::json;

    fn put(dir: &Path, k: &str, v: i64) {
        kv_set(&lib::open(&dir.join("library.db")).unwrap(), k, &json!(v)).unwrap();
    }

    fn get(dir: &Path, k: &str) -> Option<i64> {
        kv_get(&Connection::open(dir.join("library.db")).unwrap(), k)?.as_i64()
    }

    #[test]
    fn goes_back_and_keeps_what_was_replaced() {
        let t = tempfile::tempdir().unwrap();
        let [data, old, aside] = ["資料", "備份", "換下來的"].map(|n| t.path().join(n));
        fs::create_dir(&data).unwrap();
        put(&data, "a", 1);
        put(&data, "remote", 10);
        // 存的時候還有人開著，內容也在 WAL 裡
        let open = lib::open(&data.join("library.db")).unwrap();
        save(&data, &old).unwrap();
        drop(open);
        assert_eq!(fs::read_dir(&old).unwrap().count(), 1);
        put(&data, "a", 2);
        put(&data, "remote", 11);
        lib::open(&data.join("library.db")).unwrap().execute_batch("PRAGMA user_version=99; CREATE TABLE 新(x)").unwrap();
        restore(&data, &old, &aside).unwrap();
        assert_eq!((get(&data, "a"), get(&data, "remote")), (Some(1), Some(11)));
        let db = lib::open(&data.join("library.db")).unwrap();
        assert_eq!(db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), lib::VERSION);
        assert_eq!(get(&aside, "a"), Some(2));
    }

    #[test]
    fn replaces_a_broken_database() {
        let t = tempfile::tempdir().unwrap();
        let [data, old, aside] = ["d", "o", "a"].map(|n| t.path().join(n));
        fs::create_dir(&data).unwrap();
        put(&data, "a", 1);
        save(&data, &old).unwrap();
        fs::write(data.join("library.db"), "壞掉了".repeat(3000)).unwrap();
        restore(&data, &old, &aside).unwrap();
        assert_eq!(get(&data, "a"), Some(1));
        assert_eq!(fs::read(aside.join("library.db")).unwrap(), "壞掉了".repeat(3000).as_bytes());
        // 備份自己壞掉時什麼都不動
        fs::write(old.join("library.db"), "壞").unwrap();
        assert!(restore(&data, &old, &aside).is_err());
        assert_eq!(get(&data, "a"), Some(1));
    }
}
