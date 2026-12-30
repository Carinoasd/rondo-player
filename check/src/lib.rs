//! 給有 LUMIN 播放機的人用的小檢查：約 10 分鐘，把「只有真的 U2 才知道」的事問完，
//! 做成一份沒有個資的報告。說明在 `docs/MAC-CHECK.md`。
//!
//! - [`run`]：流程。[`page`]：網頁。[`report`]：報告。
//! - [`feed`]：給播放機拿測試音，並記下它怎麼拿。[`tone`]：測試音。
//! - [`look`]：播放以外的查看（音樂伺服器、網路資料夾、這台電腦）。
//!
//! 不動音量（問過才往小調一下再調回來）、不清掉播放機原本的清單（測試音加在最後面，結束拿掉）、
//! 不上傳任何東西。

pub mod feed;
mod http;
pub mod look;
pub mod page;
pub mod report;
pub mod run;
pub mod text;
pub mod tone;
