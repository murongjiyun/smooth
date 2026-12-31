//! What is playing, from whichever app plays it.
use crate::image::{self, Pixels};
use crate::Post;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::*;
use windows::Foundation::TypedEventHandler;
use windows::Media::Control::*;
use windows::Storage::Streams::*;
use windows_future::{AsyncStatus, IAsyncOperation};

type Session = GlobalSystemMediaTransportControlsSession;
type Manager = GlobalSystemMediaTransportControlsSessionManager;

#[derive(Clone, Debug)]
pub struct Track {
    pub app: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub cover: Option<Arc<Pixels>>,
    pub playing: bool,
    /// Seconds at the moment `at`.
    pub position: f64,
    pub duration: f64,
    pub at: Instant,
    pub can_next: bool,
    pub can_prev: bool,
    pub can_seek: bool,
    /// Its place among all that offer something to play, and how many these are.
    pub source: Option<usize>,
    pub sources: usize,
}
impl Track {
    pub fn now(&self) -> f64 {
        let p = self.position + if self.playing { self.at.elapsed().as_secs_f64() } else { 0.0 };
        if self.duration > 0.0 {
            p.min(self.duration)
        } else {
            p
        }
    }
}
impl PartialEq for Track {
    fn eq(&self, o: &Self) -> bool {
        let same_cover = match (&self.cover, &o.cover) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (a, b) => a.is_none() && b.is_none(),
        };
        same_cover
            && (&self.app, &self.title, &self.artist, &self.album, self.playing, self.duration, self.can_next, self.can_prev, self.can_seek)
                == (&o.app, &o.title, &o.artist, &o.album, o.playing, o.duration, o.can_next, o.can_prev, o.can_seek)
            && (self.source, self.sources) == (o.source, o.sources)
            && (self.now() - o.now()).abs() < 0.35
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cmd {
    /// Sessions came or went; look again.
    Sessions,
    /// Something about the current one changed.
    Changed,
    /// Title or cover changed.
    Song,
    Toggle,
    Next,
    Prev,
    Seek(f64),
    /// Follow the one in this place.
    Source(usize),
    Players,
    Preview(u64, Button),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Button {
    Previous,
    Play,
    Pause,
    Next,
}

/// Window previews need only the transport state, even for players that are not current.
#[derive(Clone, Debug, PartialEq)]
pub struct Player {
    pub key: u64,
    pub app: String,
    pub playing: bool,
    pub can_play_pause: bool,
    pub can_prev: bool,
    pub can_next: bool,
}

struct Transport {
    key: u64,
    app: String,
    session: Session,
    token: i64,
}
impl Transport {
    fn new(key: u64, session: Session, tx: &Sender<Cmd>) -> Result<Self> {
        let app = session.SourceAppUserModelId()?.to_string();
        let tx = tx.clone();
        let token = session.PlaybackInfoChanged(&TypedEventHandler::new(move |_, _| {
            let _ = tx.send(Cmd::Players);
            Ok(())
        }))?;
        Ok(Self { key, app, session, token })
    }

    fn state(&self) -> Result<Player> {
        let info = self.session.GetPlaybackInfo()?;
        let c = info.Controls()?;
        let playing = info.PlaybackStatus()? == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing;
        Ok(Player {
            key: self.key,
            app: self.app.clone(),
            playing,
            can_play_pause: c.IsPlayPauseToggleEnabled()? || if playing { c.IsPauseEnabled()? } else { c.IsPlayEnabled()? },
            can_prev: c.IsPreviousEnabled()?,
            can_next: c.IsNextEnabled()?,
        })
    }

    fn press(&self, button: Button) -> Result<()> {
        let s = &self.session;
        let info = s.GetPlaybackInfo()?;
        let c = info.Controls()?;
        let playing = info.PlaybackStatus()? == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing;
        match button {
            Button::Previous if c.IsPreviousEnabled()? => {
                s.TrySkipPreviousAsync()?;
            }
            Button::Next if c.IsNextEnabled()? => {
                s.TrySkipNextAsync()?;
            }
            Button::Pause if playing && c.IsPauseEnabled()? => {
                s.TryPauseAsync()?;
            }
            Button::Play if !playing && c.IsPlayEnabled()? => {
                s.TryPlayAsync()?;
            }
            Button::Play | Button::Pause if playing == (button == Button::Pause) && c.IsPlayPauseToggleEnabled()? => {
                s.TryTogglePlayPauseAsync()?;
            }
            _ => {}
        }
        Ok(())
    }
}
impl Drop for Transport {
    fn drop(&mut self) {
        let _ = self.session.RemovePlaybackInfoChanged(self.token);
    }
}

/// What Windows announced since the last look.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct News {
    sessions: bool,
    players: bool,
    song: bool,
}
/// Players announce every change several times over, and Windows does it on threads of its own that are still busy with the session
/// when the first word arrives. So let it finish before asking the same session about it.
const SETTLE: Duration = Duration::from_millis(40);

/// All the news of a moment, up to the first thing the user wants, which does not wait.
fn gather(first: Cmd, rx: &Receiver<Cmd>) -> (News, Option<Cmd>) {
    let (mut news, mut next, until) = (News::default(), first, Instant::now() + SETTLE);
    loop {
        match next {
            Cmd::Sessions => news.sessions = true,
            Cmd::Players => news.players = true,
            Cmd::Song => news.song = true,
            Cmd::Changed => {}
            wish => return (news, Some(wish)),
        }
        match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(c) => next = c,
            Err(_) => return (news, None),
        }
    }
}

/// The answer of a player or of Windows. One that hangs must not keep this thread for ever.
fn answer<T: RuntimeType + 'static>(asked: Result<IAsyncOperation<T>>) -> Result<T> {
    let (asked, until) = (asked?, Instant::now() + Duration::from_secs(3));
    while asked.Status()? == AsyncStatus::Started {
        if Instant::now() > until {
            let _ = asked.Cancel();
            return Err(Error::from_hresult(windows::Win32::Foundation::E_ABORT));
        }
        std::thread::sleep(Duration::from_millis(4));
    }
    asked.GetResults()
}
/// Windows refuses while players come and go. Without another try there would be no music until the next start.
fn manager() -> Option<Manager> {
    [0, 1, 2, 5, 15, 60, 300].into_iter().find_map(|wait| {
        std::thread::sleep(Duration::from_secs(wait));
        answer(Manager::RequestAsync()).ok()
    })
}

const TICKS: f64 = 1e7;

fn cover(r: &IRandomAccessStreamReference) -> Option<Pixels> {
    let s = answer(r.OpenReadAsync()).ok()?;
    let rd = DataReader::CreateDataReader(&s.GetInputStreamAt(0).ok()?).ok()?;
    // Some players do not know the size beforehand, or hand it over in pieces.
    let mut b = vec![];
    loop {
        let (at, n) = (b.len(), answer::<u32>(rd.LoadAsync(1 << 16).and_then(|a| a.cast())).ok()? as usize);
        if n == 0 {
            return image::decode(&b, 400).ok();
        }
        if at + n > 20_000_000 {
            return None;
        }
        b.resize(at + n, 0);
        rd.ReadBytes(&mut b[at..]).ok()?;
    }
}

static QUIET: Mutex<Vec<String>> = Mutex::new(vec![]);
/// These players only come up when no other one plays. `Cmd::Sessions` makes it count at once.
pub fn quiet(players: &[String]) {
    *QUIET.lock().unwrap() = players.to_vec();
}
/// Whose music to follow. Windows says who is `current`; if that is a quiet one, whoever plays comes first, or the one `before`.
fn follow<'a>(current: &'a str, before: &'a str, players: &'a [Player], quiet: &[String]) -> &'a str {
    let loud = |p: &&Player| !quiet.contains(&p.app);
    if !quiet.iter().any(|q| q == current) {
        return current;
    }
    let plays = players.iter().filter(loud).find(|p| p.playing);
    plays.or_else(|| players.iter().filter(loud).find(|p| p.app == before)).map_or(current, |p| &p.app)
}

struct Watch {
    session: Session,
    tokens: [i64; 3],
}
impl Watch {
    fn new(session: Session, tx: &Sender<Cmd>) -> Result<Watch> {
        let send = |c: Cmd| {
            let tx = tx.clone();
            move || {
                let _ = tx.send(c);
                Ok(())
            }
        };
        let (a, b, c) = (send(Cmd::Song), send(Cmd::Changed), send(Cmd::Changed));
        let tokens = [
            session.MediaPropertiesChanged(&TypedEventHandler::new(move |_, _| a()))?,
            session.PlaybackInfoChanged(&TypedEventHandler::new(move |_, _| b()))?,
            session.TimelinePropertiesChanged(&TypedEventHandler::new(move |_, _| c()))?,
        ];
        Ok(Watch { session, tokens })
    }
}
impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.session.RemoveMediaPropertiesChanged(self.tokens[0]);
        let _ = self.session.RemovePlaybackInfoChanged(self.tokens[1]);
        let _ = self.session.RemoveTimelinePropertiesChanged(self.tokens[2]);
    }
}

fn name(s: &Session) -> String {
    s.SourceAppUserModelId().map(|h| h.to_string()).unwrap_or_default()
}
/// The place of a player among all of them. Windows may hand out another object for the same one; then its name tells, if it is
/// the only one of that name. A browser can have several.
fn place<T: PartialEq>(all: &[T], one: &T, app: &str, name: impl Fn(&T) -> String) -> Option<usize> {
    all.iter().position(|x| x == one).or_else(|| {
        let mut same = (0..all.len()).filter(|i| name(&all[*i]) == app);
        same.next().filter(|_| same.next().is_none())
    })
}

struct FallbackClock {
    key: (String, String, String),
    started_at: Instant,
    changed_at: Option<Instant>,
    base_pos: f64,
    base_at: Instant,
    playing: bool,
    duration: f64,
}

impl FallbackClock {
    fn new() -> Self {
        let now = Instant::now();
        Self { key: Default::default(), started_at: now, changed_at: None, base_pos: 0.0, base_at: now, playing: false, duration: 0.0 }
    }

    fn resolve(&mut self, app: &str, title: &str, artist: &str, playing: bool) -> (f64, f64) {
        let now = Instant::now();
        let key = (app.to_string(), title.to_string(), artist.to_string());
        if self.key != key {
            let first = self.key.0.is_empty();
            self.key = key;
            self.started_at = now;
            self.changed_at = if first { None } else { Some(now) };
            self.base_pos = 0.0;
            self.base_at = now;
            self.playing = playing;
            self.duration = 0.0;
        } else if self.playing != playing {
            if self.playing {
                self.base_pos += self.base_at.elapsed().as_secs_f64();
            }
            self.base_at = now;
            self.playing = playing;
        }

        // NetEase Cloud Music (`cloudmusic.exe`) SMTC omits timeline (`end == 0, pos == 0`).
        // If BetterNCM InfLink is writing real-time `[InfLink] [Native]: pos / dur` into `web.log`,
        // use it for exact seek-aware sync; otherwise fall back to our pause-aware local play clock.
        let low = app.to_lowercase();
        if low.contains("cloudmusic") || low.contains("netease") {
            let since_change = self.changed_at.map(|t| t.elapsed().as_secs_f64());
            if let Some((pos, dur)) = read_ncm_inflink(playing, since_change) {
                self.base_pos = pos;
                self.base_at = now;
                self.duration = dur;
                return (pos, dur);
            }
        }

        let pos = self.base_pos + if self.playing { self.base_at.elapsed().as_secs_f64() } else { 0.0 };
        let pos = if self.duration > 0.0 { pos.min(self.duration) } else { pos };
        (pos.max(0.0), self.duration)
    }
}

/// Read the latest `[InfLink] [Native]: <pos> / <dur>` line from `%LOCALAPPDATA%\Netease\CloudMusic\web.log`.
fn read_ncm_inflink(playing: bool, since_change: Option<f64>) -> Option<(f64, f64)> {
    use std::io::{Read, Seek, SeekFrom};
    let local = std::env::var_os("LOCALAPPDATA")?;
    let path = std::path::PathBuf::from(local).join("Netease").join("CloudMusic").join("web.log");
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let take = len.min(8192);
    file.seek(SeekFrom::Start(len - take)).ok()?;
    let mut buf = vec![0u8; take as usize];
    file.read_exact(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);

    let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let now_day_sec = st.wHour as f64 * 3600.0 + st.wMinute as f64 * 60.0 + st.wSecond as f64 + st.wMilliseconds as f64 / 1000.0;

    for line in text.lines().rev() {
        let Some(tag_idx) = line.find("[InfLink]") else { continue };
        let after_tag = &line[tag_idx..];
        let Some(colon) = after_tag.rfind("]: ") else { continue };
        let nums = &after_tag[colon + 3..];
        let end_quote = nums.find('"').unwrap_or(nums.len());
        let Some((pos_s, dur_s)) = nums[..end_quote].split_once('/') else { continue };
        let (Ok(pos), Ok(dur)) = (pos_s.trim().parse::<f64>(), dur_s.trim().parse::<f64>()) else { continue };
        if !pos.is_finite() || !dur.is_finite() || pos < 0.0 || dur <= 10.0 {
            continue;
        }
        // Parse local timestamp `[MMDD/HHMMSS.mmm:`
        let ts = line.strip_prefix('[')?.split(':').next()?;
        let (mmdd, hhmmss) = ts.split_once('/')?;
        if mmdd.len() != 4 || hhmmss.len() < 6 {
            continue;
        }
        let month: u16 = mmdd[0..2].parse().ok()?;
        let day: u16 = mmdd[2..4].parse().ok()?;
        if month != st.wMonth || day != st.wDay {
            continue;
        }
        let hh: f64 = hhmmss[0..2].parse().ok()?;
        let mm: f64 = hhmmss[2..4].parse().ok()?;
        let ss: f64 = hhmmss[4..].parse().ok()?;
        let log_sec = hh * 3600.0 + mm * 60.0 + ss;
        let age = now_day_sec - log_sec;
        let max_age = if playing { 5.0 } else { 300.0 };
        if !(-1.5..=max_age).contains(&age) {
            return None;
        }
        // Avoid adopting the previous track's final log line right after a track switch.
        if let Some(elapsed) = since_change {
            if age > elapsed + 0.15 && pos > 5.0 {
                return None;
            }
        }
        let adjusted = if playing { (pos + age.max(0.0)).min(dur) } else { pos.min(dur) };
        return Some((adjusted.max(0.0), dur));
    }
    None
}

fn read(s: &Session, song: &(String, String, String, Option<Arc<Pixels>>), all: &[Session], clock: &mut FallbackClock) -> Result<(Track, bool)> {
    let i = s.GetPlaybackInfo()?;
    let c = i.Controls()?;
    let t = s.GetTimelineProperties()?;
    let playing = i.PlaybackStatus()? == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing;
    let start = t.StartTime()?.Duration as f64 / TICKS;
    let end = t.EndTime()?.Duration as f64 / TICKS - start;
    // The position is as old as its timestamp says.
    let stamp = t.LastUpdatedTime()?.UniversalTime as f64 / TICKS - 11_644_473_600.0;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
    let age = if playing && stamp > 1e9 { (now - stamp).clamp(0.0, 6.0 * 3600.0) } else { 0.0 };
    let app = name(s);
    let smtc_missing_timeline = end <= 0.0;
    let (position, duration) = if smtc_missing_timeline { clock.resolve(&app, &song.0, &song.1, playing) } else { (((t.Position()?.Duration as f64 / TICKS - start) + age).max(0.0), end.max(0.0)) };
    let track = Track {
        app,
        title: song.0.clone(),
        artist: song.1.clone(),
        album: song.2.clone(),
        cover: song.3.clone(),
        playing,
        position,
        duration,
        at: Instant::now(),
        can_next: c.IsNextEnabled()?,
        can_prev: c.IsPreviousEnabled()?,
        can_seek: c.IsPlaybackPositionEnabled()? && end > 0.0,
        source: place(all, s, &name(s), name),
        sources: all.len(),
    };
    Ok((track, smtc_missing_timeline))
}

pub fn start(post: Post<Option<Track>>, post_players: Post<Vec<Player>>) -> Sender<Cmd> {
    let (tx, rx) = channel();
    let own = tx.clone();
    crate::util::thread("media", move || {
        let Some(m) = manager() else { return };
        let send = own.clone();
        let _ = m.CurrentSessionChanged(&TypedEventHandler::new(move |_, _| {
            let _ = send.send(Cmd::Sessions);
            Ok(())
        }));
        let send = own.clone();
        let _ = m.SessionsChanged(&TypedEventHandler::new(move |_, _| {
            let _ = send.send(Cmd::Sessions);
            Ok(())
        }));
        let mut watch: Option<Watch> = None;
        let mut picked: Option<(Session, String)> = None;
        let mut song = (String::new(), String::new(), String::new(), None);
        // Has a missing cover been asked for a second time?
        let mut again = false;
        let mut last: Option<Track> = None;
        let (mut news, mut wish) = (News { sessions: true, ..Default::default() }, None);
        let mut transports = Vec::new();
        let mut players = Vec::new();
        let mut sequence = 0;
        let mut all: Vec<Session> = vec![];
        let mut clock = FallbackClock::new();
        loop {
            if news.sessions {
                all = m.GetSessions().map(|v| v.into_iter().collect()).unwrap_or_default();
                // Windows also says so when only the current player changes: a session that is still there keeps its key
                // and its subscription. A stale preview click must never control a replacement session.
                let mut old = std::mem::take(&mut transports);
                transports = all
                    .iter()
                    .filter_map(|s| match old.iter().position(|t: &Transport| t.session == *s) {
                        Some(i) => Some(old.swap_remove(i)),
                        None => {
                            sequence += 1;
                            Transport::new(sequence, s.clone(), &own).ok()
                        }
                    })
                    .collect();
            }
            if let Some(Cmd::Preview(key, button)) = wish {
                if let Some(p) = transports.iter().find(|p| p.key == key) {
                    let _ = p.press(button);
                }
            }
            if news.sessions || news.players {
                let next: Vec<_> = transports.iter().filter_map(|p| p.state().ok()).collect();
                if players != next {
                    players = next;
                    post_players(players.clone());
                }
            }
            let other = match wish {
                Some(Cmd::Source(i)) => all.get(i).map(|s| (s.clone(), name(s))),
                _ => None,
            };
            let turn = other.is_some();
            picked = other.or(picked);
            let quiet = QUIET.lock().unwrap().clone();
            if news.sessions || turn || watch.is_none() || news.players && !quiet.is_empty() {
                let of = |app: &str| all.iter().find(|s| name(s) == app).cloned();
                let before = watch.as_ref().map(|w| name(&w.session)).unwrap_or_default();
                let chosen = picked.as_ref().and_then(|(s, app)| Some(all[place(&all, s, app, name)?].clone())).or_else(|| {
                    let current = m.GetCurrentSession().ok()?;
                    let id = name(&current);
                    let app = follow(&id, &before, &players, &quiet);
                    if app == id {
                        Some(current)
                    } else {
                        of(app)
                    }
                });
                // Without news of sessions they are the ones they were, whatever object Windows hands out for them.
                let same = matches!((&watch, &chosen), (Some(w), Some(c)) if w.session == *c || !news.sessions && !turn && name(c) == before);
                if !same {
                    watch = chosen.and_then(|c| Watch::new(c, &own).ok());
                    news.song = true;
                }
            }
            if let Some(w) = &watch {
                let s = &w.session;
                let _ = match wish {
                    Some(Cmd::Toggle) => s.TryTogglePlayPauseAsync().map(|_| ()),
                    Some(Cmd::Next) => s.TrySkipNextAsync().map(|_| ()),
                    Some(Cmd::Prev) => s.TrySkipPreviousAsync().map(|_| ()),
                    Some(Cmd::Seek(t)) => s.TryChangePlaybackPositionAsync((t * TICKS) as i64).map(|_| ()),
                    _ => Ok(()),
                };
                if !(news.song || again || song.0.is_empty()) && song.3.is_none() {
                    (news.song, again) = (true, true);
                }
                if news.song {
                    if let Ok(p) = answer(s.TryGetMediaPropertiesAsync()) {
                        let title = p.Title().map(|t| t.to_string()).unwrap_or_default();
                        let artist = p.Artist().map(|t| t.to_string()).unwrap_or_default();
                        let album = p.AlbumTitle().map(|t| t.to_string()).unwrap_or_default();
                        let new = p.Thumbnail().ok().and_then(|t| cover(&t));
                        // Keep the same picture object when nothing changed, so nothing is redrawn.
                        let keep = song.0 == title && song.1 == artist && song.2 == album && song.3.as_deref() == new.as_ref();
                        if !keep {
                            again &= song.0 == title && song.1 == artist && song.2 == album;
                            song = (title, artist, album, new.map(Arc::new));
                        }
                    }
                }
            } else {
                song = Default::default();
            }
            let read_res = watch.as_ref().and_then(|w| read(&w.session, &song, &all, &mut clock).ok());
            let poll_fallback = read_res.as_ref().is_some_and(|(t, missing)| *missing && t.playing && !t.title.is_empty());
            let now = read_res.map(|(t, _)| t).filter(|t| !t.title.is_empty());
            if now != last {
                last = now.clone();
                post(now);
            }
            (news, wish) = if poll_fallback {
                match rx.recv_timeout(Duration::from_millis(750)) {
                    Ok(c) => gather(c, &rx),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => (News::default(), None),
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
            } else {
                match rx.recv() {
                    Ok(c) => gather(c, &rx),
                    Err(_) => break,
                }
            };
        }
    });
    tx
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_quiet_player_leaves_the_place_to_another() {
        let player = |app: &str, playing| Player { key: 0, app: app.into(), playing, can_play_pause: true, can_prev: true, can_next: true };
        let quiet = ["video".to_string()];
        let both = [player("video", true), player("songs", true)];
        assert_eq!(follow("video", "", &both, &[]), "video");
        assert_eq!(follow("video", "", &both, &quiet), "songs");
        assert_eq!(follow("songs", "", &both, &quiet), "songs");
        // Paused, it stays until something else plays.
        let paused = [player("video", true), player("songs", false), player("radio", false)];
        assert_eq!(follow("video", "songs", &paused, &quiet), "songs");
        assert_eq!(follow("video", "", &paused, &quiet), "video");
    }
    #[test]
    fn a_player_is_found_by_its_name_only_if_that_is_its_own() {
        let name = |s: &(i32, &str)| s.1.to_string();
        let all = [(1, "browser"), (2, "browser"), (3, "songs")];
        assert_eq!(place(&all, &(2, "browser"), "browser", name), Some(1));
        assert_eq!(place(&all, &(7, "songs"), "songs", name), Some(2));
        assert_eq!(place(&all, &(7, "browser"), "browser", name), None);
        assert_eq!(place(&all, &(7, "radio"), "radio", name), None);
    }
    #[test]
    fn news_come_together_and_wishes_at_once() {
        let (tx, rx) = channel();
        [Cmd::Players, Cmd::Changed, Cmd::Song, Cmd::Changed].iter().for_each(|c| tx.send(*c).unwrap());
        assert_eq!(gather(Cmd::Changed, &rx), (News { players: true, song: true, sessions: false }, None));
        [Cmd::Toggle, Cmd::Changed].iter().for_each(|c| tx.send(*c).unwrap());
        assert_eq!(gather(Cmd::Sessions, &rx), (News { sessions: true, ..Default::default() }, Some(Cmd::Toggle)));
        assert_eq!(rx.try_recv(), Ok(Cmd::Changed), "what came later is still there");
    }
}
