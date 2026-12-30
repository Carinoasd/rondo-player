//! 視窗外殼提供的功能：選資料夾、選備份檔、另存新檔。沒有視窗時（一般瀏覽器、測試）沒有這些。
use std::path::{Path, PathBuf};

pub trait Shell: Send + Sync {
    /// 讓使用者選一個資料夾；取消是 `None`。會等到使用者選完，不可在伺服器的執行緒上呼叫。
    fn pick_folder(&self) -> Option<PathBuf>;
    /// 讓使用者選一個備份檔，同上。
    fn pick_backup(&self) -> Option<PathBuf> {
        None
    }
    /// 讓使用者決定存在哪裡；取消是 `None`。同樣會等。
    fn save_as(&self, name: &str) -> Option<PathBuf>;
    /// 在檔案總管裡指出這個檔案或資料夾。
    fn reveal(&self, path: &Path);
}
