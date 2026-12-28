import re

# Every host that serves tweet permalinks, including the fixer domains people
# paste from Discord. Path is /<handle>/status/<id>, /i/web/status/<id>, or
# the legacy /statuses/ form; tracking params after the ID are ignored.
_TWEET_RE = re.compile(
    r"https?://(?:www\.|mobile\.)?"
    r"(?:twitter\.com|x\.com|fxtwitter\.com|vxtwitter\.com|fixupx\.com|fixvx\.com|twittpr\.com)"
    r"/(?:i/web/status|i/status|[A-Za-z0-9_]{1,15}/status(?:es)?)/(\d+)",
    re.IGNORECASE,
)

# The page counts links with the same pattern before anything is submitted, so
# keep it to syntax that Python and JavaScript share.
TWEET_LINK_PATTERN = _TWEET_RE.pattern


def extract_tweet_ids(text: str) -> list[str]:
    """All tweet IDs in a paste, in order, deduplicated."""
    seen: set[str] = set()
    ids: list[str] = []
    for match in _TWEET_RE.finditer(text or ""):
        tweet_id = match.group(1)
        if tweet_id not in seen:
            seen.add(tweet_id)
            ids.append(tweet_id)
    return ids
