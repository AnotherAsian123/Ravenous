import io

import pytest
from fastapi.testclient import TestClient

from app import cookies
from app.main import app

TWITTER_COOKIES = (
    "# Netscape HTTP Cookie File\n"
    ".twitter.com\tTRUE\t/\tTRUE\t1893456000\tauth_token\tabc123\n"
    ".x.com\tTRUE\t/\tTRUE\t1893456000\tct0\tdef456\n"
)

YOUTUBE_COOKIES = (
    "# Netscape HTTP Cookie File\n"
    ".youtube.com\tTRUE\t/\tTRUE\t1893456000\tSID\txyz\n"
    ".google.com\tTRUE\t/\tTRUE\t1893456000\tHSID\tqrs\n"
)


@pytest.fixture(autouse=True)
def clean_cookies():
    for slot in cookies.SLOT_DOMAINS:
        cookies.delete_cookie(slot)
    yield
    for slot in cookies.SLOT_DOMAINS:
        cookies.delete_cookie(slot)


def test_save_and_info_roundtrip():
    info = cookies.save_cookie("twitter", TWITTER_COOKIES)
    assert info.present and info.cookie_count == 2
    assert cookies.available_cookie("twitter") is not None


def test_foreign_cookies_are_refused_with_clear_message():
    with pytest.raises(cookies.CookieError, match="YouTube, not Twitter / X"):
        cookies.save_cookie("twitter", YOUTUBE_COOKIES)


def test_unknown_slot_is_refused():
    with pytest.raises(cookies.CookieError, match="unknown cookie slot"):
        cookies.save_cookie("youtube", YOUTUBE_COOKIES)
    with pytest.raises(cookies.CookieError, match="unknown cookie slot"):
        cookies.cookie_path("youtube")


def test_garbage_is_refused():
    with pytest.raises(cookies.CookieError, match="Netscape"):
        cookies.save_cookie("twitter", "this is not a cookie file")
    with pytest.raises(cookies.CookieError, match="no cookies"):
        cookies.save_cookie("twitter", "# only comments\n")


def test_upload_api_and_delete():
    with TestClient(app) as client:
        resp = client.post(
            "/api/cookies/twitter",
            files={"file": ("cookies.txt", io.BytesIO(TWITTER_COOKIES.encode()), "text/plain")},
        )
        assert "cookies saved (2 cookies)" in resp.headers["HX-Trigger"]
        assert "2 cookies" in resp.text

        resp = client.post(
            "/api/cookies/twitter",
            files={"file": ("cookies.txt", io.BytesIO(YOUTUBE_COOKIES.encode()), "text/plain")},
        )
        assert "Cookie upload failed" in resp.headers["HX-Trigger"]
        assert "YouTube" in resp.headers["HX-Trigger"]

        resp = client.delete("/api/cookies/twitter")
        assert "not uploaded" in resp.text
