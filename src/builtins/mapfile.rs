//! `mapfile` / `readarray`: read lines (or `-d`-delimited records) from a
//! file descriptor into an indexed array.

use super::parse_read_count as parse_count;
use crate::environment::ShellState;
use crate::stream::{RecordReadError, RecordReader};
use crate::variables::{IndexedArray, PackedRecords, MAX_MAPFILE_BYTES, MAX_MAPFILE_RECORDS};
use nix::libc;
use std::os::fd::RawFd;

/// Bash runs the `-C` callback every 5000 lines unless `-c` says otherwise.
const DEFAULT_CALLBACK_QUANTUM: usize = 5000;

const USAGE: &str = "mapfile: usage: mapfile [-d delim] [-n count] [-O origin] [-s count] [-t] [-u fd] [-C callback] [-c quantum] [array]";

fn read_record(reader: &mut RecordReader, delimiter: u8) -> Result<Option<&[u8]>, i32> {
    match reader.next_record_slice(delimiter) {
        Ok(record) => Ok(record),
        Err(RecordReadError::Signal(status)) => Err(status),
        // The initial fd is validated separately. Bash treats a descriptor
        // that cannot be read here, including one closed by a callback, as EOF.
        Err(RecordReadError::Io(error)) if error.raw_os_error() == Some(libc::EBADF) => Ok(None),
        Err(RecordReadError::Io(error)) => {
            eprintln!("jsh: mapfile: read error: {}", super::os_error_text(&error));
            Err(1)
        }
        Err(RecordReadError::Limit) => {
            eprintln!("jsh: mapfile: input exceeds {MAX_MAPFILE_BYTES} bytes");
            Err(1)
        }
    }
}

/// Return the length and count of at most `limit` complete buffered records.
/// The vectorized count handles whole blocks while skipping. For a short
/// request, stop at the requested delimiter without scanning the rest.
fn buffered_prefix(input: &[u8], delimiter: u8, limit: usize) -> (usize, usize) {
    if limit >= 64 {
        let count = memchr::memchr_iter(delimiter, input).count();
        if count <= limit {
            let len = memchr::memrchr(delimiter, input).map_or(0, |last| last + 1);
            return (len, count);
        }
    }
    memchr::memchr_iter(delimiter, input)
        .take(limit)
        .fold((0, 0), |(_, count), end| (end + 1, count + 1))
}

/// Consume only complete records already in the reader. Validate text and
/// check for embedded NULs once per block. The partial tail may end inside
/// a UTF-8 character, so leave it to the ordinary record reader.
fn load_buffered(
    reader: &mut RecordReader,
    array: &mut PackedRecords,
    delimiter: u8,
    trim: bool,
    max_records: Option<usize>,
    stored: &mut usize,
    stored_bytes: &mut usize,
) -> bool {
    let input = reader.buffer();
    let remaining = max_records.unwrap_or(usize::MAX) - *stored;
    let len = if remaining < input.len() {
        buffered_prefix(input, delimiter, remaining).0
    } else {
        memchr::memrchr(delimiter, input).map_or(0, |last| last + 1)
    };
    if len == 0 {
        return true;
    }
    let block = &input[..len];
    // Conservative upper bounds let the ordinary path handle either limit
    // exactly, preserving the prefix assigned before an error.
    if block.len() > MAX_MAPFILE_RECORDS - *stored
        || block.len() > MAX_MAPFILE_BYTES - *stored_bytes
        || (delimiter != 0 && memchr::memchr(0, block).is_some())
    {
        return false;
    }
    let Ok(text) = std::str::from_utf8(block) else {
        return false;
    };
    // A bulk load starts by reading one ordinary record. Ask for a size
    // hint only once, after seeing a substantial, usable block of text.
    if *stored == 1 && max_records.is_none() && block.len() >= 32 * 1024 {
        if let Some(remaining) = reader.remaining_file_bytes() {
            array.reserve_input(remaining);
        }
    }
    let remove = usize::from(trim || delimiter == 0);
    array.push_block(text, delimiter);
    *stored_bytes += block.len() - remove * (array.len() - *stored);
    *stored = array.len();
    reader.consume(len);
    true
}

pub(super) fn builtin_mapfile(name: &str, args: &[String], state: &mut ShellState) -> i32 {
    let mut delimiter = b'\n';
    let mut max_records: Option<usize> = None;
    let mut origin = None;
    let mut skip = 0usize;
    let mut trim = false;
    let mut fd: RawFd = 0;
    let mut callback: Option<String> = None;
    let mut quantum = DEFAULT_CALLBACK_QUANTUM;
    let mut index = 0;
    while let Some(arg) = args.get(index) {
        if arg == "--help" {
            super::builtin_help(&[name.to_owned()], state);
            return 2;
        }
        if arg == "--" {
            index += 1;
            break;
        }
        let Some(flags) = arg.strip_prefix('-').filter(|flags| !flags.is_empty()) else {
            break;
        };
        index += 1;
        for (at, flag) in flags.char_indices() {
            if flag == 't' {
                trim = true;
                continue;
            }
            if !matches!(flag, 'd' | 'n' | 'O' | 's' | 'u' | 'C' | 'c') {
                eprintln!("jsh: {name}: -{flag}: invalid option");
                eprintln!("{USAGE}");
                return 2;
            }
            // The option's value is the rest of this word, or the next word.
            let attached = &arg[1 + at + flag.len_utf8()..];
            let value = if !attached.is_empty() {
                attached
            } else if let Some(next) = args.get(index) {
                index += 1;
                next.as_str()
            } else {
                eprintln!("jsh: {name}: -{flag}: option requires an argument");
                eprintln!("{USAGE}");
                return 2;
            };
            match flag {
                // `-d ''` reads NUL-terminated records.
                'd' => delimiter = value.bytes().next().unwrap_or(0),
                'n' => match parse_count(value) {
                    Some(0) => max_records = None,
                    Some(count) => max_records = Some(count as usize),
                    None => {
                        eprintln!("jsh: {name}: {value}: invalid line count");
                        return 1;
                    }
                },
                'O' => match parse_count(value) {
                    Some(start) => origin = Some(start),
                    None => {
                        eprintln!("jsh: {name}: {value}: invalid array origin");
                        return 1;
                    }
                },
                's' => match parse_count(value) {
                    Some(count) => skip = count as usize,
                    None => {
                        eprintln!("jsh: {name}: {value}: invalid line count");
                        return 1;
                    }
                },
                'u' => match parse_count(value).and_then(|n| RawFd::try_from(n).ok()) {
                    Some(number) => fd = number,
                    _ => {
                        eprintln!("jsh: {name}: {value}: invalid file descriptor specification");
                        return 1;
                    }
                },
                'C' => callback = Some(value.to_owned()),
                _ => match parse_count(value) {
                    Some(count) if count > 0 => quantum = count as usize,
                    _ => {
                        eprintln!("jsh: {name}: {value}: invalid callback quantum");
                        return 1;
                    }
                },
            }
            break;
        }
    }
    // Bash ignores operands after the array name.
    let array = args.get(index).map_or("MAPFILE", String::as_str);
    // SAFETY: F_GETFD only queries the descriptor's flags.
    if unsafe { libc::fcntl(fd, libc::F_GETFD) } < 0 {
        let error = std::io::Error::last_os_error();
        eprintln!(
            "jsh: {name}: {fd}: invalid file descriptor: {}",
            super::os_error_text(&error)
        );
        return 1;
    }

    // Check before consuming input. Even with -O and empty input Bash
    // creates the indexed array, preserving existing elements.
    let array = match super::read_array_target(name, array, state) {
        Ok(array) => array,
        Err(status) => return status,
    };
    if origin.is_none() {
        state.set_array(&array, Vec::new());
    } else if !state.is_array(&array) {
        state.append_array(&array, Vec::new());
    }
    let origin = origin.unwrap_or(0);
    let read_ahead = callback.is_none() && max_records.is_none();
    let mut reader = RecordReader::new(fd, read_ahead, MAX_MAPFILE_BYTES);
    while skip != 0 {
        match read_record(&mut reader, delimiter) {
            Ok(Some(_)) => {}
            Ok(None) => return 0,
            Err(code) => return code,
        }
        skip -= 1;
        if skip != 0 && !reader.buffer().is_empty() {
            let (bytes, records) = buffered_prefix(reader.buffer(), delimiter, skip);
            reader.consume(bytes);
            skip -= records;
        }
    }
    let mut status = 0;
    let mut stored = 0usize;
    let mut stored_bytes = 0usize;
    // The same reader drives bulk and incremental assignment. On an error
    // keep the records already consumed, including on the bulk path.
    let mut batch = delimiter.is_ascii();
    // Dense loads consume all their records here so split, counted and
    // unterminated records can also be copied directly from the reader.
    let mut next_line = |reader: &mut RecordReader, mut bulk: Option<&mut PackedRecords>| loop {
        if let Some(target) = bulk.as_deref_mut().filter(|_| batch) {
            // Do not repeatedly scan the same block after falling back.
            batch = load_buffered(
                reader,
                target,
                delimiter,
                trim,
                max_records,
                &mut stored,
                &mut stored_bytes,
            );
        }
        if max_records.is_some_and(|max| stored >= max) {
            return None;
        }
        let mut record = match read_record(reader, delimiter) {
            Ok(Some(record)) => record,
            Ok(None) => return None,
            Err(code) => {
                status = code;
                return None;
            }
        };
        if stored >= MAX_MAPFILE_RECORDS {
            eprintln!("jsh: {name}: input exceeds {MAX_MAPFILE_RECORDS} records");
            status = 1;
            return None;
        }
        // A NUL terminates the shell string even without -t. Trim before
        // copying so an empty record requires no allocation.
        if let Some(end) = memchr::memchr(0, record) {
            record = &record[..end];
        } else if trim && record.last() == Some(&delimiter) {
            record = &record[..record.len() - 1];
        }
        let remaining = MAX_MAPFILE_BYTES - stored_bytes;
        if let Some(target) = bulk.as_deref_mut() {
            let added = match std::str::from_utf8(record) {
                Ok(text) if text.len() <= remaining => {
                    target.push(text);
                    Some(text.len())
                }
                Ok(_) => None,
                Err(_) => target.push_lossy(record, remaining),
            };
            if let Some(len) = added {
                stored_bytes += len;
                stored += 1;
                continue;
            }
        } else {
            let line = String::from_utf8_lossy(record);
            if line.len() <= remaining {
                let index = origin.wrapping_add(stored as u32);
                stored_bytes += line.len();
                stored += 1;
                return Some((index, stored, line.into_owned()));
            }
        }
        eprintln!("jsh: {name}: input exceeds {MAX_MAPFILE_BYTES} bytes");
        status = 1;
        return None;
    };
    if callback.is_none()
        && state.try_load_records(&array, |target| {
            // Only a nonzero origin can wrap back to zero under the record cap.
            if origin != 0 {
                target.load_sparse(
                    std::iter::from_fn(|| next_line(&mut reader, None))
                        .map(|(index, _, line)| (i64::from(index), line)),
                );
            } else {
                let mut records = PackedRecords::new(delimiter, trim);
                let row = next_line(&mut reader, Some(&mut records));
                debug_assert!(row.is_none());
                *target = IndexedArray::from_records(records);
            }
        })
    {
        return status;
    }
    while let Some((next_index, stored, line)) = next_line(&mut reader, None) {
        // The callback sees the index about to be assigned and the line,
        // before the assignment, exactly as bash evaluates it.
        if let Some(callback) = &callback {
            if stored.is_multiple_of(quantum) {
                let command = format!(
                    "{callback} {next_index} {}",
                    crate::parser::unparse::single_quote(&line)
                );
                if let Ok(program) = crate::parser::parse(&command) {
                    // Return unread file data so the callback can read or
                    // replace the descriptor. Pipes with callbacks use no
                    // read-ahead, so unread data is already in the pipe.
                    drop(reader);
                    crate::executor::execute_program(&program, state);
                    reader = RecordReader::new(fd, read_ahead, MAX_MAPFILE_BYTES);
                }
            }
        }
        if !state.assign_record(&array, next_index, line) {
            return 1;
        }
    }
    status
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn records(input: &[u8], delimiter: u8) -> Vec<Vec<u8>> {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(input).unwrap();
        use std::io::Seek;
        file.rewind().unwrap();
        use std::os::fd::AsRawFd;
        let mut reader = RecordReader::new(file.as_raw_fd(), true, MAX_MAPFILE_BYTES);
        let mut out = Vec::new();
        while let Some(record) = reader.next_record(delimiter).unwrap() {
            out.push(record);
        }
        out
    }

    #[test]
    fn records_keep_delimiters_and_a_final_partial_line() {
        assert_eq!(
            records(b"a\nb\nc", b'\n'),
            [b"a\n".to_vec(), b"b\n".to_vec(), b"c".to_vec()]
        );
        assert_eq!(records(b"x\0y\0", 0), [b"x\0".to_vec(), b"y\0".to_vec()]);
        assert!(records(b"", b'\n').is_empty());
    }

    #[test]
    fn records_span_block_boundaries() {
        let mut input = vec![b'x'; 100_000];
        input.push(b'\n');
        input.extend_from_slice(b"tail\n");
        let got = records(&input, b'\n');
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].len(), 100_001);
        assert_eq!(got[1], b"tail\n");
    }

    #[test]
    fn retained_records_cover_file_growth_boundaries_and_binary_tails() {
        use std::io::Seek;
        use std::os::fd::AsRawFd;
        let mut state = ShellState::new(false);
        for (suffix, expected) in [
            (b"last:".as_slice(), vec!["last:"]),
            (b"last", vec!["last"]),
            (b"a\0bad:\0also bad:last", vec!["a", "", "last"]),
        ] {
            let mut file = tempfile::tempfile().unwrap();
            file.write_all(b"skip:").unwrap();
            file.write_all(&b"line::".repeat(20_000)).unwrap();
            file.write_all(suffix).unwrap();
            file.rewind().unwrap();
            let args = [
                "-s1".into(),
                "-d:".into(),
                "-u".into(),
                file.as_raw_fd().to_string(),
                "rows".into(),
            ];
            assert_eq!(builtin_mapfile("mapfile", &args, &mut state), 0);
            assert_eq!(state.array_length("rows"), 40_000 + expected.len());
            assert_eq!(
                state.get_array_element("rows", "0").as_deref(),
                Some("line:")
            );
            assert_eq!(
                state.get_array_element("rows", "39999").as_deref(),
                Some(":")
            );
            for (i, value) in expected.iter().enumerate() {
                assert_eq!(
                    state
                        .get_array_element("rows", &(40_000 + i).to_string())
                        .as_deref(),
                    Some(*value)
                );
            }
        }
    }

    #[test]
    fn stopping_early_rewinds_a_seekable_descriptor() {
        use std::io::{Read, Seek};
        use std::os::fd::AsRawFd;
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"one\ntwo\nthree\n").unwrap();
        file.rewind().unwrap();
        let mut reader = RecordReader::new(file.as_raw_fd(), false, MAX_MAPFILE_BYTES);
        assert_eq!(reader.next_record(b'\n').unwrap().unwrap(), b"one\n");
        drop(reader);
        let mut rest = String::new();
        file.read_to_string(&mut rest).unwrap();
        assert_eq!(rest, "two\nthree\n");
    }
}
