from app.resolver import extract_tweet_ids


def test_all_hosts_and_forms():
    text = """
    https://twitter.com/user/status/111
    https://x.com/user/status/222?s=20&t=tracking
    https://mobile.twitter.com/user/status/333
    https://www.x.com/user/statuses/444
    https://fxtwitter.com/user/status/555
    https://vxtwitter.com/user/status/666
    https://fixupx.com/user/status/777
    https://x.com/i/web/status/888
    """
    assert extract_tweet_ids(text) == ["111", "222", "333", "444", "555", "666", "777", "888"]


def test_multi_link_paste_mixed_with_prose():
    text = (
        "check these out https://x.com/a/status/12 and also "
        "https://twitter.com/b/status/34 so good"
    )
    assert extract_tweet_ids(text) == ["12", "34"]


def test_duplicates_collapse_in_order():
    text = "https://x.com/a/status/99 https://fxtwitter.com/a/status/99 https://x.com/a/status/11"
    assert extract_tweet_ids(text) == ["99", "11"]


def test_junk_is_ignored():
    assert extract_tweet_ids("not a link") == []
    assert extract_tweet_ids("") == []
    assert extract_tweet_ids("https://example.com/user/status/123") == []
    assert extract_tweet_ids("https://x.com/user/profile") == []
