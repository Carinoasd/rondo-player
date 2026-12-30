//! LUMIN 自己的 UDP 指令（韌體 7.0 起），送 16 個位元組到 23456 埠，沒有回答。
//!
//! 出處：《LUMIN Network Music Player network control protocol》
//! <https://www.luminmusic.com/> 的支援文件。只用來叫醒與待機；播放一律走 OpenHome。

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use tokio::net::UdpSocket;

pub const PORT: u16 = 23456;

/// 指令碼，第二個位元組是它的反相
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Key {
    VolumeUp = 0x14,
    VolumeDown = 0x15,
    Mute = 0x18,
    Play = 0x21,
    Pause = 0x22,
    Previous = 0x27,
    Next = 0x28,
    RepeatOn = 0x32,
    ShuffleOn = 0x33,
    RepeatOff = 0x34,
    Unmute = 0x4e,
    ShuffleOff = 0x4f,
    Standby = 0x70,
    Wake = 0x71,
}

impl Key {
    pub const ALL: [Key; 14] = [
        Key::VolumeUp,
        Key::VolumeDown,
        Key::Mute,
        Key::Play,
        Key::Pause,
        Key::Previous,
        Key::Next,
        Key::RepeatOn,
        Key::ShuffleOn,
        Key::RepeatOff,
        Key::Unmute,
        Key::ShuffleOff,
        Key::Standby,
        Key::Wake,
    ];

    pub fn packet(self) -> [u8; 16] {
        let k = self as u8;
        [0x55, 0, 0, 0x40, 0, 0x08, 0, 0x04, 0, 0x04, 0, 0xd8, 0x2a, k, !k, 0xaa]
    }

    pub fn read(b: &[u8]) -> Option<Key> {
        Key::ALL.into_iter().find(|k| k.packet() == b)
    }
}

/// 送一次。送出去不代表它收到了
pub async fn send(ip: IpAddr, port: u16, key: Key) -> io::Result<()> {
    let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
    s.send_to(&key.packet(), SocketAddr::new(ip, port)).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_documented() {
        let standby = [0x55, 0, 0, 0x40, 0, 0x08, 0, 0x04, 0, 0x04, 0, 0xd8, 0x2a, 0x70, 0x8f, 0xaa];
        assert_eq!(Key::Standby.packet(), standby);
        // 文件裡的每一組
        let doc = "21de 22dd 27d8 28d7 14eb 15ea 18e7 4eb1 32cd 34cb 33cc 4fb0 708f 718e";
        let mut ours: Vec<String> = Key::ALL.iter().map(|k| format!("{:02x}{:02x}", k.packet()[13], k.packet()[14])).collect();
        let mut doc: Vec<&str> = doc.split(' ').collect();
        ours.sort();
        doc.sort();
        assert_eq!(ours, doc);
        assert_eq!(Key::read(&standby), Some(Key::Standby));
        assert_eq!(Key::read(&standby[1..]), None);
    }
}
