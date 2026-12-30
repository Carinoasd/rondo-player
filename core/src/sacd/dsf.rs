//! 把其中一首做成 DSF：給能直接播 DSD 的網路播放機，每個位元都和光碟上的相同。
use super::frames::{Reader, SIZE};
use std::io::{self, Read};
use std::path::Path;

/// 檔頭的長度。
pub const HEAD: u64 = 92;
/// 一塊：左聲道 4096 個位元組，接著右聲道 4096 個。
pub const BLOCK: u64 = 8192;

/// `frames` 格做成的檔案有多長。
pub fn size(frames: u64) -> u64 {
    HEAD + (frames * SIZE as u64).div_ceil(BLOCK) * BLOCK
}

pub fn head(frames: u64) -> Vec<u8> {
    let total = size(frames);
    let mut h = b"DSD ".to_vec();
    [28, total, 0].iter().for_each(|x: &u64| h.extend(x.to_le_bytes()));
    h.extend(b"fmt ");
    h.extend(52u64.to_le_bytes());
    // 版本、格式、聲道的排法、幾個聲道、取樣率、一個位元先播的在低位
    [1, 0, 2, 2, super::RATE as u32, 1].iter().for_each(|x: &u32| h.extend(x.to_le_bytes()));
    h.extend((frames * SIZE as u64 / 2 * 8).to_le_bytes());
    h.extend(4096u32.to_le_bytes());
    h.extend([0; 4]);
    h.extend(b"data");
    h.extend((total - 80).to_le_bytes());
    h
}

/// 從第幾塊開始的內容，不含檔頭。
pub struct Source {
    r: Reader,
    /// 這一首的起訖
    first: i64,
    end: i64,
    /// 下一個位元組（交錯的 DSD 裡，從這首開頭算起）
    at: u64,
    out: Vec<u8>,
    done: usize,
}

impl Source {
    pub fn open(path: &Path, frames: (i64, i64), block: u64) -> io::Result<Self> {
        let d = super::serve::disc(path).map_err(|e| io::Error::other(format!("{e:?}")))?;
        let r = Reader::new(&d).map_err(|e| io::Error::other(format!("{e:?}")))?;
        Ok(Self { r, first: frames.0, end: frames.1, at: block * BLOCK, out: Vec::new(), done: 0 })
    }

    fn fill(&mut self) -> io::Result<()> {
        let all = (self.end - self.first).max(0) as u64 * SIZE as u64;
        // 不滿一塊的補 0
        let mut b = vec![0; BLOCK as usize];
        let (mut n, last) = (0, all.saturating_sub(self.at).min(BLOCK) as usize);
        while n < last {
            let at = self.at + n as u64;
            let skip = (at % SIZE as u64) as usize;
            let f = self.r.frame(self.first + (at / SIZE as u64) as i64)?.0;
            for x in &f[skip..(skip + last - n).min(SIZE)] {
                b[n / 2 + n % 2 * 4096] = x.reverse_bits();
                n += 1;
            }
        }
        self.at += BLOCK;
        (self.out, self.done) = (if last > 0 { b } else { Vec::new() }, 0);
        Ok(())
    }
}

impl Read for Source {
    fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
        if self.done == self.out.len() {
            self.fill()?;
        }
        let n = to.len().min(self.out.len() - self.done);
        to[..n].copy_from_slice(&self.out[self.done..self.done + n]);
        self.done += n;
        Ok(n)
    }
}
