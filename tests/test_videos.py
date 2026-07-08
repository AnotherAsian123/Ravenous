from pathlib import Path

from app.videos import build_command, redact_command


def test_fixed_command_framework_is_verbatim():
    cmd = build_command(
        "https://x.com/user/status/1",
        "/downloads/user/1_1.%(ext)s",
        Path("/config/cookies/twitter.txt"),
    )
    assert Path(cmd[0]).name.lower() in ("yt-dlp", "yt-dlp.exe")
    assert cmd[1:] == [
        "--embed-metadata",
        "--embed-thumbnail",
        "--abort-on-error",
        "-f", "bv+ba/b",
        "-t", "sleep",
        "--sub-lang", "en",
        "--embed-subs",
        "--cookies", str(Path("/config/cookies/twitter.txt")),
        "-I", "1",
        "-o", "/downloads/user/1_1.%(ext)s",
        "https://x.com/user/status/1",
    ]


def test_no_cookie_flag_without_cookie_file():
    cmd = build_command("https://x.com/u/status/2", "out.%(ext)s", None)
    assert "--cookies" not in cmd


def test_multi_video_posts_select_the_right_item():
    cmd = build_command("https://x.com/u/status/3", "out.%(ext)s", None, video_number=2)
    assert cmd[cmd.index("-I") + 1] == "2"


def test_cookie_path_is_redacted_in_logged_command():
    cmd = build_command(
        "https://x.com/u/status/4", "out.%(ext)s", Path("/config/cookies/twitter.txt")
    )
    printable = redact_command(cmd)
    assert "twitter.txt" not in printable
    assert "<redacted cookie file>" in printable
    assert "--embed-metadata" in printable
