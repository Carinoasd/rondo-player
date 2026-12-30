use std::fmt;

/// 和播放機說話時出的事。
///
/// 先看 [`Error::lost`]：是連不到（等一下再試），還是它有回答但不肯（再送一次也一樣）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// 時間到了還沒說完。動作可能已經做了
    Timeout,
    /// 連不上，或說到一半斷了
    Net(std::io::ErrorKind),
    /// 不是 SOAP 錯誤的 HTTP 狀態
    Http(u16),
    /// 播放機回的錯誤。編號見 [`Error::code`]
    Upnp { code: u32, text: String },
    /// 回答看不懂
    Bad(&'static str),
    /// 回答太大
    TooBig,
    /// 這台沒有這個服務
    Missing(&'static str),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// 連不到它，不是它不肯
    pub fn lost(&self) -> bool {
        matches!(self, Error::Timeout | Error::Net(_))
    }

    /// 播放機回的錯誤編號。Playlist 的 800 是沒有這首、801 清單滿了、803 不能跳；Volume 的 811 是超過上限。
    /// 不能只靠它：upmpdcli 不管什麼都是 501
    pub fn code(&self) -> Option<u32> {
        match self {
            Error::Upnp { code, .. } => Some(*code),
            _ => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Timeout => write!(f, "播放機太久沒有回答"),
            Error::Net(k) => write!(f, "連不到播放機：{k}"),
            Error::Http(s) => write!(f, "播放機回了 HTTP {s}"),
            Error::Upnp { code, text } if text.is_empty() => write!(f, "播放機回了錯誤 {code}"),
            Error::Upnp { code, text } => write!(f, "播放機回了錯誤 {code}：{text}"),
            Error::Bad(what) => write!(f, "看不懂播放機的回答：{what}"),
            Error::TooBig => write!(f, "播放機的回答太大"),
            Error::Missing(what) => write!(f, "這台播放機沒有 {what}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Net(e.kind())
    }
}
