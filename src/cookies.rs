//! Cookie manager, persisted in /config/cookies.
//!
//! Ravenous only scrapes Twitter/X, so there is a single Twitter cookie file.
//! Uploads are validated as Netscape-format and the cookie domains must belong
//! to Twitter/X; files from other sites (e.g. a YouTube export) are refused
//! with a message naming what they actually are.

use std::{fs, path::PathBuf};

use anyhow::{Context, bail};
use chrono::{DateTime, Local};

const SITES: [(&str, &[&str]); 2] = [
    ("Twitter / X", &["twitter.com", "x.com"]),
    // Recognised for the error message only, never accepted
    ("YouTube", &["youtube.com", "google.com"]),
];

pub struct Cookies {
    dir: PathBuf,
}

pub struct CookieInfo {
    pub count: usize,
    pub uploaded_at: String,
}

/// Cookie domains in a Netscape-format file.
fn domains_in(content: &str) -> anyhow::Result<Vec<String>> {
    let mut domains = Vec::new();
    for line in content.lines().map(str::trim) {
        // "#HttpOnly_" marks a real cookie; any other # starts a comment
        let line = line.strip_prefix("#HttpOnly_").unwrap_or(line);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        // An empty value at the end of a line is lost to trimming
        if !(6..=7).contains(&fields.len()) {
            bail!("that does not look like a Netscape-format cookies.txt export");
        }
        domains.push(fields[0].trim_start_matches('.').to_lowercase());
    }
    if domains.is_empty() {
        bail!("no cookies found in that file");
    }
    Ok(domains)
}

fn detect_site(domains: &[String]) -> Option<&'static str> {
    let belongs = |domain: &str, site: &str| {
        domain == site || domain.strip_suffix(site).is_some_and(|rest| rest.ends_with('.'))
    };
    SITES.iter().find_map(|(label, sites)| {
        domains.iter().any(|d| sites.iter().any(|s| belongs(d, s))).then_some(*label)
    })
}

impl Cookies {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn path(&self) -> PathBuf {
        self.dir.join("twitter.txt")
    }

    /// yt-dlp rewrites the cookie file after each run, so its own timestamp says
    /// when it was last used. This empty marker remembers the upload.
    fn marker(&self) -> PathBuf {
        self.dir.join("twitter.uploaded")
    }

    /// The stored cookie file, if there is one.
    pub fn file(&self) -> Option<PathBuf> {
        Some(self.path()).filter(|p| p.exists())
    }

    pub fn save(&self, content: &str) -> anyhow::Result<CookieInfo> {
        let site = detect_site(&domains_in(content)?).unwrap_or("an unrecognised site");
        if site != SITES[0].0 {
            bail!(
                "those cookies are for {site}, not Twitter / X — export them from x.com while logged in"
            );
        }
        fs::create_dir_all(&self.dir)?;
        let path = self.path();
        let temporary = path.with_extension("new");
        fs::write(&temporary, content)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600))?;
        }
        fs::rename(&temporary, &path)?;
        fs::write(self.marker(), "")?;
        self.info().context("the saved file vanished")
    }

    pub fn delete(&self) -> std::io::Result<()> {
        let _ = fs::remove_file(self.marker());
        match fs::remove_file(self.path()) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    pub fn info(&self) -> Option<CookieInfo> {
        let content = fs::read_to_string(self.path()).ok()?;
        let uploaded = fs::metadata(self.marker())
            .or_else(|_| fs::metadata(self.path()))
            .and_then(|m| m.modified())
            .ok()?;
        Some(CookieInfo {
            count: domains_in(&content).map_or(0, |d| d.len()),
            uploaded_at: DateTime::<Local>::from(uploaded).format("%Y-%m-%d %H:%M").to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TWITTER: &str = "# Netscape HTTP Cookie File\n\
        .twitter.com\tTRUE\t/\tTRUE\t1893456000\tauth_token\tabc123\n\
        #HttpOnly_.x.com\tTRUE\t/\tTRUE\t1893456000\tct0\tdef456\n";
    const YOUTUBE: &str = "# Netscape HTTP Cookie File\n\
        .youtube.com\tTRUE\t/\tTRUE\t1893456000\tSID\txyz\n";

    #[test]
    fn save_info_delete_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let cookies = Cookies::new(dir.path().join("cookies"));
        assert!(cookies.file().is_none() && cookies.info().is_none());
        assert_eq!(cookies.save(TWITTER).unwrap().count, 2);
        assert!(cookies.file().is_some());
        cookies.delete().unwrap();
        cookies.delete().unwrap(); // already gone is fine
        assert!(cookies.info().is_none());
    }

    #[test]
    fn wrong_files_are_refused_with_a_clear_message() {
        let dir = tempfile::tempdir().unwrap();
        let cookies = Cookies::new(dir.path().into());
        for (content, expected) in [
            (YOUTUBE, "YouTube, not Twitter / X"),
            (".notx.com\tTRUE\t/\tTRUE\t1\ta\tb", "unrecognised site"),
            ("this is not a cookie file", "Netscape"),
            ("# only comments\n", "no cookies"),
        ] {
            let error = cookies.save(content).err().unwrap().to_string();
            assert!(error.contains(expected), "{error}");
        }
        assert!(cookies.file().is_none());
    }
}
