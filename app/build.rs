//! 除了 Tauri 自己的步驟，還把更新用的公鑰與網址編進程式。
use std::path::PathBuf;

fn main() {
    // 平常用版控裡的 update.json；空的就沒有更新功能。CI 用臨時產生的測試金鑰時才另外指定，那種安裝檔不會拿出去
    let own = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("update.json");
    let from = std::env::var_os("RONDO_UPDATE_CONFIG").filter(|v| !v.is_empty()).map_or(own, PathBuf::from);
    println!("cargo:rerun-if-env-changed=RONDO_UPDATE_CONFIG");
    println!("cargo:rerun-if-changed={}", from.display());
    let text = std::fs::read(&from).unwrap_or_else(|e| panic!("讀不到 {}：{e}", from.display()));
    std::fs::write(PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("update.json"), text).unwrap();
    tauri_build::build()
}
