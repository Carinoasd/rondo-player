//! 開不起來時說清楚發生什麼事、可以怎麼處理。原本的訊息仍寫進紀錄檔。
use std::io::{Error, ErrorKind};
use std::path::Path;

/// 建立或讀取資料夾時的錯誤。
pub fn folder(dir: &Path, e: &Error) -> String {
    if let Some(s) = crate::share::blame(dir, e) {
        return s;
    }
    let dir = dir.display();
    match e.kind() {
        ErrorKind::PermissionDenied => format!("沒有權限使用：{dir}"),
        ErrorKind::NotFound => format!("找不到資料夾：{dir}"),
        ErrorKind::StorageFull => format!("磁碟已滿：{dir}"),
        ErrorKind::ReadOnlyFilesystem => format!("磁碟是唯讀的：{dir}"),
        ErrorKind::NotADirectory | ErrorKind::AlreadyExists => format!("這裡有同名的檔案，不是資料夾：{dir}"),
        _ => format!("無法使用 {dir}：{e}"),
    }
}

/// 啟動時的錯誤。認得的加上處理方法，不認得的照原樣。
pub fn start(e: &str, data: &Path) -> String {
    const MAC: bool = cfg!(target_os = "macos");
    const KNOWN: [(&[&str], &str); 7] = [
        (&["malformed", "not a database"], "音樂庫的檔案損壞了。請把名稱以 library.db 開頭的檔案移到別的地方（不要刪除），再開啟 Rondo，到設定的「備份」選最近的備份。"),
        (&["disk is full"], "磁碟已滿。請清出一些空間後再開啟。"),
        (&["readonly database", "unable to open database file"], if MAC { "無法寫入資料。請確認這個資料夾沒有設成唯讀。" } else { "無法寫入資料。請確認這個資料夾沒有設成唯讀，也沒有被防毒軟體擋下。" }),
        (&["database is locked"], "資料正被另一個程式使用。請關掉它，或重新開機後再試。"),
        (&["disk I/O error"], "讀寫磁碟時發生錯誤。請確認磁碟還接著，並檢查磁碟有沒有損壞。"),
        (&["無法啟動 mpv", "無法連上 mpv", "找不到 mpv"], if MAC { "播放程式 mpv 無法啟動。請重新下載 Rondo，拖到「應用程式」再打開。" } else { "播放程式 mpv 無法啟動。可能被防毒軟體擋下；請重新安裝 Rondo。" }),
        (&["WebView2", "webview2", "無法開啟視窗"], if MAC { "無法開啟視窗。請重新開機後再試。" } else { "無法開啟視窗。請安裝或修復 Microsoft Edge WebView2 Runtime。" }),
    ];
    match KNOWN.iter().find(|(marks, _)| marks.iter().any(|m| e.contains(m))) {
        Some((_, say)) => format!("{say}\n\n資料的位置：{}\n\n{e}", data.display()),
        None => e.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library as lib;

    /// 用真的錯誤，SQLite 換了說法時這裡會失敗。
    #[test]
    fn real_errors_are_explained() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path();
        let db = data.join("library.db");
        std::fs::write(&db, "不是資料庫".repeat(500)).unwrap();
        let e = lib::open(&db).err().unwrap();
        assert!(start(&e, data).starts_with("音樂庫的檔案損壞了"), "{e}");
        let e = lib::open(&data.join("沒有/library.db")).err().unwrap();
        assert!(start(&e, data).starts_with("無法寫入資料"), "{e}");
        let c = lib::open(&data.join("b.db")).unwrap();
        c.execute_batch("PRAGMA query_only=1").unwrap();
        c.execute_batch("PRAGMA max_page_count=1").unwrap();
        c.execute_batch("PRAGMA query_only=0").unwrap();
        let e = c.execute("INSERT INTO kv VALUES('a',zeroblob(9000000))", []).unwrap_err().to_string();
        assert!(start(&e, data).starts_with("磁碟已滿"), "{e}");
        assert_eq!(start("別的錯誤", data), "別的錯誤");
    }
}
