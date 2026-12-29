//! Writes a post's date, author and caption into its photos.
//!
//! Photo libraries (Immich, PhotoPrism and the like) sort by the EXIF date and
//! show the EXIF description, and X strips both from everything it serves. The
//! tags go in as a block of their own: the picture stays exactly as X sent it.

use anyhow::{Context, bail};
use chrono::Local;

use crate::{db::Item, paths};

const DESCRIPTION: u16 = 0x010e;
const ARTIST: u16 = 0x013b;
const DETAILS: u16 = 0x8769; // where the second table starts
const TAKEN: u16 = 0x9003;
const TAKEN_OFFSET: u16 = 0x9011;

/// A JPEG block holds 64 KB, less than the longest possible post.
const LONGEST_CAPTION: usize = 60_000;
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

/// The photo with the details of its post, or None if it has EXIF data already:
/// that may say which way up it goes.
pub fn embed(photo: &[u8], item: &Item) -> anyhow::Result<Option<Vec<u8>>> {
    if photo.starts_with(PNG) {
        into_png(photo, &tags(item))
    } else if photo.starts_with(b"\xff\xd8") {
        into_jpeg(photo, &tags(item))
    } else {
        bail!("neither a JPEG nor a PNG file")
    }
}

fn into_jpeg(photo: &[u8], tags: &[u8]) -> anyhow::Result<Option<Vec<u8>>> {
    let (mut at, mut here) = (2, 2);
    // the application blocks at the start, of which a JFIF one must stay first
    while let [0xff, kind @ 0xe0..=0xef, high, low, ..] = photo[here..] {
        let end = here + 2 + usize::from(u16::from_be_bytes([high, low]));
        let block = photo.get(here + 4..end).context("the JPEG file ends too early")?;
        if kind == 0xe1 && block.starts_with(b"Exif\0") {
            return Ok(None);
        }
        if kind == 0xe0 {
            at = end;
        }
        here = end;
    }
    if !matches!(photo[here..], [0xff, 0xc0..=0xfe, ..]) {
        bail!("the JPEG file is damaged");
    }
    let length = u16::try_from(2 + 6 + tags.len())?.to_be_bytes();
    let block = [b"\xff\xe1", &length[..], b"Exif\0\0", tags].concat();
    Ok(Some([&photo[..at], &block, &photo[at..]].concat()))
}

fn into_png(photo: &[u8], tags: &[u8]) -> anyhow::Result<Option<Vec<u8>>> {
    let mut here = PNG.len();
    let mut after_header = None;
    while let Some(start) = photo.get(here..here + 8) {
        let length = u32::from_be_bytes(start[..4].try_into()?) as usize;
        if &start[4..] == b"eXIf" {
            return Ok(None);
        }
        here += 8 + length + 4;
        after_header.get_or_insert(here);
    }
    let at = after_header.filter(|at| *at <= photo.len()).context("the PNG file is damaged")?;
    let body = [b"eXIf", tags].concat();
    let length = u32::try_from(tags.len())?.to_be_bytes();
    let check = crc32fast::hash(&body).to_be_bytes();
    Ok(Some([&photo[..at], &length, &body, &check, &photo[at..]].concat()))
}

/// The EXIF data: two tables of texts, the second one for the date.
fn tags(item: &Item) -> Vec<u8> {
    let caption = &item.text[..item.text.floor_char_boundary(LONGEST_CAPTION)];
    let author = match (item.author_name.as_str(), item.author_handle.as_str()) {
        ("", handle) => format!("@{handle}"),
        (name, handle) => format!("{name} (@{handle})"),
    };
    let mut first = vec![(ARTIST, author)];
    if !caption.is_empty() {
        first.insert(0, (DESCRIPTION, caption.to_owned())); // tables are sorted by tag
    }
    let mut second = Vec::new();
    if let Some(at) = paths::time_of(item) {
        // The clock where the server is, as X shows it to someone living there.
        // With the offset it is still one exact moment.
        let at = at.with_timezone(&Local);
        second.push((TAKEN, at.format("%Y:%m:%d %H:%M:%S").to_string()));
        second.push((TAKEN_OFFSET, at.format("%:z").to_string()));
    }

    let mut out = b"MM\0\x2a\0\0\0\x08".to_vec(); // big-endian, the first table at 8
    table(&mut out, &first, !second.is_empty());
    if !second.is_empty() {
        table(&mut out, &second, false);
    }
    out
}

/// Adds a table of texts. `linked`: with a last entry that points right behind
/// this table, to where the next one goes.
fn table(out: &mut Vec<u8>, texts: &[(u16, String)], linked: bool) {
    const TEXT: u16 = 2;
    const NUMBER: u16 = 4;
    let entries = texts.len() + usize::from(linked);
    let values_at = out.len() + 2 + 12 * entries + 4;
    let mut values = Vec::new();
    out.extend((entries as u16).to_be_bytes());
    let mut entry = |tag: u16, kind: u16, count: usize, value: &[u8]| {
        out.extend(tag.to_be_bytes());
        out.extend(kind.to_be_bytes());
        out.extend((count as u32).to_be_bytes());
        out.extend(value);
    };
    for (tag, text) in texts {
        let mut value = [text.as_bytes(), b"\0"].concat();
        let count = value.len();
        if count <= 4 {
            value.resize(4, 0);
            entry(*tag, TEXT, count, &value); // short ones take the place of their address
        } else {
            entry(*tag, TEXT, count, &((values_at + values.len()) as u32).to_be_bytes());
            value.resize(count.next_multiple_of(2), 0);
            values.extend(value);
        }
    }
    if linked {
        entry(DETAILS, NUMBER, 1, &((values_at + values.len()) as u32).to_be_bytes());
    }
    out.extend([0; 4]); // no more tables of this kind
    out.extend(values);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item() -> Item {
        Item {
            tweet_id: "9".into(),
            author_handle: "artist".into(),
            author_name: "Ártist".into(),
            text: "안녕 & \"hello\" 🎉".into(),
            created_timestamp: 1_393_815_973,
            ..Item::default()
        }
    }

    /// Reads the tags back: every text by its tag, following the link.
    fn read(tags: &[u8]) -> Vec<(u16, String)> {
        let number = |at: usize| u32::from_be_bytes(tags[at..at + 4].try_into().unwrap()) as usize;
        let short = |at: usize| u16::from_be_bytes(tags[at..at + 2].try_into().unwrap());
        assert_eq!(&tags[..4], b"MM\0\x2a");
        let (mut found, mut tables) = (Vec::new(), vec![number(4)]);
        while let Some(table) = tables.pop() {
            for entry in 0..usize::from(short(table)) {
                let at = table + 2 + 12 * entry;
                if short(at) == DETAILS {
                    tables.push(number(at + 8));
                    continue;
                }
                let count = number(at + 4);
                let value = if count <= 4 { at + 8 } else { number(at + 8) };
                let (text, end) = tags[value..value + count].split_at(count - 1);
                assert_eq!(end, [0]);
                found.push((short(at), String::from_utf8(text.into()).unwrap()));
            }
        }
        found
    }

    #[test]
    fn tags_hold_date_author_and_caption() {
        let at = paths::time_of(&item()).unwrap().with_timezone(&Local);
        let expected = [
            (DESCRIPTION, item().text),
            (ARTIST, "Ártist (@artist)".into()),
            (TAKEN, at.format("%Y:%m:%d %H:%M:%S").to_string()),
            (TAKEN_OFFSET, at.format("%:z").to_string()),
        ];
        assert_eq!(read(&tags(&item())), expected);

        let bare = Item { text: "hi".into(), created_timestamp: 0, ..Item::default() };
        assert_eq!(read(&tags(&bare)), [(DESCRIPTION, "hi".into()), (ARTIST, "@".into())]);
        // cut between letters, so the block stays below its limit
        let long = Item { text: "안".repeat(25_000), ..Item::default() };
        assert_eq!(read(&tags(&long))[0].1.len(), 60_000);
    }

    #[test]
    fn a_jpeg_gains_a_block_and_keeps_the_rest() {
        let jfif = b"\xff\xe0\0\x07JFIF\0";
        let rest = b"\xff\xe2\0\x05ICC\xff\xdb\0\x03x and the picture";
        let photo = [b"\xff\xd8", &jfif[..], rest].concat();
        let tagged = embed(&photo, &item()).unwrap().unwrap();
        let start = 2 + jfif.len();
        assert_eq!(tagged[..start], photo[..start]);
        assert_eq!(tagged[start..start + 2], *b"\xff\xe1");
        assert!(tagged.ends_with(rest));
        let length = u16::from_be_bytes([tagged[start + 2], tagged[start + 3]]);
        assert_eq!(start + 2 + usize::from(length) + rest.len(), tagged.len());
        assert_eq!(read(&tagged[start + 10..tagged.len() - rest.len()]).len(), 4);
        assert!(embed(&tagged, &item()).unwrap().is_none(), "never twice");
    }

    #[test]
    fn a_png_gains_a_chunk_and_keeps_the_rest() {
        let header = b"\0\0\0\x0dIHDRthirteen bytecrc!";
        let rest = b"\0\0\0\x02IDATxycrc!\0\0\0\0IENDcrc!";
        let photo = [PNG, header, rest].concat();
        let tagged = embed(&photo, &item()).unwrap().unwrap();
        let start = PNG.len() + header.len();
        assert_eq!(tagged[..start], photo[..start]);
        assert_eq!(tagged[start + 4..start + 8], *b"eXIf");
        assert!(tagged.ends_with(rest));
        assert_eq!(read(&tagged[start + 8..tagged.len() - rest.len() - 4]).len(), 4);
        assert!(embed(&tagged, &item()).unwrap().is_none(), "never twice");
    }

    #[test]
    fn anything_else_is_refused() {
        for bad in [&b""[..], b"RIFF", b"\xff\xd8", b"\xff\xd8\xff\xe0\xff\xff", b"\xff\xd8\0", PNG]
        {
            assert!(embed(bad, &item()).is_err(), "{bad:?}");
        }
    }
}
