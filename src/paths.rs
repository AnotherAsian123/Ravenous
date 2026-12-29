//! Where files go: filename pattern, account folders and custom destinations.

use std::path::{Component, Path, PathBuf};

use anyhow::bail;
use chrono::{DateTime, Utc};

use crate::db::Item;

/// Neutralises everything that is not allowed in a file name on some system,
/// path separators included: the folder is chosen separately, never smuggled
/// in through a name.
fn safe_name(name: &str) -> String {
    name.chars().map(|c| if c < ' ' || r#"<>:"/\|?*"#.contains(c) { '_' } else { c }).collect()
}

/// Fills FILENAME_PATTERN. `{n:02}` pads a token with zeros to that width.
fn render(pattern: &str, value: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = pattern;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let Some(end) = rest.find('}') else { break };
        let (name, format) = rest[1..end].split_once(':').unwrap_or((&rest[1..end], ""));
        match value(name) {
            Some(text) => {
                let width = format.trim_end_matches('d').parse().unwrap_or(0);
                out.push_str(&format!("{text:0>width$}"));
            }
            None => out.push_str(&rest[..=end]), // not a token: leave it as typed
        }
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    safe_name(&out)
}

pub fn file_name(pattern: &str, item: &Item, ext: &str) -> String {
    render(pattern, |token| {
        Some(match token {
            "tweet_id" => item.tweet_id.clone(),
            "n" => item.idx.to_string(),
            "ext" => ext.to_owned(),
            "account" => item.author_handle.clone(),
            "date" => date_of(item).unwrap_or_else(|| "unknown".into()),
            _ => return None,
        })
    })
}

/// The file name without its extension, for videos whose type is not known yet.
pub fn file_stem(pattern: &str, item: &Item) -> String {
    const EXT: &str = "__EXT__";
    let name = file_name(pattern, item, EXT);
    name.strip_suffix(&format!(".{EXT}")).unwrap_or(&name).replace(EXT, "")
}

/// When a post was made, if that is known.
pub fn time_of(item: &Item) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp(item.created_timestamp, 0).filter(|_| item.created_timestamp != 0)
}

/// The day a post was made, as YYYYMMDD.
pub fn date_of(item: &Item) -> Option<String> {
    Some(time_of(item)?.format("%Y%m%d").to_string())
}

/// `folder` inside `base`; anything leading out of it is refused, also through
/// a symlink.
pub fn inside(base: &Path, folder: &str) -> anyhow::Result<PathBuf> {
    let base = base.canonicalize()?;
    let mut target = base.clone();
    let mut escapes = false;
    for part in Path::new(folder.trim()).components() {
        match part {
            Component::Normal(name) => target.push(name),
            Component::CurDir => {}
            Component::ParentDir => escapes |= !target.pop(),
            Component::RootDir | Component::Prefix(_) => escapes = true,
        }
    }
    let existing = target.ancestors().find_map(|p| p.canonicalize().ok());
    if escapes || !target.starts_with(&base) || !existing.is_some_and(|p| p.starts_with(&base)) {
        bail!("destination escapes the downloads folder");
    }
    Ok(target)
}

/// Destination folder: the chosen one, or one folder per account.
pub fn destination(base: &Path, chosen: &str, account: &str) -> anyhow::Result<PathBuf> {
    if !chosen.trim().is_empty() {
        return inside(base, chosen);
    }
    let name = safe_name(account);
    let name = if matches!(name.as_str(), "" | "." | "..") { "unknown" } else { &name };
    Ok(base.canonicalize()?.join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item() -> Item {
        Item {
            tweet_id: "9".into(),
            idx: 2,
            author_handle: "artist".into(),
            created_timestamp: 1_393_815_973,
            ..Item::default()
        }
    }

    #[test]
    fn filename_patterns() {
        for (pattern, expected) in [
            ("{tweet_id}_{n}.{ext}", "9_2.png"),
            ("{account}/{date}_{tweet_id}_{n}.{ext}", "artist_20140303_9_2.png"),
            ("{tweet_id}-{n:02d}.{ext}", "9-02.png"),
            ("{tweet_id}-{n:03}.{ext}", "9-002.png"),
            ("{what}_{n}.{ext}", "{what}_2.png"),
            ("{n}.{ext}{", "2.png{"),
        ] {
            assert_eq!(file_name(pattern, &item(), "png"), expected);
        }
        let undated = Item { created_timestamp: 0, ..item() };
        assert_eq!(file_name("{date}.{ext}", &undated, "jpg"), "unknown.jpg");
        assert_eq!(file_stem("{tweet_id}_{n}.{ext}", &item()), "9_2");
    }

    #[test]
    fn destinations_stay_inside_downloads() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("downloads");
        std::fs::create_dir(&base).unwrap();
        let real = base.canonicalize().unwrap();
        assert_eq!(destination(&base, " ", "someone").unwrap(), real.join("someone"));
        assert_eq!(destination(&base, "", "..").unwrap(), real.join("unknown"));
        assert_eq!(destination(&base, "kpop/loona", "x").unwrap(), real.join("kpop/loona"));
        assert_eq!(destination(&base, "a/../b", "x").unwrap(), real.join("b"));
        for bad in ["../outside", "a/../../b", "/etc"] {
            assert!(destination(&base, bad, "x").is_err(), "{bad}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path(), base.join("link")).unwrap();
            assert!(destination(&base, "link/elsewhere", "x").is_err());
        }
    }
}
