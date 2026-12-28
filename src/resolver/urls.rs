use std::sync::LazyLock;

use regex::Regex;

/// Every host that serves tweet permalinks, including the fixer domains people
/// paste from Discord. Path is /<handle>/status/<id>, /i/web/status/<id>, or
/// the legacy /statuses/ form; tracking params after the ID are ignored.
///
/// The page counts links with the same pattern before anything is submitted, so
/// keep it to syntax that Rust and JavaScript share.
pub const TWEET_LINK_PATTERN: &str = concat!(
    r"https?://(?:www\.|mobile\.)?",
    r"(?:twitter\.com|x\.com|fxtwitter\.com|vxtwitter\.com|fixupx\.com|fixvx\.com|twittpr\.com)",
    r"/(?:i/web/status|i/status|[A-Za-z0-9_]{1,15}/status(?:es)?)/([0-9]+)",
);

static TWEET_LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!("(?i){TWEET_LINK_PATTERN}")).expect("valid pattern"));

/// All tweet IDs in a paste, in order, deduplicated.
pub fn extract_tweet_ids(text: &str) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for found in TWEET_LINK.captures_iter(text) {
        if !ids.iter().any(|id| *id == found[1]) {
            ids.push(found[1].to_owned());
        }
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::extract_tweet_ids;

    #[test]
    fn all_hosts_and_forms() {
        let text = "
            https://twitter.com/user/status/111
            https://x.com/user/status/222?s=20&t=tracking
            https://mobile.twitter.com/user/status/333
            https://www.x.com/user/statuses/444
            https://fxtwitter.com/user/status/555
            https://vxtwitter.com/user/status/666
            https://fixupx.com/user/status/777
            https://x.com/i/web/status/888";
        assert_eq!(
            extract_tweet_ids(text),
            ["111", "222", "333", "444", "555", "666", "777", "888"]
        );
    }

    #[test]
    fn links_inside_prose_and_duplicates() {
        let text = "see https://x.com/a/status/99 and https://fxtwitter.com/a/status/99 \
                    or https://x.com/a/status/11 so good";
        assert_eq!(extract_tweet_ids(text), ["99", "11"]);
    }

    #[test]
    fn junk_is_ignored() {
        for text in
            ["", "not a link", "https://example.com/user/status/123", "https://x.com/user/profile"]
        {
            assert!(extract_tweet_ids(text).is_empty(), "{text}");
        }
    }
}
