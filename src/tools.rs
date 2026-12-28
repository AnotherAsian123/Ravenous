//! Running the external tools: yt-dlp, gallery-dl and ffmpeg.

use std::{
    fmt,
    path::{Path, PathBuf},
    process::{Output, Stdio},
};

use anyhow::Context;
use tokio::process::Command;

#[derive(Debug)]
pub struct ToolError {
    pub message: String,
    pub command: String,
    pub exit_code: Option<i32>,
    pub output: String,
}

impl fmt::Display for ToolError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ToolError {}

/// The exact command for the logs, cookie path hidden.
pub fn printable(program: &Path, args: &[String]) -> String {
    let mut words = vec![program.display().to_string()];
    let mut hide = false;
    for arg in args {
        words.push(if hide { "<redacted cookie file>".into() } else { arg.clone() });
        hide = arg == "--cookies";
    }
    words.join(" ")
}

/// Runs a tool to the end. It is killed if the app stops waiting for it.
pub async fn run(program: &Path, args: &[String]) -> anyhow::Result<Output> {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .with_context(|| format!("could not run {}", program.display()))
}

/// Standard output, then standard error, as text.
pub fn text_of(output: &Output) -> String {
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    text
}

/// A file that disappears again unless it was renamed to its final place.
pub struct TempFile(PathBuf);

impl TempFile {
    /// `<path><suffix>`, right beside the final file so the rename is instant.
    pub fn beside(path: &Path, suffix: &str) -> Self {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        Self(name.into())
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookie_path_is_hidden_in_the_logged_command() {
        let args = ["-j", "--cookies", "/config/cookies/twitter.txt", "https://x.com"];
        let line = printable(Path::new("gallery-dl"), &args.map(String::from));
        assert_eq!(line, "gallery-dl -j --cookies <redacted cookie file> https://x.com");
    }
}
