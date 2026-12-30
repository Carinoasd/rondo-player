//! 音檔的唯讀存取。檔案內容不可信：所有長度都先跟檔案大小比對，才配置記憶體。
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

pub type R<T> = Result<T, String>;

pub fn fail<T>(msg: &str) -> R<T> {
    Err(msg.to_string())
}

/// 檔案本身讀不到（被占用、連線中斷、磁碟錯誤），和內容看不懂不同，之後值得再試。
pub const UNREADABLE: &str = "讀取失敗：";

pub fn unread(e: std::io::Error) -> String {
    format!("{UNREADABLE}{e}")
}

const WINDOW: usize = 32 * 1024;

/// 帶一塊緩衝的檔案；大多數檔案只需要開頭和結尾各讀一次。
pub struct Src {
    /// 已經在記憶體裡的內容沒有檔案
    file: Option<File>,
    pub len: u64,
    buf: Vec<u8>,
    at: u64,
    /// 照 0.8.0 的方法讀標籤，見 `tags::plain`
    pub old: bool,
    /// 要歌詞；掃描時用不到，MP3 的歌詞欄位不讀
    pub lyrics: bool,
    /// 只要文字，不必算長度；`.aac` 要讀完整個檔案才知道多長
    pub brief: bool,
    /// 標成 Latin-1 的欄位是哪一種編碼；None 是看內容猜
    pub latin: Option<&'static encoding_rs::Encoding>,
    /// 副檔名是後來加的那幾種（`tags::NEW`）；不是的話，內容像 WMA、MKA 也照以前的方法讀
    pub new: bool,
}

impl Src {
    pub fn open(path: &Path) -> std::io::Result<Self> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        let new = super::NEW.contains(&super::ext(&path.file_name().unwrap_or_default().to_string_lossy()).as_str());
        Ok(Src { file: Some(file), len, buf: Vec::new(), at: 0, old: false, lyrics: false, brief: false, latin: None, new })
    }

    /// 全部在緩衝裡，不會再去讀檔案。
    pub fn memory(buf: Vec<u8>) -> Self {
        Src { file: None, len: buf.len() as u64, buf, at: 0, old: false, lyrics: false, brief: false, latin: None, new: false }
    }

    fn load(&mut self, off: u64, n: usize) -> std::io::Result<Vec<u8>> {
        let Some(f) = &mut self.file else { return Ok(Vec::new()) };
        f.seek(SeekFrom::Start(off))?;
        // 不用 `read_to_end`：它先讀一小塊試試看，網路資料夾就要多等一個來回
        let (mut v, mut have) = (vec![0; n], 0);
        while have < n {
            match f.read(&mut v[have..]) {
                Ok(0) => break,
                Ok(k) => have += k,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        v.truncate(have);
        Ok(v)
    }

    /// 讀最多 `n` 位元組；超過檔尾時回傳較短的內容。
    pub fn at(&mut self, off: u64, n: u64) -> R<Vec<u8>> {
        let n = n.min(self.len.saturating_sub(off)) as usize;
        if n == 0 {
            return Ok(Vec::new());
        }
        let inside = off >= self.at && off + n as u64 <= self.at + self.buf.len() as u64;
        if !inside {
            if n > WINDOW {
                return self.load(off, n).map_err(unread);
            }
            // 靠近檔尾時整塊往前移，結尾的資料一次讀完
            let start = off.min(self.len.saturating_sub(WINDOW as u64));
            let start = if off + n as u64 > start + WINDOW as u64 { off } else { start };
            self.buf = self.load(start, WINDOW).map_err(unread)?;
            self.at = start;
        }
        let i = (off - self.at) as usize;
        Ok(self.buf.get(i..(i + n).min(self.buf.len())).unwrap_or_default().to_vec())
    }

    /// 剛好 `n` 位元組，不夠就算壞檔。
    pub fn exact(&mut self, off: u64, n: u64) -> R<Vec<u8>> {
        if n > self.len.saturating_sub(off) {
            return fail("檔案不完整");
        }
        let v = self.at(off, n)?;
        if v.len() as u64 == n { Ok(v) } else { fail("檔案不完整") }
    }
}

fn take<const N: usize>(b: &[u8], i: usize) -> R<[u8; N]> {
    b.get(i..i.saturating_add(N)).and_then(|x| x.try_into().ok()).ok_or_else(|| "資料不完整".to_string())
}

macro_rules! ints {
    ($($name:ident $t:ty, $from:ident;)*) => {
        $(pub fn $name(b: &[u8], i: usize) -> R<$t> { take(b, i).map(<$t>::$from) })*
    };
}
ints! {
    be16 u16, from_be_bytes;
    be32 u32, from_be_bytes;
    be64 u64, from_be_bytes;
    le16 u16, from_le_bytes;
    le32 u32, from_le_bytes;
    le64 u64, from_le_bytes;
}

/// 依位元讀取，MP4 的編碼設定要用。
pub struct Bits<'a> {
    data: &'a [u8],
    pub pos: usize,
}

impl<'a> Bits<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Bits { data, pos: 0 }
    }

    pub fn get(&mut self, n: usize) -> R<u32> {
        let mut v = 0;
        for _ in 0..n {
            let b = *self.data.get(self.pos / 8).ok_or("資料不完整")?;
            v = v << 1 | (b >> (7 - self.pos % 8) & 1) as u32;
            self.pos += 1;
        }
        Ok(v)
    }

    pub fn left(&self) -> usize {
        self.data.len() * 8 - self.pos
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// 網路資料夾每讀一次都要等一個來回：一塊只能問一次。
    #[test]
    fn one_block_is_one_request() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("a");
        std::fs::write(&p, vec![7; 1 << 20]).unwrap();
        let count = || std::fs::read_to_string("/proc/thread-self/io").unwrap().lines().find_map(|l| l.strip_prefix("syscr: ")?.parse::<u64>().ok()).unwrap();
        let mut src = Src::open(&p).unwrap();
        // 看次數本身也要讀一次以上
        let idle = { let a = count(); count() - a };
        for (at, n) in [(0, 128), (500_000, 4), (100, 200_000)] {
            let a = count();
            assert_eq!(src.at(at, n).unwrap(), vec![7; n as usize]);
            assert_eq!(count() - a - idle, 1, "{at} {n}");
        }
        assert_eq!(src.at((1 << 20) - 10, 100).unwrap().len(), 10);
    }
}
