//! Video downloads: X's own MP4 first, yt-dlp when that is not possible.
//!
//! X keeps every video twice, as one MP4 and as the streamed (HLS) set yt-dlp
//! picks. Both hold the same encode, and FxEmbed already told us where the MP4
//! is, so it is fetched here. One ffmpeg pass then copies the streams untouched
//! and embeds what the yt-dlp command embeds: metadata, thumbnail and English
//! captions, which exist only in the HLS playlist.

use std::{
    io::SeekFrom,
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};

use anyhow::{Context, anyhow, bail};
use futures_util::{StreamExt, future::try_join_all};
use regex::Regex;
use reqwest::{
    Client, Url,
    header::{ACCEPT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, RANGE},
};
use serde_json::Value;
use tokio::{
    fs::{self, File, OpenOptions},
    io::{AsyncSeekExt, AsyncWriteExt, BufWriter},
    time::sleep,
};

use crate::{
    db::Item,
    limiter::{Attempt, check},
    paths,
    tools::{self, TempFile, ToolError},
};

/// Splitting a file speeds up large ones and slows down small ones.
const PARALLEL_FROM: u64 = 40_000_000;
const PARALLEL_PARTS: u64 = 4;
/// Dropped connections in a row, without a byte of progress, before giving up.
const MAX_STALLS: u32 = 4;
const BUFFER: usize = 1 << 18;

static ATTRIBUTE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"([A-Z0-9-]+)=("[^"]*"|[^,]*)"#).expect("valid pattern"));
static LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"https?://\S+").expect("valid pattern"));

#[derive(Debug, PartialEq)]
pub struct Source {
    pub url: String,
    /// HLS master playlist, the only home of captions.
    pub playlist: Option<String>,
}

fn is_type(url: &str, ext: &str) -> bool {
    Url::parse(url).is_ok_and(|u| u.path().to_lowercase().ends_with(ext))
}

/// The best MP4 for a queued video, from the post's stored FxEmbed payload.
///
/// None when there is nothing to fetch directly: posts that came through
/// gallery-dl (private, age-restricted) carry no FxEmbed media block, and
/// broadcasts have no MP4.
pub fn find_source(url: &str, raw: &Value) -> Option<Source> {
    let media = &raw["media"];
    let entries = media["all"].as_array().or_else(|| media["videos"].as_array())?;
    let entry = entries.iter().find(|m| m["url"] == url)?;
    let formats: Vec<(&str, u64)> = entry["formats"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| Some((f["url"].as_str()?, f["bitrate"].as_u64().unwrap_or(0))))
        .collect();
    let best = formats
        .iter()
        .filter(|(url, _)| is_type(url, ".mp4"))
        .max_by_key(|(_, bitrate)| *bitrate)
        .map_or(url, |(url, _)| url);
    is_type(best, ".mp4").then(|| Source {
        url: best.to_owned(),
        playlist: formats
            .iter()
            .find(|(url, _)| is_type(url, ".m3u8"))
            .map(|(url, _)| (*url).to_owned()),
    })
}

/// URI of the English captions in an HLS master playlist.
///
/// X labels them "en", "en-US" or "en-GB"; a plain "en" wins if both exist.
fn english_track(master: &str) -> Option<String> {
    let mut found: Option<(String, String)> = None;
    for line in master.lines().filter_map(|l| l.strip_prefix("#EXT-X-MEDIA:")) {
        let attribute = |name: &str| {
            ATTRIBUTE
                .captures_iter(line)
                .find(|a| &a[1] == name)
                .map(|a| a[2].trim_matches('"').to_owned())
        };
        let language = attribute("LANGUAGE").unwrap_or_default().to_lowercase();
        let english = language == "en" || language.starts_with("en-");
        if attribute("TYPE").as_deref() != Some("SUBTITLES") || !english {
            continue;
        }
        if found.is_none() || language == "en" {
            found = Some((language, attribute("URI")?));
        }
    }
    found.map(|(_, uri)| uri)
}

/// Joins WebVTT segments into one document, without their repeated headers.
fn join_segments(segments: &[String]) -> Option<String> {
    let cues: Vec<String> = segments
        .iter()
        .filter_map(|s| {
            let text = s.replace("\r\n", "\n");
            let (_header, body) = text.split_once("\n\n")?;
            Some(body.trim().to_owned()).filter(|b| !b.is_empty())
        })
        .collect();
    (!cues.is_empty()).then(|| format!("WEBVTT\n\n{}\n", cues.join("\n\n")))
}

/// The fields yt-dlp's --embed-metadata writes, and the exact time of the post:
/// photo libraries sort videos by `creation_time`.
fn tags(item: &Item) -> Vec<(&'static str, String)> {
    let words = LINK.replace_all(&item.text, "");
    let mut title = words.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.chars().count() > 72 {
        title = title.chars().take(69).chain("...".chars()).collect();
    }
    let title = [item.author_name.clone(), title];
    let title: Vec<String> = title.into_iter().filter(|part| !part.is_empty()).collect();
    [
        ("title", title.join(" - ")),
        ("date", paths::date_of(item).unwrap_or_default()),
        ("description", item.text.clone()),
        ("synopsis", item.text.clone()),
        ("artist", item.author_name.clone()),
        ("comment", item.post_url.clone()),
        ("creation_time", paths::time_of(item).map(|at| at.to_rfc3339()).unwrap_or_default()),
    ]
    .into_iter()
    .filter(|(_, value)| !value.is_empty())
    .collect()
}

fn mux_args(
    video: &Path,
    output: &Path,
    item: &Item,
    captions: Option<&Path>,
    thumbnail: Option<&Path>,
) -> Vec<String> {
    let strings = |words: &[&str]| words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
    let text = |path: &Path| path.display().to_string();
    let mut args = strings(&["-nostdin", "-v", "error", "-y", "-i", &text(video)]);
    let mut streams = strings(&["-map", "0:v:0", "-map", "0:a?"]);
    let mut input = 1;
    if let Some(path) = captions {
        args.extend(strings(&["-i", &text(path)]));
        streams.extend(strings(&[
            "-map",
            &input.to_string(),
            "-c:s",
            "mov_text",
            "-metadata:s:s:0",
            "language=eng",
        ]));
        input += 1;
    }
    if let Some(path) = thumbnail {
        args.extend(strings(&["-i", &text(path)]));
        streams.extend(strings(&["-map", &input.to_string(), "-disposition:v:1", "attached_pic"]));
    }
    args.extend(strings(&["-c", "copy"]));
    args.extend(streams);
    for (key, value) in tags(item) {
        args.extend(strings(&["-metadata", &format!("{key}={value}")]));
    }
    args.extend(strings(&["-movflags", "+faststart", "-f", "mp4", &text(output)]));
    args
}

/// The direct route. Whatever it cannot do is an error, and the caller hands
/// the item to yt-dlp.
pub struct Direct<'a> {
    pub client: &'a Client,
    pub ffmpeg: &'a Path,
    /// Wait before resuming a dropped connection, doubled for each stall in a row.
    pub resume_delay: Duration,
}

impl Direct<'_> {
    /// Fetches one video to `path`; nothing is left behind if it fails.
    pub async fn download(&self, source: &Source, item: &Item, path: &Path) -> Result<(), Attempt> {
        // The small requests go first: if X is refusing us, it shows before the
        // big transfer starts, and the caller's back-off repeats only these.
        let (size, captions, thumbnail) = tokio::try_join!(
            self.file_size(&source.url),
            self.captions(source.playlist.as_deref()),
            async { Ok(self.thumbnail(&item.thumbnail_url).await) },
        )?;
        let raw = TempFile::beside(path, ".part");
        self.fetch_file(&source.url, size, raw.path()).await?;

        let captions_file = TempFile::beside(path, ".captions.part");
        let thumbnail_file = TempFile::beside(path, ".thumbnail.part"); // ffmpeg goes by content
        let finished = TempFile::beside(path, ".finished.part");
        if let Some(text) = &captions {
            fs::write(captions_file.path(), text).await?;
        }
        if let Some(image) = &thumbnail {
            fs::write(thumbnail_file.path(), image).await?;
        }
        let args = mux_args(
            raw.path(),
            finished.path(),
            item,
            captions.is_some().then(|| captions_file.path()),
            thumbnail.is_some().then(|| thumbnail_file.path()),
        );
        let output = tools::run(self.ffmpeg, &args).await?;
        if !output.status.success() {
            return Err(anyhow!(
                "ffmpeg stopped with {}: {}",
                output.status,
                tools::text_of(&output).trim()
            )
            .into());
        }
        fs::rename(finished.path(), path).await?;
        Ok(())
    }

    async fn text(&self, url: &str) -> Result<String, Attempt> {
        Ok(String::from_utf8_lossy(&check(self.client.get(url).send().await?)?.bytes().await?)
            .into_owned())
    }

    async fn file_size(&self, url: &str) -> Result<u64, Attempt> {
        let resp = check(self.client.head(url).header(ACCEPT_ENCODING, "identity").send().await?)?;
        resp.headers()
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok()?.parse().ok())
            .filter(|size| *size > 0)
            .ok_or_else(|| anyhow!("the video host did not say how large the file is").into())
    }

    /// English captions as one WebVTT document, or None when there are none.
    async fn captions(&self, playlist: Option<&str>) -> Result<Option<String>, Attempt> {
        let Some(playlist) = playlist else { return Ok(None) };
        let master = match self.text(playlist).await {
            // X drops the playlists of some old posts but keeps their MP4s;
            // yt-dlp would find no captions there either
            Err(Attempt::Fail(e)) => {
                log::warn!("No captions for {playlist}: {e:#}");
                return Ok(None);
            }
            other => other?,
        };
        let Some(uri) = english_track(&master) else { return Ok(None) };
        let base = Url::parse(playlist).context("bad playlist address")?;
        let track = base.join(&uri).context("bad caption address")?;
        let mut segments = Vec::new();
        for line in self.text(track.as_str()).await?.lines().map(str::trim) {
            if !line.is_empty() && !line.starts_with('#') {
                let segment = track.join(line).context("bad caption address")?;
                segments.push(self.text(segment.as_str()).await?);
            }
        }
        Ok(join_segments(&segments))
    }

    /// The poster image, original size if X has it. A missing poster is no
    /// reason to give up on a good video.
    async fn thumbnail(&self, url: &str) -> Option<Vec<u8>> {
        let plain = Url::parse(url).ok()?;
        let mut original = plain.clone();
        original.query_pairs_mut().append_pair("name", "orig");
        for candidate in [original, plain] {
            let image = async {
                let resp = check(self.client.get(candidate.clone()).send().await?)?;
                let kind = resp.headers().get(CONTENT_TYPE).and_then(|v| v.to_str().ok());
                if !kind.is_some_and(|k| k.starts_with("image/")) {
                    return Err(anyhow!("not an image").into());
                }
                Ok::<_, Attempt>(resp.bytes().await?.to_vec())
            };
            match image.await {
                Ok(image) => return Some(image),
                Err(e) => {
                    log::debug!("Thumbnail {candidate} could not be fetched: {:#}", e.into_error())
                }
            }
        }
        log::warn!("No thumbnail embedded, {url} could not be fetched");
        None
    }

    async fn fetch_file(&self, url: &str, size: u64, path: &Path) -> anyhow::Result<()> {
        let parts = if size >= PARALLEL_FROM { PARALLEL_PARTS } else { 1 };
        File::create(path).await?.set_len(size).await?;
        let step = size.div_ceil(parts);
        // One failed part stops the others: they share this future
        try_join_all((0..parts).map(|n| {
            let start = n * step;
            self.fetch_part(url, path, start, (start + step).min(size))
        }))
        .await?;
        Ok(())
    }

    /// Fetches bytes `start..end`, resuming where a dropped connection left off.
    async fn fetch_part(&self, url: &str, path: &Path, start: u64, end: u64) -> anyhow::Result<()> {
        let mut file = OpenOptions::new().write(true).open(path).await?;
        file.seek(SeekFrom::Start(start)).await?;
        let mut file = BufWriter::with_capacity(BUFFER, file);
        let (mut pos, mut stalls) = (start, 0);
        while pos < end {
            let before = pos;
            let problem = match self.transfer(url, &mut file, &mut pos, end).await {
                Ok(()) => (anyhow!("connection closed early"), None),
                Err(Attempt::Retry(e, wait)) => (e, wait),
                Err(Attempt::Fail(e)) => return Err(e),
            };
            if pos >= end {
                break;
            }
            stalls = if pos > before { 0 } else { stalls + 1 };
            if stalls >= MAX_STALLS {
                return Err(problem.0.context(format!("download stalled at byte {pos} of {end}")));
            }
            log::debug!(
                "Connection for {url} ended at byte {pos} of {end} ({:#}); resuming",
                problem.0
            );
            sleep(problem.1.unwrap_or(self.resume_delay * 2u32.pow(stalls))).await;
        }
        file.flush().await?;
        Ok(())
    }

    async fn transfer(
        &self,
        url: &str,
        file: &mut BufWriter<File>,
        pos: &mut u64,
        end: u64,
    ) -> Result<(), Attempt> {
        let request = self
            .client
            .get(url)
            .header(RANGE, format!("bytes={pos}-{}", end - 1))
            .header(ACCEPT_ENCODING, "identity");
        let resp = check(request.send().await?)?;
        if resp.status().as_u16() != 206 {
            return Err(anyhow!("the video host ignored the requested range").into());
        }
        let mut body = resp.bytes_stream();
        while let Some(chunk) = body.next().await {
            let chunk = chunk?;
            if chunk.len() as u64 > end - *pos {
                return Err(anyhow!("the video host sent more than was asked for").into());
            }
            file.write_all(&chunk).await?;
            *pos += chunk.len() as u64;
        }
        Ok(())
    }
}

// --- yt-dlp -------------------------------------------------------------------

/// The fixed command framework:
///
/// ```text
/// yt-dlp --embed-metadata --embed-thumbnail --abort-on-error \
///        -f "bv+ba/b" -t sleep --sub-lang en --embed-subs \
///        --cookies <cookie file> <link>
/// ```
///
/// `-I` selects the n-th video for multi-video posts and `-o` says where to put
/// it; both are required plumbing around the framework, not changes to it.
const FIXED_ARGS: [&str; 10] = [
    "--embed-metadata",
    "--embed-thumbnail",
    "--abort-on-error",
    "-f",
    "bv+ba/b",
    "-t",
    "sleep",
    "--sub-lang",
    "en",
    "--embed-subs",
];

const VIDEO_EXTS: [&str; 5] = ["mp4", "mkv", "webm", "mov", "m4v"];

fn ytdlp_args(item: &Item, output: &Path, cookies: Option<&Path>) -> Vec<String> {
    let mut args: Vec<String> = FIXED_ARGS.map(String::from).to_vec();
    if let Some(cookies) = cookies {
        args.extend(["--cookies".into(), cookies.display().to_string()]);
    }
    // % starts a field in yt-dlp's template language
    let output = output.display().to_string().replace('%', "%%");
    args.extend([
        "-I".into(),
        item.video_number.to_string(),
        "-o".into(),
        format!("{output}.%(ext)s"),
        item.post_url.clone(),
    ]);
    args
}

/// A working folder that is removed together with whatever is left in it.
struct WorkDir(PathBuf);

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Downloads one video with yt-dlp; returns the final file path.
///
/// It works in a folder of its own: yt-dlp skips files that already exist, so
/// "Download again" would otherwise fetch nothing.
pub async fn ytdlp(
    program: &Path,
    item: &Item,
    folder: &Path,
    stem: &str,
    cookies: Option<&Path>,
) -> anyhow::Result<PathBuf> {
    let work = WorkDir(folder.join(format!(".ravenous-{}", item.id)));
    fs::create_dir_all(&work.0).await?;
    let args = ytdlp_args(item, &work.0.join(stem), cookies);
    let command = tools::printable(program, &args);
    log::info!("Running: {command}");
    let output = tools::run(program, &args).await?;
    let text = tools::text_of(&output);
    log::debug!("yt-dlp output for {}:\n{text}", item.post_url);

    let failure = |message: String| ToolError {
        message,
        command: command.clone(),
        exit_code: output.status.code(),
        output: text.clone(),
    };
    if !output.status.success() {
        bail!(failure(format!("yt-dlp stopped with {}", output.status)));
    }
    let mut entries = fs::read_dir(&work.0).await?;
    while let Some(entry) = entries.next_entry().await? {
        let made = entry.path();
        let ext = made.extension().and_then(|e| e.to_str()).unwrap_or_default().to_lowercase();
        if VIDEO_EXTS.contains(&ext.as_str()) {
            let path = folder.join(format!("{stem}.{ext}"));
            fs::rename(&made, &path).await?;
            return Ok(path);
        }
    }
    bail!(failure("yt-dlp reported success but no video file was found".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const MP4: &str = "https://video.twimg.com/amplify_video/1/vid/avc1/1920x1080/top.mp4?tag=14";
    const LOW: &str = "https://video.twimg.com/amplify_video/1/vid/avc1/1920x1080/low.mp4?tag=14";
    const PLAYLIST: &str = "https://video.twimg.com/amplify_video/1/pl/master.m3u8";

    fn payload(url: &str) -> Value {
        json!({"media": {"all": [{"type": "video", "url": url, "formats": [
            {"url": PLAYLIST, "container": "m3u8"},
            {"url": LOW, "bitrate": 832_000, "container": "mp4"},
            {"url": MP4, "bitrate": 10_368_000, "container": "mp4"},
        ]}]}})
    }

    fn item() -> Item {
        Item {
            id: 7,
            author_name: "Someone".into(),
            text: "look at   this https://t.co/abc".into(),
            created_timestamp: 1_393_815_973,
            post_url: "https://x.com/someone/status/55".into(),
            video_number: 2,
            ..Item::default()
        }
    }

    #[test]
    fn the_best_mp4_wins_even_if_the_resolver_suggests_a_smaller_one() {
        let best = Source { url: MP4.into(), playlist: Some(PLAYLIST.into()) };
        assert_eq!(find_source(MP4, &payload(MP4)).as_ref(), Some(&best));
        assert_eq!(find_source(LOW, &payload(LOW)).as_ref(), Some(&best));
    }

    #[test]
    fn unknown_videos_and_streams_are_left_to_ytdlp() {
        for raw in [
            json!({}),
            json!({"source": "gallery-dl", "entries": 3}),
            json!({"media": {"all": [{"type": "video", "url": LOW}]}}),
        ] {
            assert_eq!(find_source(MP4, &raw), None);
        }
        let stream = json!({"media": {"all": [{"url": PLAYLIST, "formats": [{"url": PLAYLIST}]}]}});
        assert_eq!(find_source(PLAYLIST, &stream), None);
    }

    #[test]
    fn english_captions_are_found_under_any_label() {
        for (languages, expected) in [
            (vec!["en-US"], Some("/en-US.m3u8")),
            (vec!["en-GB", "en"], Some("/en.m3u8")),
            (vec!["ja", "en-GB", "en-US"], Some("/en-GB.m3u8")),
            (vec!["ja", "enm"], None),
            (vec![], None),
        ] {
            let master: String = languages
                .iter()
                .map(|l| format!("#EXT-X-MEDIA:TYPE=SUBTITLES,NAME=\"a, b\",URI=\"/{l}.m3u8\",LANGUAGE=\"{l}\"\n"))
                .collect();
            assert_eq!(english_track(&format!("#EXTM3U\n{master}")).as_deref(), expected);
        }
    }

    #[test]
    fn caption_segments_become_one_document() {
        let segments = [
            "WEBVTT\n\n00:00.100 --> 00:00.900\nfirst line\n".to_owned(),
            "WEBVTT\r\n\r\n00:01.000 --> 00:01.900\r\nsecond line\r\n".to_owned(),
            "WEBVTT\n\n".to_owned(),
        ];
        assert_eq!(
            join_segments(&segments).unwrap(),
            "WEBVTT\n\n00:00.100 --> 00:00.900\nfirst line\n\n00:01.000 --> 00:01.900\nsecond line\n"
        );
        assert_eq!(join_segments(&segments[2..]), None);
    }

    #[test]
    fn embedded_details_match_ytdlp() {
        let tags = tags(&item());
        assert_eq!(tags[0], ("title", "Someone - look at this".into()));
        assert_eq!(tags[1], ("date", "20140303".into()));
        assert!(tags.contains(&("comment", "https://x.com/someone/status/55".into())));
        assert!(tags.contains(&("creation_time", "2014-03-03T03:06:13+00:00".into())));
        let long = Item { text: "x".repeat(100), ..Item::default() };
        assert_eq!(super::tags(&long)[0].1, format!("{}...", "x".repeat(69)));
    }

    #[test]
    fn the_fixed_ytdlp_command_is_verbatim() {
        let args = ytdlp_args(&item(), Path::new("/d/50%/1_1"), Some(Path::new("/c/twitter.txt")));
        assert_eq!(
            args.join(" "),
            "--embed-metadata --embed-thumbnail --abort-on-error -f bv+ba/b -t sleep --sub-lang en \
             --embed-subs --cookies /c/twitter.txt -I 2 -o /d/50%%/1_1.%(ext)s \
             https://x.com/someone/status/55"
        );
        assert!(!ytdlp_args(&item(), Path::new("x"), None).contains(&"--cookies".to_owned()));
    }
}
