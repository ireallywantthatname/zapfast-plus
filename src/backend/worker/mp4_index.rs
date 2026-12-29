//! Puts an MP4's index before its media. Many recorders, and ffmpeg unless
//! told otherwise, write the index (`moov`) last. WhatsApp on phones refuses
//! such a video message, saying something is wrong with the file (#1685).

use std::io::{Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};

/// A box's place in the file or in the box around it.
struct Mp4Box {
    kind: [u8; 4],
    /// The whole box, header included.
    span: Range<usize>,
    /// What follows its header.
    body: Range<usize>,
}

/// The same MP4 with its index ahead of its media. Only the index moves, and
/// the offsets in it with the media they point at: nothing is encoded again
/// and the size stays the same. A file already in that order, or one this
/// cannot safely reorder, comes back as it was.
pub(super) fn index_first(mut bytes: Vec<u8>) -> Vec<u8> {
    if let Some((moved, index)) = reordered_index(&bytes) {
        bytes[moved.clone()].rotate_right(index.len());
        bytes[moved.start..moved.start + index.len()].copy_from_slice(&index);
    }
    bytes
}

/// Reorders a file without holding its media in memory. Returns a temporary
/// copy only when the index moved; the caller removes that copy after sending.
pub(super) fn index_first_file(source: &Path, directory: &Path) -> Result<Option<PathBuf>, String> {
    let mut input = std::fs::File::open(source).map_err(|error| error.to_string())?;
    let Some(parts) = file_boxes(&mut input) else {
        return Ok(None);
    };
    let Some(first) = parts.first().filter(|part| &part.kind == b"ftyp") else {
        return Ok(None);
    };
    if parts.iter().any(|part| &part.kind == b"moof") {
        return Ok(None);
    }
    let Some(media) = parts.iter().position(|part| &part.kind == b"mdat") else {
        return Ok(None);
    };
    let mut indexes = parts
        .iter()
        .enumerate()
        .filter(|(_, part)| &part.kind == b"moov");
    let Some((place, moov)) = indexes.next() else {
        return Ok(None);
    };
    if indexes.next().is_some() || place < media {
        return Ok(None);
    }
    let Some(length) = usize::try_from(moov.end - moov.start).ok() else {
        return Ok(None);
    };
    input
        .seek(SeekFrom::Start(moov.start))
        .map_err(|error| error.to_string())?;
    let mut index = vec![0; length];
    input
        .read_exact(&mut index)
        .map_err(|error| error.to_string())?;
    let body = moov.header..length;
    let tables = shift_offsets(&mut index, body, &TO_TABLES, &(first.end..moov.start));
    if !tables.is_some_and(|count| count > 0) {
        return Ok(None);
    }

    std::fs::create_dir_all(directory).map_err(|error| error.to_string())?;
    let mut output = tempfile::Builder::new()
        .prefix("mp4-index-")
        .suffix(".mp4")
        .tempfile_in(directory)
        .map_err(|error| error.to_string())?;
    copy_range(&mut input, &mut output, 0..first.end)?;
    output
        .write_all(&index)
        .map_err(|error| error.to_string())?;
    copy_range(&mut input, &mut output, first.end..moov.start)?;
    copy_range(&mut input, &mut output, moov.end..parts.last().unwrap().end)?;
    output.flush().map_err(|error| error.to_string())?;
    let (_, path) = output.keep().map_err(|error| error.to_string())?;
    Ok(Some(path))
}

struct FileBox {
    kind: [u8; 4],
    start: u64,
    end: u64,
    header: usize,
}

fn file_boxes(input: &mut std::fs::File) -> Option<Vec<FileBox>> {
    let length = input.metadata().ok()?.len();
    let mut parts = Vec::new();
    let mut at = 0;
    while at < length {
        input.seek(SeekFrom::Start(at)).ok()?;
        let mut header = [0; 8];
        input.read_exact(&mut header).ok()?;
        let kind = header[4..8].try_into().ok()?;
        let size = u32::from_be_bytes(header[..4].try_into().ok()?);
        let (head, size) = match size {
            0 if &kind != b"moov" => (8, length - at),
            1 => {
                let mut extended = [0; 8];
                input.read_exact(&mut extended).ok()?;
                (16, u64::from_be_bytes(extended))
            }
            size => (8, u64::from(size)),
        };
        let end = at.checked_add(size)?;
        if size < head as u64 || end > length {
            return None;
        }
        parts.push(FileBox {
            kind,
            start: at,
            end,
            header: head,
        });
        at = end;
    }
    Some(parts)
}

fn copy_range(
    input: &mut std::fs::File,
    output: &mut impl Write,
    range: Range<u64>,
) -> Result<(), String> {
    input
        .seek(SeekFrom::Start(range.start))
        .map_err(|error| error.to_string())?;
    let wanted = range.end - range.start;
    let copied =
        std::io::copy(&mut input.take(wanted), output).map_err(|error| error.to_string())?;
    if copied != wanted {
        return Err("MP4 changed while preparing it".to_owned());
    }
    Ok(())
}

/// The part of the file to turn round, from the end of `ftyp` to the end of
/// the index, and the index as it reads once it is at the front of that part.
fn reordered_index(bytes: &[u8]) -> Option<(Range<usize>, Vec<u8>)> {
    let boxes = boxes(bytes, 0..bytes.len())?;
    let first = boxes.first().filter(|first| &first.kind == b"ftyp")?;
    // A fragmented file places its samples in every fragment instead.
    if boxes.iter().any(|part| &part.kind == b"moof") {
        return None;
    }
    let media = boxes.iter().position(|part| &part.kind == b"mdat")?;
    let mut indexes = boxes.iter().enumerate().filter(|(_, b)| &b.kind == b"moov");
    let (place, moov) = indexes.next()?;
    if indexes.next().is_some() || place < media {
        return None;
    }

    let mut index = bytes[moov.span.clone()].to_vec();
    let body = moov.body.start - moov.span.start..index.len();
    let shifted = first.span.end as u64..moov.span.start as u64;
    let tables = shift_offsets(&mut index, body, &TO_TABLES, &shifted)?;
    // An index without a table it knows, such as a compressed one, still
    // points at where the media was.
    (tables > 0).then_some((first.span.end..moov.span.end, index))
}

/// The boxes from an index down to its offset tables, each inside the one
/// before. Followed only in this order, so a file that nests them without end
/// cannot exhaust the stack.
const TO_TABLES: [&[u8; 4]; 4] = [b"trak", b"mdia", b"minf", b"stbl"];

/// Moves the chunk offsets under `within` that point into `shifted` on by the
/// length of `index`, going down through the boxes of `path`. Returns how many
/// tables it went through, or `None` when an offset cannot be moved.
fn shift_offsets(
    index: &mut [u8],
    within: Range<usize>,
    path: &[&[u8; 4]],
    shifted: &Range<u64>,
) -> Option<usize> {
    let by = index.len() as u64;
    let mut tables = 0;
    for part in boxes(index, within)? {
        if let Some((next, deeper)) = path.split_first()
            && &part.kind == *next
        {
            tables += shift_offsets(index, part.body, deeper, shifted)?;
            continue;
        }
        let width = match &part.kind {
            b"stco" => 4,
            b"co64" => 8,
            // Offsets of encryption data, which no video sent here has.
            b"saio" => return None,
            _ => continue,
        };
        // Version and flags, then the number of entries.
        let table = index.get_mut(part.body)?;
        let count = u32::from_be_bytes(table.get(4..8)?.try_into().ok()?) as usize;
        let entries = table.get_mut(8..)?.get_mut(..count.checked_mul(width)?)?;
        for entry in entries.chunks_exact_mut(width) {
            let offset = entry
                .iter()
                .fold(0, |offset, byte| offset << 8 | u64::from(*byte));
            if !shifted.contains(&offset) {
                continue;
            }
            let offset = offset + by;
            if width == 4 {
                entry.copy_from_slice(&u32::try_from(offset).ok()?.to_be_bytes());
            } else {
                entry.copy_from_slice(&offset.to_be_bytes());
            }
        }
        tables += 1;
    }
    Some(tables)
}

/// The boxes that fill `within`, or `None` when they do not add up.
fn boxes(bytes: &[u8], within: Range<usize>) -> Option<Vec<Mp4Box>> {
    let mut found = Vec::new();
    let mut at = within.start;
    while at < within.end {
        let rest = bytes.get(at..within.end)?;
        let size = u32::from_be_bytes(rest.get(..4)?.try_into().ok()?);
        let kind = rest.get(4..8)?.try_into().ok()?;
        let (header, size) = match size {
            // The last box may leave its size out and run to the end. An index
            // like that could not be followed by the media.
            0 if &kind != b"moov" => (8, rest.len()),
            1 => {
                let size = u64::from_be_bytes(rest.get(8..16)?.try_into().ok()?);
                (16, usize::try_from(size).ok()?)
            }
            size => (8, size as usize),
        };
        if size < header || size > rest.len() {
            return None;
        }
        found.push(Mp4Box {
            kind,
            span: at..at + size,
            body: at + header..at + size,
        });
        at += size;
    }
    Some(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut made = (body.len() as u32 + 8).to_be_bytes().to_vec();
        made.extend_from_slice(kind);
        made.extend_from_slice(body);
        made
    }

    /// An index with one track per table.
    fn index(tables: &[Vec<u8>]) -> Vec<u8> {
        let tracks: Vec<u8> = tables
            .iter()
            .flat_map(|table| {
                let samples = boxed(b"stbl", table);
                boxed(b"trak", &boxed(b"mdia", &boxed(b"minf", &samples)))
            })
            .collect();
        boxed(b"moov", &tracks)
    }

    fn short_table(offsets: &[u32]) -> Vec<u8> {
        let mut body = vec![0; 4];
        body.extend((offsets.len() as u32).to_be_bytes());
        body.extend(offsets.iter().flat_map(|offset| offset.to_be_bytes()));
        boxed(b"stco", &body)
    }

    fn long_table(offsets: &[u64]) -> Vec<u8> {
        let mut body = vec![0; 4];
        body.extend((offsets.len() as u32).to_be_bytes());
        body.extend(offsets.iter().flat_map(|offset| offset.to_be_bytes()));
        boxed(b"co64", &body)
    }

    fn kinds(bytes: &[u8]) -> Vec<[u8; 4]> {
        boxes(bytes, 0..bytes.len())
            .expect("whole boxes")
            .iter()
            .map(|part| part.kind)
            .collect()
    }

    /// Turns an MP4 with its index right after `ftyp` into the one a recorder
    /// writes, with the index at the end.
    fn index_last(bytes: &[u8]) -> Vec<u8> {
        let parts = boxes(bytes, 0..bytes.len()).expect("whole boxes");
        assert_eq!(&parts[1].kind, b"moov");
        let index = parts[1].span.clone();
        let mut made = bytes.to_vec();
        for at in index.clone().filter(|at| bytes[*at..].starts_with(b"stco")) {
            let count = u32::from_be_bytes(bytes[at + 8..at + 12].try_into().unwrap());
            for entry in (0..count as usize).map(|entry| at + 12 + entry * 4) {
                let offset = u32::from_be_bytes(bytes[entry..entry + 4].try_into().unwrap());
                let offset = offset - index.len() as u32;
                made[entry..entry + 4].copy_from_slice(&offset.to_be_bytes());
            }
        }
        made[index.start..].rotate_left(index.len());
        made
    }

    #[test]
    fn a_video_with_its_index_last_is_sent_with_it_first() {
        let original = crate::demo::stock::VIDEO;
        let recorded = index_last(original);
        assert_eq!(kinds(&recorded), [*b"ftyp", *b"free", *b"mdat", *b"moov"]);
        let poster = crate::animation::poster(&recorded).expect("a readable fixture");
        assert!(poster.picture.is_some(), "the fixture's frames decode");

        let sent = index_first(recorded);
        assert!(sent == original, "only the index moves, and its offsets");
    }

    #[test]
    fn a_streamed_video_moves_the_index_without_changing_its_media() {
        let original = crate::demo::stock::VIDEO;
        let recorded = index_last(original);
        let folder = tempfile::tempdir().unwrap();
        let input = folder.path().join("recorded.mp4");
        std::fs::write(&input, recorded).unwrap();
        let output = index_first_file(&input, folder.path())
            .unwrap()
            .expect("index moved");
        assert_eq!(std::fs::read(output).unwrap(), original);
        assert!(index_first_file(&input, folder.path()).unwrap().is_some());
    }

    #[test]
    fn every_offset_still_points_at_its_media() {
        let start = boxed(b"ftyp", b"isom");
        let media = boxed(b"mdat", b"onetwosix");
        let late = boxed(b"mdat", b"end");
        let one = start.len() + 8;
        // The second track also has a chunk after the index, which stays put.
        let size = index(&[short_table(&[0, 0]), long_table(&[0, 0])]).len();
        let end = start.len() + media.len() + size + 8;
        let tables = [
            short_table(&[one as u32, one as u32 + 3]),
            long_table(&[one as u64 + 6, end as u64]),
        ];
        let file = [start, media, index(&tables), late].concat();

        let sent = index_first(file.clone());
        assert_eq!(sent.len(), file.len());
        assert_eq!(kinds(&sent), [*b"ftyp", *b"moov", *b"mdat", *b"mdat"]);
        let place = |media: &[u8]| {
            sent.windows(media.len())
                .position(|window| window == media)
                .expect("the media is kept")
        };
        let tables = [
            short_table(&[place(b"one") as u32, place(b"two") as u32]),
            long_table(&[place(b"six") as u64, place(b"end") as u64]),
        ];
        let moved = index(&tables);
        assert!(sent.windows(moved.len()).any(|window| window == moved));
    }

    #[test]
    fn a_file_that_cannot_be_reordered_goes_as_it_is() {
        let start = boxed(b"ftyp", b"isom");
        let media = boxed(b"mdat", b"media");
        let table = short_table(&[start.len() as u32 + 8]);
        let whole = index(std::slice::from_ref(&table));

        let first = [start.clone(), whole.clone(), media.clone()].concat();
        let fragmented = [
            start.clone(),
            boxed(b"moof", b""),
            media.clone(),
            whole.clone(),
        ]
        .concat();
        let no_media = [start.clone(), whole.clone()].concat();
        let no_index = [start.clone(), media.clone()].concat();
        let two_indexes = [start.clone(), media.clone(), whole.clone(), whole.clone()].concat();
        let compressed = [
            start.clone(),
            media.clone(),
            boxed(b"moov", b"\0\0\0\x08cmov"),
        ]
        .concat();
        let encrypted = {
            let index = index(&[[table, boxed(b"saio", &[0; 8])].concat()]);
            [start.clone(), media.clone(), index].concat()
        };
        let mut cut = [start.clone(), media.clone(), whole.clone()].concat();
        cut.pop();
        // Tracks inside tracks, more than a thread's stack could follow.
        let nested = {
            let depth = 400_000;
            let sizes = (1..=depth).rev().map(|left: u32| left * 8);
            let tracks: Vec<u8> = sizes
                .flat_map(|size| [size.to_be_bytes(), *b"trak"].concat())
                .collect();
            [start.clone(), media.clone(), boxed(b"moov", &tracks)].concat()
        };
        // More entries than the table has room for.
        let mut overfull = [start.clone(), media.clone(), whole].concat();
        let count = overfull.len() - 8;
        overfull[count..count + 4].copy_from_slice(&u32::MAX.to_be_bytes());
        // A 32-bit offset that would no longer fit. The media itself is not
        // there, so ask about the offsets alone.
        let mut full = short_table(&[u32::MAX]);
        let within = 0..full.len();
        assert!(shift_offsets(&mut full, within, &[], &(0..u64::MAX)).is_none());

        for (name, file) in [
            ("already first", first),
            ("fragmented", fragmented),
            ("no media", no_media),
            ("no index", no_index),
            ("two indexes", two_indexes),
            ("compressed index", compressed),
            ("encrypted", encrypted),
            ("cut short", cut),
            ("nested without end", nested),
            ("overfull table", overfull),
            ("not an MP4", b"not an mp4 at all".to_vec()),
            ("empty", Vec::new()),
        ] {
            assert_eq!(index_first(file.clone()), file, "{name}");
        }
    }
}
