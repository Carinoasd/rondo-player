//! 對一台播放機說話。
//!
//! 一個方法就是一個 OpenHome 動作（名字相同），除非註解另外說。
//! 都不重試：[`Error::Timeout`] 時動作可能已經做了，`Insert` 之後要先看 [`Player::ids`] 再決定。

use crate::device::{Device, Service};
use crate::remote::{self, Key};
use crate::soap::{self, Answer};
use crate::xml;
use crate::{Error, Result};
use base64::Engine;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Transport {
    Playing,
    Paused,
    /// 正在等資料：要當作在播，不是停了
    Buffering,
    #[default]
    Stopped,
}

/// 播放機的一個來源（清單、收音機、類比輸入……）
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Source {
    pub name: String,
    pub kind: String,
    pub visible: bool,
}

/// 清單裡的一首
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Entry {
    pub id: u32,
    pub uri: String,
    /// DIDL-Lite，用 [`crate::Track::read`] 讀。只拿來顯示，認歌要用 `uri`：
    /// upmpdcli 偶爾弄丟我們給的，換成它自己做的
    pub metadata: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Time {
    /// 開機後播過幾首。只能參考：upmpdcli 往回跳時不會加
    pub tracks: u32,
    pub duration: u32,
    pub seconds: u32,
}

/// 正在播的格式，是播放機自己說的。不知道的是 0 或空的：
/// upmpdcli 的 `lossless`、`codec` 永遠沒有值，所以 `codec` 空的時候 `lossless` 不能信
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Details {
    pub duration: u32,
    /// 每秒幾個位元。upmpdcli 播 WAV 時一直是 0
    pub bitrate: u32,
    pub bits: u32,
    pub rate: u32,
    pub lossless: bool,
    pub codec: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VolumeRange {
    /// 音量是 0 到這個數字
    pub max: u32,
    /// 不放大也不縮小的那一格
    pub unity: u32,
    pub steps: u32,
    /// 一格是千分之幾 dB
    pub step: u32,
}

/// 一次問到的狀態，是同一首的。
///
/// **可能是舊的**：upmpdcli 大約一秒才更新一次，剛叫它暫停、換歌、刪歌（音量與靜音也是）之後，
/// 最多一秒內問到的還是之前的樣子。自己下過指令後一兩秒內對不上，不要當成別人動過
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Status {
    pub transport: Transport,
    /// 現在這一首的編號。沒有就是 `None`：清單是空的，或像 upmpdcli 停著的時候
    pub id: Option<u32>,
    /// 停著的時候可能是 0
    pub seconds: u32,
    /// 剛開始播、還沒讀到檔頭時是 0
    pub duration: u32,
    pub tracks: u32,
}

/// 一台播放機。複製很便宜
#[derive(Debug, Clone)]
pub struct Player {
    pub device: Arc<Device>,
    /// 一個動作最多等多久，從連線算起
    pub wait: Duration,
    /// LUMIN 的 UDP 指令送到哪個埠；測試時才要改
    pub remote: u16,
}

impl Player {
    pub fn new(device: Device) -> Player {
        Player { device: Arc::new(device), wait: Duration::from_secs(5), remote: remote::PORT }
    }

    /// 換掉逾時
    pub fn wait(self, wait: Duration) -> Player {
        Player { wait, ..self }
    }

    pub fn has(&self, service: &str) -> bool {
        self.device.service(service).is_some()
    }

    fn service(&self, name: &'static str) -> Result<&Service> {
        self.device.service(name).ok_or(Error::Missing(name))
    }

    /// 叫任何一個動作
    pub async fn call(&self, service: &'static str, action: &str, args: &[(&str, &str)]) -> Result<Answer> {
        soap::call(self.service(service)?, action, args, self.wait).await
    }

    async fn set(&self, service: &'static str, action: &str, value: impl ToString) -> Result<()> {
        self.call(service, action, &[("Value", &value.to_string())]).await.map(drop)
    }

    async fn list(&self, action: &str) -> Result<()> {
        self.call("Playlist", action, &[]).await.map(drop)
    }

    // ---------- Product ----------

    pub async fn standby(&self) -> Result<bool> {
        self.call("Product", "Standby", &[]).await?.flag("Value")
    }

    pub async fn set_standby(&self, on: bool) -> Result<()> {
        self.set("Product", "SetStandby", on as u8).await
    }

    /// 叫醒（`true`）或待機。先用 OpenHome 的 `SetStandby`，做不到而且是 LUMIN 再用 UDP 指令。
    /// 等到它說的狀態對了才算成功，最多約 8 秒；早就是那樣的話什麼都不送
    pub async fn power(&self, on: bool) -> Result<()> {
        let mut said = self.standby().await;
        if said == Ok(!on) {
            return Ok(());
        }
        for by_remote in [false, true] {
            if by_remote {
                if !self.device.lumin() {
                    break;
                }
                let key = if on { Key::Wake } else { Key::Standby };
                // 沒有回答，也可能掉了；重複送同一個不會怎樣
                for _ in 0..3 {
                    let _ = remote::send(self.device.ip, self.remote, key).await;
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            } else if let Err(e) = self.set_standby(!on).await {
                said = Err(e);
                continue;
            }
            for _ in 0..12 {
                said = self.standby().await;
                if said == Ok(!on) {
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        }
        Err(said.err().unwrap_or(Error::Bad("待機狀態沒有變")))
    }

    pub async fn sources(&self) -> Result<Vec<Source>> {
        let a = self.call("Product", "SourceXml", &[]).await?;
        let root = xml::parse_str(a.text("Value")?)?;
        let all = root.children("Source").map(|s| Source {
            name: s.get("Name").to_owned(),
            kind: s.get("Type").to_owned(),
            visible: !matches!(s.get("Visible").to_ascii_lowercase().as_str(), "false" | "0"),
        });
        Ok(all.collect())
    }

    pub async fn source(&self) -> Result<u32> {
        self.call("Product", "SourceIndex", &[]).await?.num("Value")
    }

    pub async fn set_source(&self, index: u32) -> Result<()> {
        self.set("Product", "SetSourceIndex", index).await
    }

    /// 是不是正在用清單這個來源
    pub async fn on_playlist(&self) -> Result<bool> {
        let (all, at) = (self.sources().await?, self.source().await?);
        Ok(all.get(at as usize).is_some_and(playlist))
    }

    /// 切到清單這個來源；早就在的話不送。回傳有沒有切。
    /// 換來源會停掉別的聲音，只在使用者按了播放時用。沒有 Product 服務就當作在。
    /// upmpdcli 切回清單時編號會全部重來，之前在播的還會自己接著播，所以切了要重問 [`Player::ids`]
    pub async fn use_playlist(&self) -> Result<bool> {
        if !self.has("Product") {
            return Ok(false);
        }
        let (all, at) = (self.sources().await?, self.source().await?);
        if all.get(at as usize).is_some_and(playlist) {
            return Ok(false);
        }
        let i = all.iter().position(playlist).ok_or(Error::Missing("Playlist"))?;
        self.set_source(i as u32).await?;
        Ok(true)
    }

    // ---------- Playlist ----------

    /// 放在 `after` 後面，`0` 是最前面。回傳新的編號。停著的時候放進去不會自己開始播。
    /// `after` 不在清單裡時，照規格是錯誤 800，但 upmpdcli 會說好並放到最後
    pub async fn insert(&self, after: u32, uri: &str, didl: &str) -> Result<u32> {
        let args = [("AfterId", &*after.to_string()), ("Uri", uri), ("Metadata", didl)];
        self.call("Playlist", "Insert", &args).await?.num("NewId")
    }

    /// 拿掉一首；沒有這一首會回錯誤。
    /// 拿掉正在播的那首會怎樣各家不同：upmpdcli 停掉，ohPipeline 接著播下一首
    pub async fn delete(&self, id: u32) -> Result<()> {
        self.set("Playlist", "DeleteId", id).await
    }

    pub async fn delete_all(&self) -> Result<()> {
        self.list("DeleteAll").await
    }

    /// 從頭播這一首
    pub async fn seek_id(&self, id: u32) -> Result<()> {
        self.set("Playlist", "SeekId", id).await
    }

    /// 跳到第幾秒。停著的時候不行；暫停著的，upmpdcli 還是暫停，ohPipeline 會開始播。
    /// 超過結尾就換下一首
    pub async fn seek(&self, second: u32) -> Result<()> {
        self.set("Playlist", "SeekSecondAbsolute", second).await
    }

    /// 播，或從暫停繼續。停著而且沒有現在這一首時，從第一首開始。
    /// **已經在播就不要送**：ohPipeline 會把這一首從頭播。
    /// 不在清單這個來源時會自己切過來
    pub async fn play(&self) -> Result<()> {
        self.list("Play").await
    }

    pub async fn pause(&self) -> Result<()> {
        self.list("Pause").await
    }

    pub async fn stop(&self) -> Result<()> {
        self.list("Stop").await
    }

    /// 最後一首的下一首是停下來。停著的時候 upmpdcli 回錯誤
    pub async fn next(&self) -> Result<()> {
        self.list("Next").await
    }

    pub async fn previous(&self) -> Result<()> {
        self.list("Previous").await
    }

    /// 不認得的狀態是 [`Error::Bad`]，不會當成停了
    pub async fn transport(&self) -> Result<Transport> {
        let a = self.call("Playlist", "TransportState", &[]).await?;
        Ok(match a.text("Value")?.to_ascii_lowercase().as_str() {
            "playing" => Transport::Playing,
            "paused" => Transport::Paused,
            // ohPipeline 還會說 Waiting
            "buffering" | "waiting" | "transitioning" => Transport::Buffering,
            "stopped" => Transport::Stopped,
            _ => return Err(Error::Bad("TransportState")),
        })
    }

    /// 現在這一首。停著的時候各家不同：可能是停在的那首、第一首，或沒有。
    /// 在別的來源時 upmpdcli 回錯誤 409
    pub async fn id(&self) -> Result<Option<u32>> {
        Ok(Some(self.call("Playlist", "Id", &[]).await?.num("Value")?).filter(|id| *id != 0))
    }

    /// 整份清單的編號，照播放的順序。第一個值是權杖，給 [`Player::changed`]
    pub async fn ids(&self) -> Result<(u32, Vec<u32>)> {
        let a = self.call("Playlist", "IdArray", &[]).await?;
        Ok((a.num("Token")?, ids(a.text("Array")?)?))
    }

    /// 拿到 `token` 之後清單有沒有變。
    /// **不要靠它**：upmpdcli 1.10.2 的回答是反的。清單才幾百首，每次問 [`Player::ids`] 就好
    pub async fn changed(&self, token: u32) -> Result<bool> {
        self.call("Playlist", "IdArrayChanged", &[("Token", &token.to_string())]).await?.flag("Value")
    }

    pub async fn read(&self, id: u32) -> Result<Entry> {
        let a = self.call("Playlist", "Read", &[("Id", &id.to_string())]).await?;
        Ok(Entry { id, uri: a.text("Uri")?.to_owned(), metadata: a.text("Metadata")?.to_owned() })
    }

    /// 一次讀好幾首。已經不在清單裡的不會有；一次不要超過一兩百首
    pub async fn read_list(&self, ids: &[u32]) -> Result<Vec<Entry>> {
        let ids: Vec<String> = ids.iter().map(u32::to_string).collect();
        let a = self.call("Playlist", "ReadList", &[("IdList", &ids.join(" "))]).await?;
        let root = xml::parse_str(a.text("TrackList")?)?;
        let one = |e: &xml::Node| {
            Some(Entry { id: e.get("Id").parse().ok()?, uri: e.get("Uri").to_owned(), metadata: e.get("Metadata").to_owned() })
        };
        Ok(root.children("Entry").filter_map(one).collect())
    }

    /// 清單最多幾首
    pub async fn tracks_max(&self) -> Result<u32> {
        self.call("Playlist", "TracksMax", &[]).await?.num("Value")
    }

    /// 收得下的格式（`audio/flac` 這種，小寫）。沒列的不一定不能播，只當參考
    pub async fn formats(&self) -> Result<Vec<String>> {
        let a = self.call("Playlist", "ProtocolInfo", &[]).await?;
        let all = a.text("Value")?.split(',').filter_map(|p| p.trim().split(':').nth(2));
        let mut all: Vec<String> = all.map(str::to_ascii_lowercase).collect();
        all.sort();
        all.dedup();
        Ok(all)
    }

    pub async fn repeat(&self) -> Result<bool> {
        self.call("Playlist", "Repeat", &[]).await?.flag("Value")
    }

    pub async fn set_repeat(&self, on: bool) -> Result<()> {
        self.set("Playlist", "SetRepeat", on as u8).await
    }

    pub async fn shuffle(&self) -> Result<bool> {
        self.call("Playlist", "Shuffle", &[]).await?.flag("Value")
    }

    pub async fn set_shuffle(&self, on: bool) -> Result<()> {
        self.set("Playlist", "SetShuffle", on as u8).await
    }

    // ---------- Time、Info ----------

    pub async fn time(&self) -> Result<Time> {
        let a = self.call("Time", "Time", &[]).await?;
        Ok(Time { tracks: a.num("TrackCount")?, duration: a.num("Duration")?, seconds: a.num("Seconds")? })
    }

    pub async fn details(&self) -> Result<Details> {
        let a = self.call("Info", "Details", &[]).await?;
        Ok(Details {
            duration: a.num("Duration")?,
            bitrate: a.num("BitRate")?,
            bits: a.num("BitDepth")?,
            rate: a.num("SampleRate")?,
            lossless: a.flag("Lossless")?,
            codec: crate::device::tidy(a.text("CodecName")?),
        })
    }

    /// 每秒問的那一種：狀態、哪一首、第幾秒。
    /// 分三次問，中間換了歌會把新歌的編號配上舊歌的秒數，所以編號變了就重問一次。
    /// 在別的來源時是停著、沒有編號
    pub async fn status(&self) -> Result<Status> {
        let ask = || async {
            match self.id().await {
                Err(Error::Upnp { .. }) => Ok(None),
                id => id,
            }
        };
        let mut id = ask().await?;
        for again in [true, false] {
            let transport = self.transport().await?;
            // 沒有 Time 服務也還能播，只是沒有秒數
            let t = match self.time().await {
                Err(Error::Missing(_)) => Time::default(),
                t => t?,
            };
            let now = ask().await?;
            if now == id || !again {
                return Ok(Status { transport, id: now, seconds: t.seconds, duration: t.duration, tracks: t.tracks });
            }
            id = now;
        }
        unreachable!("第二次一定會回")
    }

    // ---------- Volume：沒有這個服務的回 Missing，先看 has("Volume") ----------

    /// 靜音時 upmpdcli 說 0，不要拿去當作原本的音量
    pub async fn volume(&self) -> Result<u32> {
        self.call("Volume", "Volume", &[]).await?.num("Value")
    }

    /// 靜音著的先 `set_mute(false)` 再設：設了會有聲音，但 upmpdcli 之後的靜音就沒反應了。超過上限的 upmpdcli 算上限，ohPipeline 回錯誤 811
    pub async fn set_volume(&self, v: u32) -> Result<()> {
        self.set("Volume", "SetVolume", v).await
    }

    pub async fn mute(&self) -> Result<bool> {
        self.call("Volume", "Mute", &[]).await?.flag("Value")
    }

    pub async fn set_mute(&self, on: bool) -> Result<()> {
        self.set("Volume", "SetMute", on as u8).await
    }

    /// `Characteristics`
    pub async fn volume_range(&self) -> Result<VolumeRange> {
        let a = self.call("Volume", "Characteristics", &[]).await?;
        Ok(VolumeRange {
            max: a.num("VolumeMax")?,
            unity: a.num("VolumeUnity")?,
            steps: a.num("VolumeSteps")?,
            step: a.num("VolumeMilliDbPerStep")?,
        })
    }
}

fn playlist(s: &Source) -> bool {
    s.kind.eq_ignore_ascii_case("Playlist")
}

/// `IdArray`：四個位元組一個，高位在前，整份 base64
fn ids(b64: &str) -> Result<Vec<u32>> {
    let b64: String = b64.chars().filter(|c| !c.is_whitespace()).collect();
    let engine = base64::engine::GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        base64::engine::general_purpose::GeneralPurposeConfig::new().with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent),
    );
    let b = engine.decode(b64).map_err(|_| Error::Bad("IdArray"))?;
    if b.len() % 4 != 0 {
        return Err(Error::Bad("IdArray"));
    }
    Ok(b.chunks_exact(4).map(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]])).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_array() {
        assert_eq!(ids("").unwrap(), []);
        assert_eq!(ids("AAAAAQAAAQA=").unwrap(), [1, 256]);
        assert_eq!(ids(" AAAA\nAQAAAQA ").unwrap(), [1, 256]);
        assert!(ids("AAAA").is_err());
        assert!(ids("!!").is_err());
    }
}
