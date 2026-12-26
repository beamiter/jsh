/// Stream processing and utility commands
/// Adds functional programming style commands to jsh
/// sum - Add up all numbers in arguments
use nix::libc;
use std::io::{self, BufRead, IsTerminal, Read};
use std::os::fd::RawFd;

#[derive(Debug)]
pub(crate) enum RecordReadError {
    Signal(i32),
    Io(io::Error),
    Limit,
}

/// A reader bound to one descriptor. Seekable input can be buffered and
/// rewound. Nonseekable input shared with later readers is read one byte at
/// a time so an early return leaves subsequent records on the descriptor.
pub(crate) struct RecordReader {
    fd: RawFd,
    buffer: Vec<u8>,
    start: usize,
    seekable: bool,
    read_ahead: ReadAhead,
    max_record_bytes: usize,
    /// Remaining bytes of the original input if stdout aliases stdin.
    input_remaining: u64,
}

const STREAM_WINDOW: usize = 64 * 1024;
const SPLIT_SLACK: usize = 4096;
const READ_ALIGNMENT: usize = 64;

enum ReadAhead {
    None,
    SingleRecord,
    Stream,
}

impl RecordReader {
    pub(crate) fn new(fd: RawFd, read_ahead: bool, max_record_bytes: usize) -> Self {
        // SAFETY: lseek only inspects the descriptor's current position.
        let offset = unsafe { libc::lseek(fd, 0, libc::SEEK_CUR) };
        let input_remaining = if fd == libc::STDIN_FILENO && offset >= 0 {
            crate::io_guard::stdout_alias_len(io::stdin())
                .map_or(u64::MAX, |end| end.saturating_sub(offset as u64))
        } else {
            u64::MAX
        };
        Self::from_fd(
            fd,
            if offset >= 0 || read_ahead {
                ReadAhead::Stream
            } else {
                ReadAhead::None
            },
            max_record_bytes,
            offset >= 0,
            input_remaining,
        )
    }

    fn from_fd(
        fd: RawFd,
        read_ahead: ReadAhead,
        max_record_bytes: usize,
        seekable: bool,
        input_remaining: u64,
    ) -> Self {
        Self {
            fd,
            buffer: Vec::new(),
            start: 0,
            seekable,
            read_ahead,
            max_record_bytes,
            input_remaining,
        }
    }

    /// A bounded allocation hint for a dense, seekable regular file. Exclude
    /// sparse files and virtual sources. Never use the hint to bound a read.
    pub(crate) fn remaining_file_bytes(&self) -> Option<usize> {
        if !self.seekable {
            return None;
        }
        let mut stat = std::mem::MaybeUninit::uninit();
        // SAFETY: fstat initializes stat on success, even when the file
        // is empty. A descriptor that has been closed simply yields EBADF.
        let stat = unsafe {
            if libc::fstat(self.fd, stat.as_mut_ptr()) != 0 {
                return None;
            }
            stat.assume_init()
        };
        let size = u64::try_from(stat.st_size).ok()?;
        if stat.st_mode & libc::S_IFMT != libc::S_IFREG
            || size == 0
            || u64::try_from(stat.st_blocks).ok()?.checked_mul(512)? < size
        {
            return None;
        }
        // SAFETY: lseek with SEEK_CUR and zero leaves the position intact.
        let offset = unsafe { libc::lseek(self.fd, 0, libc::SEEK_CUR) };
        let remaining = usize::try_from(size.checked_sub(u64::try_from(offset).ok()?)?).ok()?;
        // Reserve at most 8 MiB on a hint, even if the metadata is stale.
        Some(
            remaining
                .saturating_add(self.buffer().len())
                .min(8 * 1024 * 1024),
        )
    }

    /// A single shell read can use the same rewind guard as mapfile.
    /// Leave devices, pipes and virtual files without a known size on
    /// the exact-byte path. The builtin produces no stdout while reading.
    pub(crate) fn for_read(fd: std::os::fd::BorrowedFd<'_>) -> Option<Self> {
        use nix::unistd::{lseek, Whence};
        use std::os::fd::AsRawFd;
        let stat = nix::sys::stat::fstat(fd).ok()?;
        if stat.st_mode & libc::S_IFMT != libc::S_IFREG || stat.st_size <= 0 {
            return None;
        }
        lseek(fd, 0, Whence::SeekCur).ok()?;
        Some(Self::from_fd(
            fd.as_raw_fd(),
            ReadAhead::SingleRecord,
            usize::MAX,
            true,
            u64::MAX,
        ))
    }

    pub(crate) fn next_byte(&mut self) -> Result<Option<u8>, RecordReadError> {
        if self.buffer().is_empty() && !self.fill(usize::MAX)? {
            return Ok(None);
        }
        let byte = self.buffer[self.start];
        self.start += 1;
        Ok(Some(byte))
    }

    fn fill(&mut self, max_bytes: usize) -> Result<bool, RecordReadError> {
        if self.start > 0 {
            self.buffer.drain(..self.start);
            self.start = 0;
        }
        let chunk = match self.read_ahead {
            ReadAhead::None => 1,
            // Most calls to read consume only a short line. Apply the same
            // small first block to raw records and byte-at-a-time decoding.
            ReadAhead::SingleRecord if self.buffer.capacity() == 0 => 256,
            ReadAhead::SingleRecord => 4096,
            ReadAhead::Stream => STREAM_WINDOW,
        }
        .min(max_bytes)
        .min(usize::try_from(self.input_remaining).unwrap_or(usize::MAX));
        if chunk == 0 {
            return Ok(false);
        }
        // Keep room for a short split record. Otherwise even one leftover
        // byte doubles the allocation on the next full read. This changes
        // only the initial reservation, never the request passed to read.
        let reserve = if chunk == STREAM_WINDOW && self.buffer.capacity() == 0 {
            (chunk + SPLIT_SLACK).min(max_bytes)
        } else {
            chunk
        };
        // A pipe can return only a few bytes of a full-size request.
        // Do not zero the entire window or expose its unwritten tail.
        self.buffer.reserve(reserve);
        // On some CPUs a file copy into a nearly page-aligned destination
        // stalls repeatedly. Align the actual read, including after a split
        // record. Use only existing slack and never shift a growing long row.
        let kept = self.buffer.len();
        if self.seekable && chunk == STREAM_WINDOW && kept <= SPLIT_SLACK {
            let pad = self
                .buffer
                .as_ptr()
                .wrapping_add(kept)
                .align_offset(READ_ALIGNMENT);
            if pad != 0 && pad <= self.buffer.capacity() - kept - chunk {
                self.buffer.resize(kept + pad, 0);
                self.buffer.copy_within(..kept, pad);
                self.start = pad;
            }
        }
        let old_len = self.buffer.len();
        loop {
            if let Some(status) = crate::signal::pending_status() {
                return Err(RecordReadError::Signal(status));
            }
            let tail = &mut self.buffer.spare_capacity_mut()[..chunk];
            // SAFETY: read writes at most chunk bytes into the exclusively
            // borrowed spare capacity and does not read its old contents.
            let read = unsafe { libc::read(self.fd, tail.as_mut_ptr().cast(), chunk) };
            if read >= 0 {
                // SAFETY: only the bytes initialized by a successful read
                // are appended. Errors and retries leave the length intact.
                unsafe { self.buffer.set_len(old_len + read as usize) };
                self.input_remaining -= read as u64;
                return Ok(read > 0);
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(RecordReadError::Io(error));
            }
        }
    }

    /// Inspect unread bytes without refilling. A decoder which can
    /// recognize its own record boundary may consume it in one pass.
    pub(crate) fn buffer(&self) -> &[u8] {
        &self.buffer[self.start..]
    }

    pub(crate) fn consume(&mut self, n: usize) {
        debug_assert!(n <= self.buffer().len());
        self.start += n;
    }

    /// A record includes its delimiter when present.
    pub(crate) fn next_record(
        &mut self,
        delimiter: u8,
    ) -> Result<Option<Vec<u8>>, RecordReadError> {
        self.next_record_slice(delimiter)
            .map(|record| record.map(<[u8]>::to_vec))
    }

    /// As in `next_record`, the limit excludes the delimiter. Borrow the
    /// record when the caller will discard it or only copy part of it.
    pub(crate) fn next_record_slice(
        &mut self,
        delimiter: u8,
    ) -> Result<Option<&[u8]>, RecordReadError> {
        self.read_record(delimiter, self.max_record_bytes, false)
    }

    /// Read a record within a remaining input budget that includes delimiters.
    /// The slice is valid until this reader advances again.
    pub(crate) fn next_record_bounded(
        &mut self,
        delimiter: u8,
        limit: usize,
    ) -> Result<Option<&[u8]>, RecordReadError> {
        self.read_record(delimiter, limit.min(self.max_record_bytes), true)
    }

    fn read_record(
        &mut self,
        delimiter: u8,
        limit: usize,
        count_delimiter: bool,
    ) -> Result<Option<&[u8]>, RecordReadError> {
        let scan_limit = limit.saturating_add(usize::from(!count_delimiter));
        let mut scanned = self.start;
        loop {
            let buffered = self.buffer.len() - self.start;
            let scan_end = self.start + buffered.min(scan_limit);
            if let Some(offset) = memchr::memchr(delimiter, &self.buffer[scanned..scan_end]) {
                let end = scanned + offset + 1;
                let record = &self.buffer[self.start..end];
                self.start = end;
                return Ok(Some(record));
            }
            if buffered > limit {
                return Err(RecordReadError::Limit);
            }
            // One extra byte distinguishes exact-length input from overflow.
            if !self.fill((limit - buffered).saturating_add(1))? {
                if self.start == self.buffer.len() {
                    return Ok(None);
                }
                let record = &self.buffer[self.start..];
                self.start = self.buffer.len();
                return Ok(Some(record));
            }
            // The retained bytes can move to a different alignment.
            scanned = self.start + buffered;
        }
    }
}

impl Drop for RecordReader {
    fn drop(&mut self) {
        let unread = self.buffer.len() - self.start;
        if self.seekable && unread > 0 {
            // SAFETY: rewinds the shared file position by the unread bytes.
            unsafe { libc::lseek(self.fd, -(unread as libc::off_t), libc::SEEK_CUR) };
        }
    }
}

/// Byte-oriented framing (for example JSON arrays) needs the same rewind
/// and exact pipe-read rules as records, with a cap across the whole input.
pub(crate) struct BoundedFdReader {
    reader: RecordReader,
    remaining: usize,
}

impl BoundedFdReader {
    pub(crate) fn new(fd: RawFd, read_ahead: bool, limit: usize) -> Self {
        Self {
            reader: RecordReader::new(fd, read_ahead, limit),
            remaining: limit,
        }
    }
}

impl BufRead for BoundedFdReader {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        let reader = &mut self.reader;
        if reader.start == reader.buffer.len() {
            match reader.fill(self.remaining.saturating_add(1)) {
                Ok(false) => return Ok(&[]),
                Ok(true) => {}
                Err(RecordReadError::Io(error)) if error.raw_os_error() == Some(libc::EBADF) => {
                    return Ok(&[]);
                }
                Err(RecordReadError::Io(error)) => return Err(error),
                Err(RecordReadError::Signal(_)) => return Err(io::ErrorKind::Interrupted.into()),
                Err(RecordReadError::Limit) => unreachable!("fill does not parse records"),
            }
        }
        if self.remaining == 0 {
            return Err(io::Error::other(format!(
                "value pipeline stdin: input exceeds the {} byte limit",
                reader.max_record_bytes
            )));
        }
        let bytes = reader.buffer();
        Ok(&bytes[..bytes.len().min(self.remaining)])
    }

    fn consume(&mut self, n: usize) {
        self.reader.consume(n);
        self.remaining -= n;
    }
}

impl Read for BoundedFdReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let n = self.fill_buf()?.read(buf)?;
        self.consume(n);
        Ok(n)
    }
}

pub(crate) fn for_each_stdin_line(
    command: &str,
    read_ahead: bool,
    mut consume: impl FnMut(String),
) -> i32 {
    let mut reader = RecordReader::new(0, read_ahead, usize::MAX);
    loop {
        let mut record = match reader.next_record(b'\n') {
            Ok(Some(record)) => record,
            Ok(None) => return 0,
            Err(RecordReadError::Signal(status)) => return status,
            // Rust stdin treated an unreadable descriptor as EOF here.
            Err(RecordReadError::Io(error)) if error.raw_os_error() == Some(libc::EBADF) => {
                return 0
            }
            Err(RecordReadError::Io(error)) => {
                eprintln!("jsh: {command}: stdin: {error}");
                return 1;
            }
            Err(RecordReadError::Limit) => unreachable!("unbounded record size"),
        };
        if record.last() == Some(&b'\n') {
            record.pop();
            if record.last() == Some(&b'\r') {
                record.pop();
            }
        }
        match String::from_utf8(record) {
            Ok(line) => consume(line),
            Err(_) => {
                eprintln!("jsh: {command}: stdin: stream did not contain valid UTF-8");
                return 1;
            }
        }
    }
}

pub fn builtin_sum(args: &[String]) -> i32 {
    let sum: f64 = args.iter().filter_map(|s| s.parse::<f64>().ok()).sum();
    if sum.fract() == 0.0 {
        println!("{}", sum as i64);
    } else {
        println!("{}", sum);
    }
    0
}

/// avg - Calculate average
pub fn builtin_avg(args: &[String]) -> i32 {
    if args.is_empty() {
        return 0;
    }
    let nums: Vec<f64> = args.iter().filter_map(|s| s.parse::<f64>().ok()).collect();

    if nums.is_empty() {
        return 0;
    }

    let avg = nums.iter().sum::<f64>() / nums.len() as f64;
    if avg.fract() == 0.0 {
        println!("{}", avg as i64);
    } else {
        println!("{}", avg);
    }
    0
}

/// min - Find minimum value
pub fn builtin_min(args: &[String]) -> i32 {
    let nums: Vec<f64> = args.iter().filter_map(|s| s.parse::<f64>().ok()).collect();

    if let Some(min) = nums
        .iter()
        .cloned()
        .min_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
    {
        if min.fract() == 0.0 {
            println!("{}", min as i64);
        } else {
            println!("{}", min);
        }
    }
    0
}

/// max - Find maximum value
pub fn builtin_max(args: &[String]) -> i32 {
    let nums: Vec<f64> = args.iter().filter_map(|s| s.parse::<f64>().ok()).collect();

    if let Some(max) = nums
        .iter()
        .cloned()
        .max_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
    {
        if max.fract() == 0.0 {
            println!("{}", max as i64);
        } else {
            println!("{}", max);
        }
    }
    0
}

/// lines - Read stdin line by line (filter for non-empty lines)
pub fn builtin_lines(_args: &[String]) -> i32 {
    if std::io::stdin().is_terminal() {
        eprintln!("lines: requires piped input, e.g.: cat file | lines");
        return 1;
    }
    for_each_stdin_line("lines", false, |line| {
        if !line.trim().is_empty() {
            println!("{}", line);
        }
    })
}

/// stats - Show cache and performance statistics
pub fn builtin_stats(_args: &[String]) -> i32 {
    println!("=== jsh Performance Stats ===");

    // Parser cache stats
    if let Some(stats) = crate::parser::cache_stats() {
        println!("\nParser Cache:");
        println!("  Entries: {}", stats.entries);
        println!("  Total Size: {} bytes", stats.total_size);
        println!("  Total Hits: {}", stats.total_hits);
        if stats.entries > 0 {
            println!(
                "  Avg Hits/Entry: {:.2}",
                stats.total_hits as f64 / stats.entries as f64
            );
        }
    }

    println!("\nCompletion Cache:");
    println!("  (Use 'complete --stats' for details)");

    0
}

/// trim - Remove whitespace from start and end
pub fn builtin_trim(args: &[String]) -> i32 {
    for arg in args {
        println!("{}", arg.trim());
    }
    0
}

/// count - Count lines, words, characters
pub fn builtin_count(args: &[String]) -> i32 {
    if std::io::stdin().is_terminal() {
        eprintln!("count: requires piped input, e.g.: cat file | count");
        return 1;
    }
    let mut lines = 0;
    let mut words = 0;
    let mut chars = 0;

    let status = for_each_stdin_line("count", false, |line| {
        lines += 1;
        words += line.split_whitespace().count();
        chars += line.chars().count();
    });
    if status != 0 {
        return status;
    }

    if args.is_empty() || args[0] == "-l" {
        println!("lines: {}", lines);
    }
    if args.is_empty() || args[0] == "-w" {
        println!("words: {}", words);
    }
    if args.is_empty() || args[0] == "-c" {
        println!("chars: {}", chars);
    }

    0
}

/// reverse - Reverse order of arguments or lines
pub fn builtin_reverse(args: &[String]) -> i32 {
    if args.is_empty() {
        if std::io::stdin().is_terminal() {
            eprintln!("reverse: requires piped input or arguments, e.g.: cat file | reverse");
            return 1;
        }
        // Read from stdin
        let mut lines = Vec::new();
        let status = for_each_stdin_line("reverse", false, |line| lines.push(line));
        if status != 0 {
            return status;
        }
        lines.reverse();
        for line in lines {
            println!("{}", line);
        }
    } else {
        // Reverse arguments
        let mut args = args.to_vec();
        args.reverse();
        for arg in args {
            println!("{}", arg);
        }
    }
    0
}

/// upper - Convert to uppercase
pub fn builtin_upper(args: &[String]) -> i32 {
    upper(args, false)
}

pub(crate) fn upper(args: &[String], disposable_stdin_pipe: bool) -> i32 {
    if args.is_empty() {
        if std::io::stdin().is_terminal() {
            eprintln!("upper: requires piped input or arguments, e.g.: upper hello");
            return 1;
        }
        let status = for_each_stdin_line("upper", disposable_stdin_pipe, |line| {
            println!("{}", line.to_uppercase());
        });
        if status != 0 {
            return status;
        }
    } else {
        for arg in args {
            println!("{}", arg.to_uppercase());
        }
    }
    0
}

/// lower - Convert to lowercase
pub fn builtin_lower(args: &[String]) -> i32 {
    lower(args, false)
}

pub(crate) fn lower(args: &[String], disposable_stdin_pipe: bool) -> i32 {
    if args.is_empty() {
        if std::io::stdin().is_terminal() {
            eprintln!("lower: requires piped input or arguments, e.g.: lower HELLO");
            return 1;
        }
        let status = for_each_stdin_line("lower", disposable_stdin_pipe, |line| {
            println!("{}", line.to_lowercase());
        });
        if status != 0 {
            return status;
        }
    } else {
        for arg in args {
            println!("{}", arg.to_lowercase());
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::{BoundedFdReader, RecordReadError, RecordReader};
    use std::io::{Read, Seek, Write};
    use std::os::fd::AsRawFd;

    #[test]
    fn short_reads_and_retry_only_publish_initialized_bytes() {
        let (mut writer, input) = std::os::unix::net::UnixStream::pair().unwrap();
        input.set_nonblocking(true).unwrap();
        let mut reader = RecordReader::new(input.as_raw_fd(), true, 64 * 1024);
        writer.write_all(b"first\npar").unwrap();
        assert_eq!(
            reader.next_record_slice(b'\n').unwrap().unwrap(),
            b"first\n"
        );
        // Drain all currently available data, retaining only the split line.
        assert!(matches!(
            reader.next_record_slice(b'\n'),
            Err(RecordReadError::Io(err)) if err.kind() == std::io::ErrorKind::WouldBlock
        ));
        assert_eq!(reader.buffer(), b"par");
        writer.write_all(b"tial\nx").unwrap();
        drop(writer);
        assert_eq!(
            reader.next_record_bounded(b'\n', 8).unwrap().unwrap(),
            b"partial\n"
        );
        assert!(matches!(
            reader.next_record_bounded(b'\n', 0),
            Err(RecordReadError::Limit)
        ));
        assert_eq!(reader.next_record_bounded(b'\n', 1).unwrap().unwrap(), b"x");
        assert!(reader.next_record_bounded(b'\n', 0).unwrap().is_none());
    }

    #[test]
    fn short_split_records_reuse_storage_without_shrinking_the_next_read() {
        use super::STREAM_WINDOW;

        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&vec![b'x'; STREAM_WINDOW - 4]).unwrap();
        file.write_all(b"\npartial\n").unwrap();
        file.write_all(&vec![b'y'; STREAM_WINDOW]).unwrap();
        file.rewind().unwrap();

        let mut reader = RecordReader::new(file.as_raw_fd(), true, usize::MAX);
        reader.next_record_slice(b'\n').unwrap().unwrap();
        assert_eq!(reader.buffer(), b"par");
        let capacity = reader.buffer.capacity();
        assert_eq!(
            reader.next_record_slice(b'\n').unwrap().unwrap(),
            b"partial\n"
        );
        assert_eq!(reader.buffer.capacity(), capacity);
        assert_eq!(reader.buffer().len(), STREAM_WINDOW - b"tial\n".len());
        assert_eq!(
            reader.next_record_slice(b'\n').unwrap().unwrap().len(),
            STREAM_WINDOW
        );
    }

    #[test]
    fn aligned_refills_hide_padding_and_preserve_split_records_and_rewinds() {
        use super::{READ_ALIGNMENT, STREAM_WINDOW};
        for split in [0, 1, 7, 31, 32, 63, 64, 127] {
            let mut file = tempfile::tempfile().unwrap();
            let prefix = vec![b'x'; STREAM_WINDOW - split - 1];
            file.write_all(&prefix).unwrap();
            file.write_all(b"\n").unwrap();
            let middle = vec![b'y'; split + 4];
            file.write_all(&middle).unwrap();
            file.write_all(b"\ntail").unwrap();
            file.rewind().unwrap();

            let mut reader = RecordReader::new(file.as_raw_fd(), true, usize::MAX);
            assert!(reader.fill(usize::MAX).unwrap());
            assert_eq!(reader.buffer().as_ptr().align_offset(READ_ALIGNMENT), 0);
            assert_eq!(&reader.buffer()[..prefix.len()], prefix);
            reader.consume(prefix.len() + 1);
            assert_eq!(reader.buffer(), &middle[..split]);
            let capacity = reader.buffer.capacity();
            let record = reader.next_record_slice(b'\n').unwrap().unwrap();
            assert_eq!(record[split..].as_ptr().align_offset(READ_ALIGNMENT), 0);
            assert_eq!(&record[..record.len() - 1], middle);
            assert_eq!(reader.buffer.capacity(), capacity);
            assert_eq!(reader.buffer(), b"tail");
            drop(reader);
            let mut tail = Vec::new();
            file.read_to_end(&mut tail).unwrap();
            assert_eq!(tail, b"tail");
        }
    }

    #[test]
    fn file_size_hint_never_advances_or_limits_the_stream() {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"short\nnext\n").unwrap();
        file.rewind().unwrap();
        let mut reader = RecordReader::new(file.as_raw_fd(), true, usize::MAX);
        assert_eq!(
            reader.next_record_slice(b'\n').unwrap().unwrap(),
            b"short\n"
        );
        // Filesystems may report fewer allocated bytes than the file's
        // logical size. A missing hint must be harmless.
        if let Some(bytes) = reader.remaining_file_bytes() {
            assert_eq!(bytes, 5);
        }
        assert_eq!(file.stream_position().unwrap(), 11);
        file.write_all(b"later\n").unwrap();
        file.seek(std::io::SeekFrom::Start(11)).unwrap();
        assert_eq!(reader.next_record_slice(b'\n').unwrap().unwrap(), b"next\n");
        assert_eq!(
            reader.next_record_slice(b'\n').unwrap().unwrap(),
            b"later\n"
        );
        drop(reader);

        let (input, _writer) = std::os::unix::net::UnixStream::pair().unwrap();
        let reader = RecordReader::new(input.as_raw_fd(), true, usize::MAX);
        assert_eq!(reader.remaining_file_bytes(), None);
    }

    #[test]
    fn bounded_bytes_distinguish_exact_eof_and_restore_a_seekable_tail() {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"first,tail").unwrap();
        for (limit, complete) in [(0, false), (6, false), (10, true), (11, true)] {
            file.rewind().unwrap();
            let mut reader = BoundedFdReader::new(file.as_raw_fd(), false, limit);
            let mut text = String::new();
            let result = reader.read_to_string(&mut text);
            assert_eq!(result.is_ok(), complete);
            if !complete {
                assert!(result.unwrap_err().to_string().contains("exceeds"));
            }
            assert_eq!(text, &"first,tail"[..limit.min(10)]);
            drop(reader);
            let mut suffix = String::new();
            file.read_to_string(&mut suffix).unwrap();
            assert_eq!(suffix, &"first,tail"[limit.min(10)..]);
        }
    }

    #[test]
    fn bounded_records_count_the_delimiter_and_rewind_unread_input() {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"a\nb\n").unwrap();
        file.rewind().unwrap();
        let mut reader = RecordReader::new(file.as_raw_fd(), false, 4);
        assert_eq!(
            reader.next_record_bounded(b'\n', 2).unwrap(),
            Some(&b"a\n"[..])
        );
        assert!(matches!(
            reader.next_record_bounded(b'\n', 1),
            Err(RecordReadError::Limit)
        ));
        drop(reader);
        let mut tail = Vec::new();
        file.read_to_end(&mut tail).unwrap();
        assert_eq!(tail, b"b\n");

        let mut reader = RecordReader::new(file.as_raw_fd(), false, 4);
        assert_eq!(reader.next_record_bounded(b'\n', 0).unwrap(), None);
    }
}
