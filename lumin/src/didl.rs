//! 一首歌的 DIDL-Lite：播放機顯示的字、封面，還有這個檔案是什麼格式。
//!
//! 演出者以外的角色照 OpenHome（ohMediaPlayer、Kazoo）與 upmpdcli 的寫法：
//! `<upnp:artist role="AlbumArtist">`、`<upnp:author role="Composer">`
//! （UPnP ContentDirectory:1 附錄 B 的 `upnp:author@role`）。

use crate::xml::{self, escape};
use crate::Result;

/// 一首歌。不知道的留空，就不會寫進去
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Track {
    /// 播放機拿檔的網址，要和 `Insert` 的 `Uri` 相同
    pub url: String,
    /// `audio/flac` 這種。播放機常用這個決定收不收，不一定看檔案
    pub mime: String,
    pub title: String,
    pub artists: Vec<String>,
    pub album_artist: String,
    pub album: String,
    pub composers: Vec<String>,
    /// 封面網址。用 JPEG、`http://`，播放機才拿得到
    pub art: String,
    /// 秒
    pub seconds: Option<f64>,
    pub number: Option<u32>,
    /// 檔案幾個位元組
    pub size: Option<u64>,
    pub rate: Option<u32>,
    pub bits: Option<u32>,
    pub channels: Option<u32>,
}

impl Track {
    pub fn didl(&self) -> String {
        let mut s = String::from(
            "<DIDL-Lite xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:upnp=\"urn:schemas-upnp-org:metadata-1-0/upnp/\" \
             xmlns=\"urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/\"><item id=\"0\" parentID=\"0\" restricted=\"1\">",
        );
        let mut put = |tag: &str, role: &str, v: &str| {
            if !v.is_empty() {
                let role = if role.is_empty() { String::new() } else { format!(" role=\"{role}\"") };
                s.push_str(&format!("<{tag}{role}>{}</{tag}>", escape(v)));
            }
        };
        // dc:title 一定要有
        put("dc:title", "", if self.title.is_empty() { "?" } else { &self.title });
        put("upnp:class", "", "object.item.audioItem.musicTrack");
        put("dc:creator", "", self.artists.first().unwrap_or(&self.album_artist));
        // 沒有角色的 artist 只寫一個：好幾個時，有的播放機只顯示最後一個
        put("upnp:artist", "", &self.artists.join(", "));
        put("upnp:artist", "AlbumArtist", &self.album_artist);
        for c in &self.composers {
            put("upnp:author", "Composer", c);
        }
        put("upnp:album", "", &self.album);
        put("upnp:originalTrackNumber", "", &self.number.map(|n| n.to_string()).unwrap_or_default());
        put("upnp:albumArtURI", "", &self.art);
        let mime: String = self.mime.chars().filter(|c| c.is_ascii_alphanumeric() || "/-+.;=".contains(*c)).collect();
        s.push_str(&format!("<res protocolInfo=\"http-get:*:{}:*\"", if mime.is_empty() { "*" } else { &mime }));
        let mut attr = |k: &str, v: Option<String>| {
            if let Some(v) = v {
                s.push_str(&format!(" {k}=\"{v}\""));
            }
        };
        attr("duration", self.seconds.filter(|t| t.is_finite() && *t > 0.0).map(clock));
        attr("size", self.size.map(|n| n.to_string()));
        attr("sampleFrequency", self.rate.map(|n| n.to_string()));
        attr("bitsPerSample", self.bits.map(|n| n.to_string()));
        attr("nrAudioChannels", self.channels.map(|n| n.to_string()));
        s.push_str(&format!(">{}</res></item></DIDL-Lite>", escape(&self.url)));
        s
    }

    /// 讀別人寫的（播放機的清單被別的 App 換掉時，要知道現在是什麼歌）
    pub fn read(didl: &str) -> Result<Track> {
        let root = xml::parse_str(didl.trim())?;
        let it = root.child("item").unwrap_or(&root);
        let all = |tag: &str, want: fn(Option<&str>) -> bool| -> Vec<String> {
            let v = it.children(tag).filter(|n| want(n.attr("role"))).map(|n| n.text.trim().to_owned());
            v.filter(|s| !s.is_empty()).collect()
        };
        let mut artists = all("artist", |r| !r.is_some_and(|r| r.eq_ignore_ascii_case("albumartist")));
        if artists.is_empty() {
            artists = all("creator", |_| true);
        }
        let res = it.children("res").find(|r| r.attr("protocolInfo").is_some_and(|p| p.contains("audio"))).or(it.child("res"));
        let num = |k: &str| res.and_then(|r| r.attr(k)).and_then(|v| v.trim().parse::<u64>().ok());
        Ok(Track {
            url: res.map_or("", |r| r.text.trim()).to_owned(),
            mime: res.and_then(|r| r.attr("protocolInfo")).and_then(|p| p.split(':').nth(2)).filter(|m| *m != "*").unwrap_or_default().to_owned(),
            title: it.get("title").to_owned(),
            artists,
            album_artist: all("artist", |r| r.is_some_and(|r| r.eq_ignore_ascii_case("albumartist"))).into_iter().next().unwrap_or_default(),
            album: it.get("album").to_owned(),
            composers: all("author", |r| r.is_some_and(|r| r.eq_ignore_ascii_case("composer"))),
            art: it.get("albumArtURI").to_owned(),
            seconds: res.and_then(|r| r.attr("duration")).and_then(seconds),
            number: it.get("originalTrackNumber").parse().ok(),
            size: num("size"),
            rate: num("sampleFrequency").and_then(|n| n.try_into().ok()),
            bits: num("bitsPerSample").and_then(|n| n.try_into().ok()),
            channels: num("nrAudioChannels").and_then(|n| n.try_into().ok()),
        })
    }
}

/// `H:MM:SS.mmm`
fn clock(t: f64) -> String {
    let ms = (t * 1000.0).round() as u64;
    format!("{}:{:02}:{:02}.{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

fn seconds(s: &str) -> Option<f64> {
    let mut t = 0.0;
    for p in s.trim().split(':') {
        t = t * 60.0 + p.parse::<f64>().ok().filter(|p| *p >= 0.0)?;
    }
    Some(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song() -> Track {
        Track {
            url: "http://192.168.1.2:9000/f/a b?x=1&y=2".into(),
            mime: "audio/flac".into(),
            title: "<Ａ> & \"B\" 'C'\u{1}\n❤ ]]>".into(),
            artists: vec!["やなぎ なぎ".into(), "A & B".into()],
            album_artist: "V.A.".into(),
            album: "君の知らない物語".into(),
            composers: vec!["ryo".into(), "菅野よう子".into()],
            art: "http://192.168.1.2:9000/c/1.jpg".into(),
            seconds: Some(3725.5),
            number: Some(3),
            size: Some(123_456_789),
            rate: Some(96000),
            bits: Some(24),
            channels: Some(2),
        }
    }

    #[test]
    fn there_and_back() {
        let d = song().didl();
        assert!(d.contains("duration=\"1:02:05.500\""), "{d}");
        assert!(d.contains("protocolInfo=\"http-get:*:audio/flac:*\""));
        assert!(d.contains("<upnp:author role=\"Composer\">菅野よう子</upnp:author>"));
        assert!(!d.contains('\u{1}') && !d.contains('\n'));
        let t = Track::read(&d).unwrap();
        // 控制字元拿掉、換行變空白，演出者合成一個，其他原樣
        let want = Track { title: "<Ａ> & \"B\" 'C' ❤ ]]>".into(), artists: vec!["やなぎ なぎ, A & B".into()], ..song() };
        assert_eq!(t, want);
    }

    #[test]
    fn little_known() {
        let d = Track { url: "http://1.2.3.4/x".into(), seconds: Some(f64::NAN), ..Track::default() }.didl();
        assert!(d.contains("<dc:title>?</dc:title>") && d.contains("http-get:*:*:*") && !d.contains("duration"), "{d}");
        let t = Track::read(&d).unwrap();
        assert_eq!((t.url.as_str(), t.mime.as_str(), t.seconds), ("http://1.2.3.4/x", "", None));
    }

    #[test]
    fn from_others() {
        // 沒有跳脫的 &、別的前綴、好幾個 res、角色大小寫不同
        let t = Track::read(
            "<DIDL-Lite><item><d:title>Rock & Roll</d:title><d:creator>X</d:creator>\
             <u:artist role='albumArtist'>Y</u:artist>\
             <res protocolInfo='http-get:*:image/jpeg:*'>http://h/a.jpg</res>\
             <res protocolInfo='http-get:*:audio/x-flac:DLNA.ORG_PN=1' duration='0:03:04'>http://h/a.flac</res></item></DIDL-Lite>",
        )
        .unwrap();
        assert_eq!((t.title.as_str(), t.album_artist.as_str(), t.url.as_str()), ("Rock & Roll", "Y", "http://h/a.flac"));
        assert_eq!((t.artists.as_slice(), t.mime.as_str(), t.seconds), (&["X".to_owned()][..], "audio/x-flac", Some(184.0)));
        assert!(Track::read("").is_err());
        assert!(Track::read("not xml").is_err());
    }
}
