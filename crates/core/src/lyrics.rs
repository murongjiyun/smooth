//! The words of a song and when each line (and syllable, when YRC is available) is sung.
use crate::search::encode;
use serde_json::Value;
use std::sync::Arc;

/// One syllable or word span inside a line (from NetEase YRC).
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    /// Seconds from song start.
    pub at: f64,
    /// Span duration in seconds.
    pub duration: f64,
    /// Visual weight (CJK = 2, ASCII = 1) for proportional pixel sweep.
    pub weight: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// Seconds from the start.
    pub at: f64,
    /// Explicit end time in seconds if known (e.g. from YRC), otherwise 0.0.
    pub end: f64,
    /// Empty while nobody sings.
    pub text: String,
    /// Optional syllable-level timings (populated by NetEase YRC).
    pub words: Vec<Word>,
}
impl Line {
    pub fn plain(at: f64, text: impl Into<String>) -> Self {
        Self { at, end: 0.0, text: text.into(), words: vec![] }
    }

    pub fn line_end(&self, next_at: Option<f64>, track_dur: f64) -> f64 {
        let fallback = next_at.unwrap_or(self.at + 4.5);
        let candidate = if self.end > self.at + 0.05 {
            match next_at {
                Some(n) if n > self.at => self.end.min(n),
                _ => self.end,
            }
        } else {
            fallback
        };
        if track_dur > self.at {
            candidate.min(track_dur)
        } else {
            candidate
        }
    }

    /// Piecewise-linear `(time_sec, fraction_0_to_1)` keyframes for progressive highlight.
    /// Uses exact per-syllable YRC timestamps when present, otherwise smooth line-duration sweep.
    pub fn progress_keyframes(&self, next_at: Option<f64>, track_dur: f64) -> Vec<(f64, f32)> {
        let end = self.line_end(next_at, track_dur);
        if end <= self.at + 0.01 {
            return vec![(self.at, 1.0)];
        }
        if self.words.is_empty() {
            return vec![(self.at, 0.0), (end, 1.0)];
        }
        let total: f32 = self.words.iter().map(|w| w.weight).sum::<f32>().max(1.0);
        let mut keys = Vec::with_capacity(self.words.len() * 2 + 2);
        let mut acc = 0.0f32;
        let first_at = self.words[0].at.min(self.at);
        keys.push((first_at, 0.0));
        for w in &self.words {
            let start_frac = (acc / total).clamp(0.0, 1.0);
            let w_start = w.at.max(first_at);
            if keys.last().is_none_or(|&(t, _)| w_start > t + 0.005) {
                keys.push((w_start, start_frac));
            }
            acc += w.weight;
            let end_frac = (acc / total).clamp(0.0, 1.0);
            let w_end = (w_start + w.duration.max(0.02)).min(end);
            if keys.last().is_none_or(|&(t, _)| w_end > t + 0.005) {
                keys.push((w_end, end_frac));
            } else if let Some(last) = keys.last_mut() {
                last.1 = end_frac;
            }
        }
        if keys.last().is_some_and(|&(_, f)| f < 1.0) {
            keys.push((end, 1.0));
        }
        keys
    }

    /// Evaluate the exact sweep fraction `[0.0, 1.0]` at timestamp `now`.
    pub fn fraction_at(&self, now: f64, next_at: Option<f64>, track_dur: f64) -> f32 {
        let keys = self.progress_keyframes(next_at, track_dur);
        eval_keyframes(&keys, now)
    }
}

pub fn eval_keyframes(keys: &[(f64, f32)], now: f64) -> f32 {
    let Some(&(first_t, first_f)) = keys.first() else { return 0.0 };
    if now <= first_t {
        return first_f;
    }
    for pair in keys.windows(2) {
        let ((t0, f0), (t1, f1)) = (pair[0], pair[1]);
        if now <= t1 {
            let span = (t1 - t0).max(1e-6);
            let alpha = ((now - t0) / span).clamp(0.0, 1.0) as f32;
            return (f0 + (f1 - f0) * alpha).clamp(0.0, 1.0);
        }
    }
    keys.last().map_or(1.0, |&(_, f)| f)
}

/// One recording of a song.
#[derive(Clone, Debug, PartialEq)]
pub struct Song {
    pub duration: f64,
    pub lines: Arc<[Line]>,
    /// Lower is better (combines title/artist/album/version/word-sync match quality).
    pub score: f64,
}
impl Song {
    pub fn has_words(&self) -> bool {
        self.lines.iter().any(|l| !l.words.is_empty())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Qq,
    NetEase,
    Kugou,
    LrcLib,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Query {
    pub app: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub id: String,
    pub accesskey: String,
    pub duration: f64,
    pub score: f64,
}

fn char_weight(s: &str) -> f32 {
    let w: f32 = s
        .chars()
        .map(|c| {
            if c.is_ascii() {
                if c.is_whitespace() {
                    0.5
                } else {
                    1.0
                }
            } else {
                2.0
            }
        })
        .sum();
    w.max(0.5)
}

/// Seconds in `mm:ss`, `mm:ss.xx` or `mm:ss:xx`.
fn time(s: &str) -> Option<f64> {
    let (m, rest) = s.split_once(':')?;
    let m: u32 = m.trim().parse().ok()?;
    let s: f64 = rest.trim().replacen(':', ".", 1).parse().ok()?;
    (s.is_finite() && (0.0..60.0).contains(&s)).then_some(m as f64 * 60.0 + s)
}

fn unescape_html(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        if let Some(semi) = after.find(';').filter(|&n| n > 0 && n <= 10) {
            let ent = &after[..semi];
            let decoded = match ent {
                "apos" => Some('\''),
                "quot" => Some('"'),
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "nbsp" => Some(' '),
                _ if ent.starts_with('#') => {
                    let num = &ent[1..];
                    let cp = if let Some(hex) = num.strip_prefix(['x', 'X']) { u32::from_str_radix(hex, 16).ok() } else { num.parse::<u32>().ok() };
                    cp.and_then(char::from_u32)
                }
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Lines like `[01:02.50] words`, with several times in front if they are sung again.
pub fn parse(lrc: &str) -> Vec<Line> {
    let lrc = lrc.strip_prefix('\u{feff}').unwrap_or(lrc);
    let (mut out, mut offset) = (vec![], 0.0);
    for l in lrc.lines() {
        let (mut rest, mut times) = (l.trim(), vec![]);
        while let Some((tag, after)) = rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
            if let Some(t) = time(tag) {
                times.push(t);
            } else if let Some(ms) = tag.strip_prefix("offset:").and_then(|o| o.trim().parse::<i32>().ok()) {
                offset = ms as f64 / 1000.0;
            } else {
                break;
            }
            rest = after.trim_start();
        }
        if !times.is_empty() {
            let text = unescape_html(rest.trim());
            out.extend(times.into_iter().map(|at| Line { at, end: 0.0, text: text.clone(), words: vec![] }));
        }
    }
    // A positive offset means the words come sooner.
    out.iter_mut().for_each(|l| l.at = (l.at - offset).max(0.0));
    out.sort_by(|a, b| a.at.total_cmp(&b.at));
    out
}

/// Parse NetEase YRC word-by-word lyrics: `[lineStartMs,lineDurMs](wordStartMs,wordDurMs,0)text...`
pub fn parse_yrc(yrc: &str) -> Vec<Line> {
    let yrc = yrc.strip_prefix('\u{feff}').unwrap_or(yrc);
    let mut out = vec![];
    for raw in yrc.lines() {
        let l = raw.trim();
        let Some((header, mut rest)) = l.strip_prefix('[').and_then(|r| r.split_once(']')) else { continue };
        let Some((start_s, dur_s)) = header.split_once(',') else { continue };
        let (Ok(start_ms), Ok(dur_ms)) = (start_s.trim().parse::<f64>(), dur_s.trim().parse::<f64>()) else { continue };
        let mut text = String::new();
        let mut words = vec![];
        while let Some(open) = rest.find('(') {
            let after_open = &rest[open + 1..];
            let Some(close) = after_open.find(')') else { break };
            let meta = &after_open[..close];
            let tail = &after_open[close + 1..];
            let next_open = tail.find('(').unwrap_or(tail.len());
            let chunk = unescape_html(&tail[..next_open]);
            rest = &tail[next_open..];

            let mut nums = meta.split(',');
            let (Some(ws), Some(wd)) = (nums.next().and_then(|n| n.trim().parse::<f64>().ok()), nums.next().and_then(|n| n.trim().parse::<f64>().ok())) else {
                continue;
            };
            if !chunk.is_empty() {
                words.push(Word { at: ws / 1000.0, duration: wd / 1000.0, weight: char_weight(&chunk) });
                text.push_str(&chunk);
            }
        }
        let trimmed = text.trim().to_string();
        if !trimmed.is_empty() {
            out.push(Line { at: start_ms / 1000.0, end: (start_ms + dur_ms) / 1000.0, text: trimmed, words });
        }
    }
    out.sort_by(|a, b| a.at.total_cmp(&b.at));
    out
}

/// The title without what shops and video sites add to it.
fn plain(title: &str) -> String {
    const WORDS: [&str; 8] = ["feat", "featuring", "ft", "audio", "áudio", "explicit", "4k", "hd"];
    const BEGINNINGS: [&str; 7] = ["official", "video", "vídeo", "clipe", "lyric", "remaster", "visuali"];
    let extra = |s: &str| s.to_lowercase().split(|c: char| !c.is_alphanumeric()).any(|w| WORDS.contains(&w) || BEGINNINGS.iter().any(|b| w.starts_with(b)));
    let mut t = title.trim().to_string();
    while let Some(open) = t.char_indices().filter(|c| matches!(c.1, '(' | '[')).map(|c| c.0).find(|i| extra(t[*i..].split([')', ']']).next().unwrap_or(""))) {
        let end = t[open..].find([')', ']']).map_or(t.len(), |e| open + e + 1);
        t.replace_range(open..end, "");
    }
    if let Some((song, more)) = t.rsplit_once(" - ") {
        if extra(more) {
            t = song.to_string();
        }
    }
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.is_empty() {
        title.trim().to_string()
    } else {
        t
    }
}

/// Strip parenthetical / bracketed suffixes like `(Live)` or `（现场版）` for broader fallback search.
fn strip_brackets(title: &str) -> String {
    let mut out = String::with_capacity(title.len());
    let mut depth = 0usize;
    for ch in title.chars() {
        match ch {
            '(' | '（' | '[' | '【' => depth += 1,
            ')' | '）' | ']' | '】' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clean_qq_title(raw: &str) -> String {
    // QQ music_search_new_platform often formats f[1] as "晴天 (晴天)" or "不吐不快 (不吐不快)".
    let s = raw.trim();
    if let Some((head, tail)) = s.rsplit_once(" (") {
        if let Some(inner) = tail.strip_suffix(')') {
            if norm(head) == norm(inner) {
                return head.trim().to_string();
            }
        }
    }
    s.to_string()
}

fn clean_artist<'a>(artist: &'a str, album: &str) -> &'a str {
    let a = artist.trim().trim_end_matches(" - Topic").trim_end_matches("VEVO").trim();
    if let Some((head, tail)) = a.split_once(" — ").or_else(|| a.split_once(" - ")) {
        if !album.is_empty() && norm(tail) == norm(album) {
            return head.trim();
        }
    }
    a
}

fn has_cjk(s: &str) -> bool {
    s.chars().any(|c| {
        matches!(
            c as u32,
            0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF
        )
    })
}

fn norm(s: &str) -> String {
    s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect()
}

fn is_live(s: &str) -> bool {
    let l = s.to_lowercase();
    l.contains("live") || l.contains("现场") || l.contains("演唱会") || l.contains("concert")
}

fn is_variant_junk(s: &str) -> bool {
    let l = s.to_lowercase();
    l.contains("伴奏") || l.contains("翻唱") || l.contains("原唱") || l.contains("karaoke") || l.contains("instrumental") || l.contains("dj版") || l.contains("dj ")
}

fn artists_overlap(wanted: &str, candidate: &str) -> bool {
    let parts = |s: &str| -> Vec<String> { s.split(['/', '、', ',', '&', ';', '×']).map(norm).filter(|p| !p.is_empty()).collect() };
    let w = parts(wanted);
    let c = parts(candidate);
    if w.is_empty() || c.is_empty() {
        return false;
    }
    w.iter().any(|a| c.iter().any(|b| a == b || (a.len() >= 2 && b.len() >= 2 && (a.contains(b.as_str()) || b.contains(a.as_str())))))
}

fn score_candidate(q: &Query, title: &str, artist: &str, album: &str, duration: f64) -> Option<f64> {
    if duration < 40.0 || duration > 1200.0 {
        return None;
    }
    let mut score = if q.duration > 0.0 {
        let diff = (duration - q.duration).abs();
        if diff > 3.5 {
            return None;
        }
        diff
    } else {
        0.0
    };

    // Live vs studio consistency (check both title and album since QQ f[1] may omit "(Live)" while album has "演唱会")
    let q_live = is_live(&q.title) || is_live(&q.album);
    let c_live = is_live(title) || is_live(album);
    if q_live != c_live {
        score += 6.0;
    }
    if !is_variant_junk(&q.title) && is_variant_junk(title) {
        score += 8.0;
    }

    // Artist match
    let qa = clean_artist(&q.artist, &q.album);
    if !qa.is_empty() && !artist.is_empty() {
        if artists_overlap(qa, artist) {
            score -= 2.5;
        } else {
            score += 6.0;
        }
    }

    // Title match
    let qt = norm(&plain(&q.title));
    let ct = norm(&plain(title));
    let qt_bare = norm(&strip_brackets(&q.title));
    let ct_bare = norm(&strip_brackets(title));
    if !qt.is_empty() && !ct.is_empty() {
        if qt == ct {
            score -= 2.0;
        } else if !qt_bare.is_empty() && qt_bare == ct_bare {
            score -= 1.5;
        } else if ct.contains(&qt) || qt.contains(&ct) {
            score -= 0.8;
        } else {
            score += 3.0;
        }
    }

    // Album match (breaks ties between multiple Live recordings of the same song!)
    if !q.album.is_empty() && !album.is_empty() {
        let qal = norm(&q.album);
        let cal = norm(album);
        if !qal.is_empty() && !cal.is_empty() {
            if qal == cal || qal.contains(&cal) || cal.contains(&qal) {
                score -= 3.0;
            }
        }
    }

    Some(score)
}

/// Whether this track is worth querying lyrics for.
pub fn queryable(q: &Query) -> bool {
    let artist = clean_artist(&q.artist, &q.album);
    !q.title.trim().is_empty() && !artist.is_empty() && (q.duration <= 0.0 || (40.0..1200.0).contains(&q.duration))
}

/// Provider search order tailored to the active player and track language.
pub fn providers(q: &Query) -> [Provider; 4] {
    let app = q.app.to_lowercase();
    if app.contains("qqmusic") {
        [Provider::Qq, Provider::NetEase, Provider::Kugou, Provider::LrcLib]
    } else if app.contains("cloudmusic") || app.contains("netease") {
        [Provider::NetEase, Provider::Qq, Provider::Kugou, Provider::LrcLib]
    } else if has_cjk(&q.title) || has_cjk(&q.artist) {
        [Provider::NetEase, Provider::Qq, Provider::Kugou, Provider::LrcLib]
    } else {
        [Provider::LrcLib, Provider::NetEase, Provider::Qq, Provider::Kugou]
    }
}

fn clean_pair(q: &Query) -> (String, String) {
    let artist = clean_artist(&q.artist, &q.album);
    let name = |s: &str| s.split_whitespace().collect::<String>().to_lowercase();
    let (artist, title) = q.title.split_once(" - ").filter(|(a, _)| name(a) == name(artist)).unwrap_or((artist, q.title.as_str()));
    (plain(title), artist.trim().to_string())
}

/// Where to ask LRCLIB for a song; `None` for what is hardly one.
pub fn address(title: &str, artist: &str, duration: f64) -> Option<String> {
    let artist = artist.trim().trim_end_matches(" - Topic").trim_end_matches("VEVO").trim();
    if title.trim().is_empty() || artist.is_empty() || duration > 0.0 && !(40.0..1200.0).contains(&duration) {
        return None;
    }
    let name = |s: &str| s.split_whitespace().collect::<String>().to_lowercase();
    let (artist, title) = title.split_once(" - ").filter(|(a, _)| name(a) == name(artist)).unwrap_or((artist, title));
    Some(format!("https://lrclib.net/api/search?track_name={}&artist_name={}", encode(&plain(title)), encode(artist.trim())))
}

/// The recordings in an LRCLIB answer that say when each line is sung.
pub fn songs(json: &str) -> Vec<Song> {
    let v: Value = serde_json::from_str(json).unwrap_or_default();
    let song = |x: &Value| {
        let lines = parse(x["syncedLyrics"].as_str()?);
        (lines.len() > 1).then_some(Song { duration: x["duration"].as_f64()?, lines: lines.into(), score: 0.0 })
    };
    v.as_array().into_iter().flatten().filter_map(song).collect()
}

/// Parse LRCLIB results with full metadata scoring against the playing track.
pub fn lrclib_songs(json: &str, q: &Query) -> Vec<Song> {
    let v: Value = serde_json::from_str(json).unwrap_or_default();
    let mut out: Vec<Song> = v
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| {
            let duration = x["duration"].as_f64()?;
            let title = x["trackName"].as_str().unwrap_or("");
            let artist = x["artistName"].as_str().unwrap_or("");
            let album = x["albumName"].as_str().unwrap_or("");
            let score = score_candidate(q, title, artist, album, duration)?;
            let lines = parse(x["syncedLyrics"].as_str()?);
            (lines.len() > 1).then_some(Song { duration, lines: lines.into(), score })
        })
        .collect();
    out.sort_by(|a, b| a.score.total_cmp(&b.score));
    out
}

/// QQ Music unthrottled search URLs (`music_search_new_platform`, used by BetterLyrics/LDDC/LrcApi).
pub fn qq_search_urls(q: &Query) -> Vec<String> {
    let (title, artist) = clean_pair(q);
    let make = |t: &str| {
        format!(
            "https://c.y.qq.com/soso/fcgi-bin/music_search_new_platform?n=8&p=1&aggr=1&cr=1&loginUin=0&format=json&inCharset=utf8&outCharset=utf-8&notice=0&platform=jqminiframe.json&needNewCode=0&catZhida=0&remoteplace=sizer.newclient.next_song&w={}",
            encode(format!("{t} {artist}").trim())
        )
    };
    let mut out = vec![make(&title)];
    let bare = strip_brackets(&title);
    if !bare.is_empty() && bare != title {
        out.push(make(&bare));
    }
    out
}

pub fn qq_candidates(json: &str, q: &Query) -> Vec<Candidate> {
    let v: Value = serde_json::from_str(json).unwrap_or_default();
    let mut out: Vec<Candidate> = v
        .pointer("/data/song/list")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let f = item["f"].as_str()?;
            let cols: Vec<&str> = f.split('|').collect();
            let mid = cols.get(20).copied().filter(|m| !m.is_empty())?;
            let duration = cols.get(7).and_then(|d| d.parse::<f64>().ok())?;
            let title = clean_qq_title(cols.get(1).copied().or_else(|| item["fsong"].as_str()).unwrap_or(""));
            let artist = cols.get(3).copied().or_else(|| item["fsinger"].as_str()).unwrap_or("");
            let album = cols.get(5).copied().unwrap_or("");
            let score = score_candidate(q, &title, artist, album, duration)?;
            Some(Candidate { id: mid.into(), accesskey: String::new(), duration, score })
        })
        .collect();
    out.sort_by(|a, b| a.score.total_cmp(&b.score));
    out.truncate(3);
    out
}

pub fn qq_lyric_url(mid: &str) -> String {
    format!("https://c.y.qq.com/lyric/fcgi-bin/fcg_query_lyric_new.fcg?songmid={}&format=json&nobase64=1", encode(mid))
}

pub fn qq_lyric(json: &str) -> Option<Vec<Line>> {
    let v: Value = serde_json::from_str(json).ok()?;
    let lrc = v["lyric"].as_str()?;
    let lines = parse(lrc);
    (lines.len() > 1).then_some(lines)
}

/// NetEase Cloud Music search URLs (exact title first, then bracket-stripped fallback).
pub fn netease_search_urls(q: &Query) -> Vec<String> {
    let (title, artist) = clean_pair(q);
    let make = |t: &str| format!("https://music.163.com/api/search/get/web?s={}&type=1&limit=10", encode(format!("{t} {artist}").trim()));
    let mut out = vec![make(&title)];
    let bare = strip_brackets(&title);
    if !bare.is_empty() && bare != title {
        out.push(make(&bare));
    }
    out
}

pub fn netease_candidates(json: &str, q: &Query) -> Vec<Candidate> {
    let v: Value = serde_json::from_str(json).unwrap_or_default();
    let mut out: Vec<Candidate> = v
        .pointer("/result/songs")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let id = s["id"].as_u64()?.to_string();
            let duration = s["duration"].as_f64()? / 1000.0;
            let title = s["name"].as_str().unwrap_or("");
            let artist = s["artists"].as_array().map(|a| a.iter().filter_map(|x| x["name"].as_str()).collect::<Vec<_>>().join("/")).unwrap_or_default();
            let album = s.pointer("/album/name").and_then(Value::as_str).unwrap_or("");
            let score = score_candidate(q, title, &artist, album, duration)?;
            Some(Candidate { id, accesskey: String::new(), duration, score })
        })
        .collect();
    out.sort_by(|a, b| a.score.total_cmp(&b.score));
    out.truncate(3);
    out
}

/// Request both word-by-word YRC (`yv=1`) and standard LRC (`lv=1`) from NetEase.
pub fn netease_lyric_url(id: &str) -> String {
    format!("https://music.163.com/api/song/lyric?id={}&lv=1&yv=1&tv=-1", encode(id))
}

pub fn netease_lyric(json: &str) -> Option<Vec<Line>> {
    let v: Value = serde_json::from_str(json).ok()?;
    if let Some(yrc) = v.pointer("/yrc/lyric").and_then(Value::as_str) {
        let lines = parse_yrc(yrc);
        if lines.len() > 1 {
            return Some(lines);
        }
    }
    let lrc = v.pointer("/lrc/lyric")?.as_str()?;
    let lines = parse(lrc);
    (lines.len() > 1).then_some(lines)
}

/// Kugou direct synced-lyric search URL (Tencent Music catalog, no hash lookup required).
pub fn kugou_search_url(q: &Query) -> String {
    let (title, artist) = clean_pair(q);
    let kw = format!("{artist} - {title}");
    let dur_ms = (q.duration * 1000.0).round() as u64;
    format!("https://krcs.kugou.com/search?ver=1&man=yes&client=mobi&keyword={}&duration={dur_ms}", encode(&kw))
}

pub fn kugou_candidates(json: &str, q: &Query) -> Vec<Candidate> {
    let v: Value = serde_json::from_str(json).unwrap_or_default();
    let mut out: Vec<Candidate> = v
        .get("candidates")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let id = c["id"].as_str().filter(|s| !s.is_empty())?;
            let accesskey = c["accesskey"].as_str().filter(|s| !s.is_empty())?;
            let duration = c["duration"].as_f64()? / 1000.0;
            let title = c["song"].as_str().unwrap_or("");
            let artist = c["singer"].as_str().unwrap_or("");
            let score = score_candidate(q, title, artist, "", duration)?;
            Some(Candidate { id: id.into(), accesskey: accesskey.into(), duration, score })
        })
        .collect();
    out.sort_by(|a, b| a.score.total_cmp(&b.score));
    out.truncate(3);
    out
}

pub fn kugou_lyric_url(id: &str, accesskey: &str) -> String {
    format!("https://lyrics.kugou.com/download?ver=1&client=pc&id={}&accesskey={}&fmt=lrc&charset=utf8", encode(id), encode(accesskey))
}

pub fn kugou_lyric(json: &str) -> Option<Vec<Line>> {
    let v: Value = serde_json::from_str(json).ok()?;
    let b64 = v["content"].as_str()?;
    let bytes = decode_base64(b64)?;
    let lrc = String::from_utf8(bytes).ok()?;
    let lines = parse(&lrc);
    (lines.len() > 1).then_some(lines)
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u8;
    for b in input.bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            b' ' | b'\r' | b'\n' | b'\t' => continue,
            _ => return None,
        };
        buf = (buf << 6) | val as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}

/// The recording that matches what is playing best. In another one the words would come at the wrong time.
pub fn pick(songs: &[Song], duration: f64) -> Option<&Song> {
    if duration <= 0.0 {
        return songs.iter().filter(|s| s.score < 0.0).min_by(|a, b| a.score.total_cmp(&b.score));
    }
    let off = |s: &Song| (s.duration - duration).abs();
    songs.iter().filter(|s| off(s) <= 3.5 && (s.score != 0.0 || off(s) <= 3.0)).min_by(|a, b| (a.score + off(a)).total_cmp(&(b.score + off(b))))
}
/// The line at `t`, unless the first one is still to come.
pub fn line_at(lines: &[Line], t: f64) -> Option<usize> {
    lines.partition_point(|l| l.at <= t).checked_sub(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_lines_in_order() {
        let l = parse("\u{feff}[ar:Somebody]\n[00:12.50] First &apos;hi&apos;\n[01:02.00][00:30:25] Again \n[00:20.00]\nno time\n[99] [00:61.0] odd\n[00:01.5");
        let want = [(12.5, "First 'hi'"), (20.0, ""), (30.25, "Again"), (62.0, "Again")];
        assert_eq!(l, want.map(|(at, text)| Line::plain(at, text)));
        assert_eq!(parse("[offset:500]\n[00:02.00]a\n[00:00.10]b").iter().map(|l| l.at).collect::<Vec<_>>(), [0.0, 1.5]);
        assert_eq!([0.0, 12.5, 29.0, 500.0].map(|t| line_at(&l, t)), [None, Some(0), Some(1), Some(3)]);
    }
    #[test]
    fn parses_netease_yrc_word_by_word() {
        let yrc = "{\"t\":0,\"c\":[]}\n[17800,2000](17800,500,0)任(18300,500,0)何(18800,500,0)密(19300,500,0)友\n[20000,1000](20000,500,0)伴(20500,500,0)侣";
        let lines = parse_yrc(yrc);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "任何密友");
        assert_eq!(lines[0].words.len(), 4);
        assert!((lines[0].fraction_at(18.55, Some(20.0), 200.0) - 0.375).abs() < 0.01);
    }
    #[test]
    fn parses_qq_new_platform_search() {
        let q = Query { app: "QQMusic.exe".into(), title: "晴天".into(), artist: "周杰伦".into(), album: "叶惠美".into(), duration: 269.0 };
        let raw = r#"{"data":{"song":{"list":[{"f":"97773|晴天 (晴天)|4558|周杰伦|8220|叶惠美|2186317|269|9|1|0|0|0|0|0|0|0|0|0|0|0039MnYb0qxYhV|0"}]}}}"#;
        let cands = qq_candidates(raw, &q);
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].id, "0039MnYb0qxYhV");
        assert_eq!(cands[0].duration, 269.0);
    }
    #[test]
    fn takes_the_recording_of_the_same_length() {
        let s = songs(
            r#"[{"duration":200.0,"syncedLyrics":"[00:01.00]a\n[00:02.00]b"},{"duration":203.4,"syncedLyrics":"[00:03.00]c\n[00:04.00]d"},{"duration":201,"syncedLyrics":null},{"duration":201,"syncedLyrics":""}]"#,
        );
        assert_eq!(s.len(), 2);
        assert_eq!([199.0, 202.9, 210.0, 0.0].map(|d| pick(&s, d).map(|s| s.lines[0].text.as_str())), [Some("a"), Some("c"), None, None]);
        assert!(songs("<html>").is_empty());
    }
}
