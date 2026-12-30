//! Windows 的系統媒體控制：媒體鍵、鎖定畫面與音量旁的曲目資訊。
use rondo_core::desk::{Key, Now};
use std::path::Path;
use windows::core::{Result, HSTRING};
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Media::Playback::MediaPlayer;
use windows::Media::{
    MediaPlaybackStatus, MediaPlaybackType, PlaybackPositionChangeRequestedEventArgs, SystemMediaTransportControls, SystemMediaTransportControlsButton as Button,
    SystemMediaTransportControlsButtonPressedEventArgs, SystemMediaTransportControlsTimelineProperties,
};
use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream, RandomAccessStreamReference};

pub struct Media {
    controls: SystemMediaTransportControls,
    /// 控制項跟著它存在；聲音不經過它
    _owner: MediaPlayer,
    shown: Now,
}

fn span(seconds: f64) -> TimeSpan {
    TimeSpan { Duration: (seconds.max(0.0) * 1e7) as i64 }
}

/// 封面從記憶體給，系統不必有權限讀 Rondo 的資料夾。
fn picture(file: &Path) -> Result<RandomAccessStreamReference> {
    let data = std::fs::read(file).unwrap_or_default();
    let stream = InMemoryRandomAccessStream::new()?;
    let out = DataWriter::CreateDataWriter(&stream)?;
    out.WriteBytes(&data)?;
    out.StoreAsync()?.join()?;
    out.DetachStream()?;
    RandomAccessStreamReference::CreateFromStream(&stream)
}

impl Media {
    pub fn new(press: impl Fn(Key) + Send + Sync + Clone + 'static) -> Result<Self> {
        // 視窗關掉後也要能用，所以不綁在視窗上
        let owner = MediaPlayer::new()?;
        owner.CommandManager()?.SetIsEnabled(false)?;
        let c = owner.SystemMediaTransportControls()?;
        c.SetIsEnabled(false)?;
        c.SetIsPlayEnabled(true)?;
        c.SetIsPauseEnabled(true)?;
        c.SetIsStopEnabled(true)?;
        c.SetIsNextEnabled(true)?;
        c.SetIsPreviousEnabled(true)?;
        let go = press.clone();
        c.ButtonPressed(&TypedEventHandler::<_, SystemMediaTransportControlsButtonPressedEventArgs>::new(move |_, e| {
            match e.ok()?.Button()? {
                Button::Play => go(Key::Play),
                Button::Pause | Button::Stop => go(Key::Pause),
                Button::Next => go(Key::Next),
                Button::Previous => go(Key::Prev),
                _ => {}
            }
            Ok(())
        }))?;
        c.PlaybackPositionChangeRequested(&TypedEventHandler::<_, PlaybackPositionChangeRequestedEventArgs>::new(move |_, e| {
            press(Key::Seek(e.ok()?.RequestedPlaybackPosition()?.Duration as f64 / 1e7));
            Ok(())
        }))?;
        Ok(Self { controls: c, _owner: owner, shown: Now::default() })
    }

    pub fn show(&mut self, now: &Now) -> Result<()> {
        let c = &self.controls;
        if now.id.is_none() {
            c.DisplayUpdater()?.ClearAll()?;
            c.SetIsEnabled(false)?;
            self.shown = Now::default();
            return Ok(());
        }
        let old = &self.shown;
        if (old.id, &old.title, &old.artist, &old.album, &old.cover) != (now.id, &now.title, &now.artist, &now.album, &now.cover) {
            let d = c.DisplayUpdater()?;
            d.ClearAll()?;
            d.SetType(MediaPlaybackType::Music)?;
            let m = d.MusicProperties()?;
            m.SetTitle(&HSTRING::from(&now.title))?;
            m.SetArtist(&HSTRING::from(&now.artist))?;
            m.SetAlbumTitle(&HSTRING::from(&now.album))?;
            // 封面壞了也要顯示曲名
            if let Some(p) = now.cover.as_deref().and_then(|f| picture(f).ok()) {
                d.SetThumbnail(&p)?;
            }
            d.Update()?;
        }
        let t = SystemMediaTransportControlsTimelineProperties::new()?;
        t.SetStartTime(span(0.0))?;
        t.SetMinSeekTime(span(0.0))?;
        t.SetEndTime(span(now.dur))?;
        t.SetMaxSeekTime(span(now.dur))?;
        t.SetPosition(span(now.pos.min(now.dur)))?;
        c.UpdateTimelineProperties(&t)?;
        c.SetPlaybackStatus(if now.playing { MediaPlaybackStatus::Playing } else { MediaPlaybackStatus::Paused })?;
        c.SetIsEnabled(true)?;
        self.shown = now.clone();
        Ok(())
    }
}
