//! 背景工作故意弄壞：只有那一件失敗，之後的照常。弄壞的開關是整個程式共用的，所以只有一個測試。
#![allow(dead_code)]
mod common;
#[path = "common/server.rs"]
mod server;
use common::wav;
use rondo_core::steady;
use serde_json::json;
use server::{within, Rig};

#[tokio::test]
async fn background_work_recovers() {
    let tmp = tempfile::Builder::new().prefix("音樂 庫").tempdir().unwrap();
    let (data, root) = (tmp.path().join("資料"), tmp.path().join("音樂"));
    let add = |name: &str, n: u8| wav(&root.join(name).join("01.wav"), 1.0, n, &[("title", name), ("artist", "花澤香菜"), ("album", name)]);
    add("第一張", 1);
    let Some(r) = Rig::new(&data, None).await else { return };
    let (code, v) = r.post("/api/folders", &json!({"folders": [root]}).to_string()).await;
    assert_eq!(code, 200, "{v}");
    let has = async |name: &str| { let v = r.json("/api/browse/albums").await; v.as_array().unwrap_or_else(|| panic!("{v}")).iter().any(|a| a["title"] == name) };
    within(30, "第一次掃描", async || has("第一張").await && r.json("/api/library").await["scanning"] == false).await;

    // 使用者按的掃描出錯：畫面不能停在「掃描中」，再按一次就好
    steady::arm("掃描", 1);
    assert_eq!(r.post("/api/scan", "{}").await.0, 200);
    within(30, "掃描出錯後結束", async || r.json("/api/library").await["scanning"] == false && steady::count() >= 1).await;
    // 自動更新出錯：隔一下自己再試
    steady::arm("更新音樂庫", 1);
    add("第二張", 2);
    within(60, "新專輯照樣出現", async || has("第二張").await).await;
    assert!(steady::count() >= 2);
    add("第三張", 3);
    within(60, "之後的也出現", async || has("第三張").await).await;

    // 存檔出錯一次，之後的最愛都要存到
    let id = r.json("/api/tracks?limit=1").await[0]["id"].as_i64().unwrap();
    steady::arm("存檔", 1);
    for on in [true, false, true] {
        r.post("/api/do/like", &json!({"id": id, "on": on}).to_string()).await;
    }
    let likes = async || {
        let db = rondo_core::library::connect(&data.join("library.db")).unwrap();
        db.query_row("SELECT COUNT(*) FROM likes", [], |r| r.get::<_, i64>(0)).unwrap()
    };
    within(10, "最愛存到", async || likes().await == 1).await;

    // 線上資料、響度分析出錯不影響別的；報告看得到，沒有歌名和路徑
    let n = r.json("/api/notices").await;
    assert_eq!(n["list"], json!([]));
    assert_eq!(n["faults"], steady::count());
    let text = String::from_utf8(r.get("/api/report").await.2).unwrap();
    assert!(text.contains("掃描：1 次") && text.contains("存檔：1 次") && text.contains("core/src/steady.rs:"), "{text}");
    assert!(!text.contains("第二張"));
    r.stop().await;
}
