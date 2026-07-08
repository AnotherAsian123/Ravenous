from dataclasses import dataclass, field


class ResolverError(Exception):
    """Base resolver failure; the message is safe to summarise to the user."""


class PostNotFound(ResolverError):
    """The post does not exist (or was deleted)."""


class PostUnavailable(ResolverError):
    """The post exists but needs an authenticated session (private / NSFW)."""


class ResolverUnavailable(ResolverError):
    """The resolver service itself failed or returned garbage."""


@dataclass(frozen=True)
class MediaItem:
    kind: str  # "photo" | "video" | "gif" (gifs are MP4s, saved as such)
    url: str  # original-quality direct URL
    ext: str  # true format: jpg / png / webp / mp4
    index: int  # 1-based position within the post
    thumbnail_url: str = ""
    width: int = 0
    height: int = 0
    duration: float = 0.0


@dataclass(frozen=True)
class ResolvedPost:
    tweet_id: str
    url: str
    author_handle: str  # original author — retweets resolve to the original
    author_name: str
    author_id: str
    text: str
    created_at: str
    created_timestamp: int
    possibly_sensitive: bool
    media: tuple[MediaItem, ...]
    reposted_by: str | None = None
    replying_to: str | None = None
    replying_to_status: str | None = None
    raw: dict = field(default_factory=dict, compare=False)
