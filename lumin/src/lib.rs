//! 找網路播放機（LUMIN 與其他說 OpenHome 的），叫它播。
//!
//! - [`ssdp`]：在區域網路找；[`ssdp::at`] 直接用網址或 IP 開。
//! - [`Device`]：裝置描述。只有 OpenHome Playlist 服務的才算。
//! - [`Player`]：對一台播放機說話。每個動作就是一次問答，有逾時，不自己重試。
//! - [`didl`]：交給播放機的歌曲資料。
//! - [`remote`]：LUMIN 另外的 UDP 指令，叫醒與待機用。
//! - `fake`（要開 `fake` 這個 feature）：模擬的播放機，測試用。
//!
//! 動作與參數照 OpenHome 的服務定義：
//! <https://github.com/openhome/ohNet/tree/master/OpenHome/Net/Service/Upnp/OpenHome>
//! （`Product1.xml`、`Playlist1.xml`、`Time1.xml`、`Info1.xml`、`Volume1.xml`，看的是 b6236ad），
//! 並和 upmpdcli 1.10.2 的 `src/OH*.xml`、`src/oh*.cxx` 對過，也實際操作過它（`tests/lumin-real.sh`）。
//! 註解裡寫的 ohPipeline 是 OpenHome 自己的播放機，看的是 <https://github.com/openhome/ohPipeline> d293985 的
//! `OpenHome/Av/Playlist/*.cpp`、`ProviderVolume.cpp`。兩邊不同的地方，U2 像哪一邊沒有實測過。
//!
//! 只連區域網路上使用者選的那一台，只說 `http://`。需要 tokio 的 runtime（`enable_all`）。

pub mod device;
pub mod didl;
mod error;
#[cfg(feature = "fake")]
pub mod fake;
pub mod http;
pub mod player;
pub mod remote;
pub mod soap;
pub mod ssdp;
pub mod xml;

pub use device::{Device, Service};
pub use didl::Track;
pub use error::{Error, Result};
pub use player::{Details, Entry, Player, Source, Status, Time, Transport, VolumeRange};
