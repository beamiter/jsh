/// Pipeline data carrier — bytes vs typed values.
///
/// Phase 15b adds a `Stream` variant: a lazy iterator of `Value`s.
/// Consumers that don't need full materialization (`take`, `first`,
/// `where` short-circuit, `to-json` streaming, etc.) can drain it
/// incrementally; legacy code paths transparently `collect()` via
/// `into_values()`.
use crate::executor::PrivateFd;
use crate::shadowing::InputOrigin;
use crate::value::{SerializableValue, Value};
use nix::libc;
use sha2::{Digest, Sha256};
use std::borrow::Borrow;
use std::cell::RefCell;
use std::io::{self, Read, Write};
use std::os::fd::RawFd;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};

mod value_wire;

pub type ValueStream = Box<dyn Iterator<Item = Value> + Send>;

pub(crate) const MAX_VALUE_PIPE_INPUT_BYTES: usize = 64 * 1024 * 1024;

const BYTE_PIPE: u8 = 0;
const VALUE_PIPE_INCOMPLETE: u8 = 1;
const VALUE_PIPE_EMPTY: u8 = 2;
const VALUE_PIPE_BYTES: u8 = 3;
const VALUE_PIPE_VALUES: u8 = 4;
const VALUE_PIPE_UNAVAILABLE: u8 = 5;
const VALUE_PIPE_WRITING_VALUES: u8 = 6;
const VALUE_PIPE_PREFIX: u8 = 7;

struct ValuePipeSlot {
    state: AtomicU8,
    origin: AtomicU8,
    // During output, the number of bytes the writer has offered to the pipe.
    // On completion, the exact number it successfully wrote.
    byte_count: AtomicUsize,
    // Published with the completion state, after all public writes succeed.
    digest: [AtomicU64; 4],
    // Once the adapter starts rendering byte output, no digest is needed.
    // This stays separate from completion so write failures remain visible.
    writes_bytes: AtomicBool,
    // A connected prefix consumer can request rows without making the writer
    // wait for redirection or argument expansion. Zero means no request.
    requested_rows: AtomicUsize,
}

impl ValuePipeSlot {
    fn new() -> Self {
        Self {
            state: AtomicU8::new(BYTE_PIPE),
            origin: AtomicU8::new(InputOrigin::Deferred as u8),
            byte_count: AtomicUsize::new(0),
            digest: std::array::from_fn(|_| AtomicU64::new(0)),
            writes_bytes: AtomicBool::new(false),
            requested_rows: AtomicUsize::new(0),
        }
    }
}

/// One completion slot per data pipe in a forked pipeline. The subprocesses
/// inherit the mapping. The status and the optional seekable value payload
/// stay out of stdout and need no additional pipe or EOF handshake.
pub(crate) struct ValuePipeCompletions {
    slots: NonNull<ValuePipeSlot>,
    len: usize,
}

/// Release the local carrier if a shell redirection needs its descriptor.
/// Forked stages retain their own copies until they exit.
pub(crate) struct ValuePipeFile(RefCell<Option<PrivateFd>>);

impl ValuePipeFile {
    pub(crate) fn new(file: PrivateFd) -> Self {
        Self(RefCell::new(Some(file)))
    }

    fn raw_fd(&self) -> Option<RawFd> {
        self.0.borrow().as_ref().map(PrivateFd::raw_fd)
    }

    fn discard(&self) -> bool {
        self.0.borrow_mut().take().is_some()
    }
}

impl ValuePipeCompletions {
    pub(crate) fn new(len: usize) -> io::Result<Self> {
        let length = len * size_of::<ValuePipeSlot>();
        // SAFETY: allocate writable shared memory, with no file to keep open.
        let mapping = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                length,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_ANON,
                -1,
                0,
            )
        };
        if mapping == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let Some(slots) = NonNull::<ValuePipeSlot>::new(mapping.cast()) else {
            // A mapping at address zero cannot back a Rust reference.
            unsafe { libc::munmap(mapping, length) };
            return Err(io::Error::other("value pipe mapping has a null address"));
        };
        // SAFETY: the mapping is page-aligned and has room for all the slots.
        for index in 0..len {
            unsafe { slots.as_ptr().add(index).write(ValuePipeSlot::new()) };
        }
        Ok(Self { slots, len })
    }

    pub(crate) fn stage<'a>(
        &'a self,
        index: usize,
        input_fd: Option<RawFd>,
        output_fd: Option<RawFd>,
        input_file: Option<&'a ValuePipeFile>,
        output_file: Option<&'a ValuePipeFile>,
    ) -> ValuePipeStage<'a> {
        // SAFETY: all slots were initialized and mapped for the life of self.
        let slots = unsafe { std::slice::from_raw_parts(self.slots.as_ptr(), self.len) };
        let endpoint = |slot, fd, file| {
            let identity = pipe_identity(fd?)?;
            Some(ValuePipeEnd {
                slot: slot?,
                identity,
                file,
            })
        };
        ValuePipeStage {
            input: endpoint(
                index.checked_sub(1).and_then(|prev| slots.get(prev)),
                input_fd,
                input_file,
            ),
            output: endpoint(slots.get(index), output_fd, output_file),
            ..ValuePipeStage::default()
        }
    }
}

impl Drop for ValuePipeCompletions {
    fn drop(&mut self) {
        // SAFETY: this process owns the mapping. Other processes' mappings
        // of the same pages stay valid until they unmap or exit.
        unsafe {
            libc::munmap(
                self.slots.as_ptr().cast(),
                self.len * size_of::<ValuePipeSlot>(),
            )
        };
    }
}

/// Completion metadata for a particular simple command, passed explicitly
/// so a nested trap, function or command substitution cannot pick it up.
#[derive(Clone, Copy, Default)]
pub(crate) struct ValuePipeStage<'a> {
    input: Option<ValuePipeEnd<'a>>,
    output: Option<ValuePipeEnd<'a>>,
    prefix_demand: Option<&'a crate::value_builtins::PrefixDemand>,
    payload_row_limit: Option<usize>,
    raw_input: bool,
    stdin_switched: bool,
    disposable_stdin_pipe: bool,
}

struct PublicInput {
    bytes: io::Result<Vec<u8>>,
    byte_count: usize,
}

struct PublicPipeReader<'a, R> {
    inner: R,
    digest: Option<(&'a ValuePipeSlot, Sha256)>,
}

impl<R: Read> Read for PublicPipeReader<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buffer)?;
        if let Some((slot, digest)) = &mut self.digest {
            if slot.writes_bytes.load(Ordering::Relaxed) {
                self.digest = None;
            } else {
                digest.update(&buffer[..read]);
            }
        }
        Ok(read)
    }
}

#[derive(Clone, Copy)]
struct ValuePipeEnd<'a> {
    slot: &'a ValuePipeSlot,
    identity: PipeIdentity,
    file: Option<&'a ValuePipeFile>,
}

type PipeIdentity = (nix::libc::dev_t, nix::libc::ino_t, nix::libc::c_int);

pub(crate) fn pipe_identity(fd: RawFd) -> Option<PipeIdentity> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: fstat initializes the structure on success and accepts a closed fd.
    if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
        return None;
    }
    let stat = unsafe { stat.assume_init() };
    if stat.st_mode & libc::S_IFMT != libc::S_IFIFO || stat.st_ino == 0 {
        return None;
    }
    // Linux reports the same device and inode for both ends of one pipe.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    (flags >= 0).then_some((stat.st_dev, stat.st_ino, flags & libc::O_ACCMODE))
}

impl<'a> ValuePipeStage<'a> {
    pub(crate) fn with_prefix_demand(
        mut self,
        demand: &'a crate::value_builtins::PrefixDemand,
        raw_input: bool,
    ) -> Self {
        self.prefix_demand = Some(demand);
        self.raw_input = raw_input;
        self
    }

    pub(crate) fn prefix_demand(self) -> Option<&'a crate::value_builtins::PrefixDemand> {
        self.output.and(self.prefix_demand)
    }

    pub(crate) fn with_payload_row_limit(mut self, limit: Option<usize>) -> Self {
        self.payload_row_limit = limit;
        self
    }

    pub(crate) fn reads_raw_prefix(self) -> bool {
        self.raw_input && self.prefix_demand().is_some()
    }

    pub(crate) fn with_pipeline_stdin(mut self, connected: bool, may_read_ahead: bool) -> Self {
        // A physical pipe can be buffered if it stays private to this stage.
        self.stdin_switched = connected;
        self.disposable_stdin_pipe = connected && may_read_ahead;
        self
    }

    pub(crate) fn stdin_switched(self) -> bool {
        self.stdin_switched
    }

    pub(crate) fn disposable_stdin_pipe(self) -> bool {
        self.disposable_stdin_pipe
    }

    pub(crate) fn has_output(self) -> bool {
        self.output.is_some()
    }

    pub(crate) fn output_pipe_connected(self) -> bool {
        self.output
            .is_some_and(|end| pipe_identity(1) == Some(end.identity))
    }

    pub(crate) fn input_pipe_replaced(self) -> bool {
        self.input
            .is_some_and(|end| pipe_identity(0) != Some(end.identity))
    }

    /// Resolve a deferred input type without consuming a byte of the pipe.
    pub(crate) fn resolve_input_origin(self) -> Result<InputOrigin, i32> {
        let Some(end) = self
            .input
            .filter(|end| pipe_identity(0) == Some(end.identity))
        else {
            return Ok(InputOrigin::Text);
        };
        let mut ready = false;
        let mut pipe = libc::pollfd {
            fd: 0,
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            if let Some(status) = crate::signal::pending_status() {
                return Err(status);
            }
            match end.slot.origin.load(Ordering::Acquire) {
                origin if origin == InputOrigin::Text as u8 => return Ok(InputOrigin::Text),
                origin if origin == InputOrigin::Values as u8 => return Ok(InputOrigin::Values),
                _ => {}
            }
            if ready {
                // Bytes written during expansion can fill the pipe before the
                // adapter starts. With EOF and no bytes, keep adapter failures
                // visible to the downstream pipeline.
                let incomplete = pipe.revents & libc::POLLHUP != 0
                    && pipe.revents & libc::POLLIN == 0
                    && end.slot.state.load(Ordering::Acquire) == VALUE_PIPE_INCOMPLETE;
                return Ok(if incomplete {
                    InputOrigin::Values
                } else {
                    InputOrigin::Text
                });
            }
            // Periodically check the shared stamp even if the producer has
            // resolved its type but is waiting before its first write.
            // SAFETY: poll has one valid descriptor record for this call.
            let event = unsafe { libc::poll(&mut pipe, 1, 10) };
            ready = event > 0
                || (event < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted);
        }
    }

    pub(crate) fn connected(self, redirected_stdin: bool, preserves_private_stdin: bool) -> Self {
        // Compare each original pipe endpoint to the descriptor that will
        // actually be read or written after all ordered redirections.
        let input = self
            .input
            .filter(|end| pipe_identity(0) == Some(end.identity));
        Self {
            input,
            output: self
                .output
                .filter(|end| pipe_identity(1) == Some(end.identity)),
            raw_input: if input.is_some() {
                self.raw_input
            } else {
                redirected_stdin
            },
            stdin_switched: self.stdin_switched || redirected_stdin,
            disposable_stdin_pipe: self.disposable_stdin_pipe && preserves_private_stdin,
            ..self
        }
    }

    pub(crate) fn expect_output(self) {
        if let Some(end) = self.output {
            end.slot
                .state
                .store(VALUE_PIPE_INCOMPLETE, Ordering::Release);
        }
    }

    pub(crate) fn publish_output_origin(self, origin: InputOrigin) {
        if let Some(end) = self.output {
            end.slot.origin.store(origin as u8, Ordering::Release);
        }
    }

    pub(crate) fn prepare_fd<T>(self, mut prepare: impl FnMut() -> io::Result<T>) -> io::Result<T> {
        let mut result = prepare();
        for end in [self.output, self.input].into_iter().flatten() {
            if result.as_ref().err().and_then(io::Error::raw_os_error) != Some(libc::EMFILE) {
                break;
            }
            if end.file.is_some_and(ValuePipeFile::discard) {
                result = prepare();
            }
        }
        result
    }

    pub(crate) fn discard_files(self) {
        for end in [self.input, self.output].into_iter().flatten() {
            if let Some(file) = end.file {
                file.discard();
            }
        }
    }

    pub(crate) fn output_writer<W: Write>(
        self,
        inner: W,
        writes_values: bool,
    ) -> ValuePipeWriter<'a, W> {
        if let Some(end) = self.output.filter(|_| !writes_values) {
            end.slot.writes_bytes.store(true, Ordering::Relaxed);
        }
        let slot = self
            .output
            .filter(|end| writes_values && end.file.and_then(ValuePipeFile::raw_fd).is_some())
            .map(|end| end.slot);
        if let Some(slot) = slot {
            slot.byte_count.store(0, Ordering::Relaxed);
            slot.state
                .store(VALUE_PIPE_WRITING_VALUES, Ordering::Release);
        }
        ValuePipeWriter {
            inner,
            slot,
            written: 0,
            digest: (writes_values && self.output.is_some()).then(Sha256::new),
        }
    }

    pub(crate) fn complete_output(self, data: &PipelineData, output: ValuePipeOutput) {
        let Some(end) = self.output else {
            return;
        };
        let kind = match data {
            PipelineData::Empty => VALUE_PIPE_EMPTY,
            PipelineData::Bytes(_) => VALUE_PIPE_BYTES,
            PipelineData::Values(rows) => {
                self.write_typed_payload(end, Some(rows.len()), |writer, count| {
                    value_wire::encode(data, writer, Some(count))
                })
            }
            PipelineData::Stream(_) | PipelineData::DeferredValues(_) => {
                unreachable!("materialized before rendering stdout")
            }
        };
        end.complete(kind, output);
    }

    pub(crate) fn complete_range_output(
        self,
        range: std::ops::RangeInclusive<i64>,
        output: ValuePipeOutput,
    ) {
        let Some(end) = self.output else {
            return;
        };
        let kind = self.write_typed_payload(end, range.size_hint().1, |writer, count| {
            value_wire::encode_counted_values(range.clone().map(Value::Int), count, writer)
        });
        if crate::signal::pending_status().is_none() {
            end.complete(kind, output);
        }
    }

    fn write_typed_payload(
        self,
        end: ValuePipeEnd<'_>,
        total: Option<usize>,
        mut encode: impl FnMut(&mut ValuePayloadWriter, usize) -> io::Result<()>,
    ) -> u8 {
        let Some(fd) = end.file.and_then(ValuePipeFile::raw_fd) else {
            return VALUE_PIPE_UNAVAILABLE;
        };
        let requested = end
            .slot
            .requested_rows
            .load(Ordering::Acquire)
            .checked_sub(1);
        let is_prefix = |count| total.is_none_or(|total| count < total);
        // A real consumer has already resolved its command and requested
        // these rows. The public stream still carries the complete output.
        if requested
            .filter(|&count| is_prefix(count))
            .is_some_and(|count| write_value_payload(fd, true, |w| encode(w, count)).is_ok())
        {
            return VALUE_PIPE_PREFIX;
        }
        if total.is_some_and(|count| write_value_payload(fd, false, |w| encode(w, count)).is_ok()) {
            return VALUE_PIPE_VALUES;
        }
        if requested.is_none()
            && self
                .payload_row_limit
                .filter(|&count| is_prefix(count))
                .is_some_and(|count| write_value_payload(fd, true, |w| encode(w, count)).is_ok())
        {
            VALUE_PIPE_PREFIX
        } else {
            // Public stdout succeeded. Only a typed consumer needs to
            // report the transfer failure.
            VALUE_PIPE_UNAVAILABLE
        }
    }

    pub(crate) fn byte_output(self) {
        if let Some(end) = self.output {
            end.slot.state.store(BYTE_PIPE, Ordering::Release);
            end.slot
                .origin
                .store(InputOrigin::Text as u8, Ordering::Release);
        }
    }

    pub(crate) fn read_input(
        self,
        reader: impl Read,
        limit: usize,
        row_limit: Option<usize>,
    ) -> Result<PipelineData, i32> {
        if let (Some(end), Some(request)) =
            (self.input, row_limit.and_then(|rows| rows.checked_add(1)))
        {
            end.slot.requested_rows.store(request, Ordering::Release);
        }
        let mut reader = PublicPipeReader {
            inner: reader,
            digest: self.input.map(|end| (end.slot, Sha256::new())),
        };
        let PublicInput { bytes, byte_count } = self
            .read_public_input(&mut reader, limit)
            .map_err(report_public_input_error)?;
        if let Some(end) = self.input {
            // EOF alone cannot prove success when the producer was killed
            // while writing its public output or private payload.
            let kind = end.slot.state.load(Ordering::Acquire);
            if matches!(kind, VALUE_PIPE_INCOMPLETE | VALUE_PIPE_WRITING_VALUES) {
                return Err(crate::signal::pending_status().unwrap_or(1));
            }
            if kind == VALUE_PIPE_BYTES {
                return bytes
                    .map(PipelineData::Bytes)
                    .map_err(report_public_input_error);
            }
            // Expansion can consume public bytes and merged output can add
            // them. Even equal lengths can describe different data.
            if byte_count == end.slot.byte_count.load(Ordering::Relaxed)
                && (kind == VALUE_PIPE_EMPTY
                    || reader.digest.is_some_and(|(_, digest)| {
                        end.matches_output_digest(digest.finalize().into())
                    }))
            {
                match kind {
                    VALUE_PIPE_VALUES | VALUE_PIPE_PREFIX => {
                        drop(bytes);
                        let Some(fd) = end.file.and_then(ValuePipeFile::raw_fd) else {
                            eprintln!("jsh: value pipeline: structured payload unavailable");
                            return Err(1);
                        };
                        let payload =
                            value_wire::decode(ValuePayloadReader { fd, offset: 0 }, row_limit)
                                .map_err(|error| {
                                    eprintln!("jsh: value pipeline: {error}");
                                    1
                                })?;
                        if kind == VALUE_PIPE_VALUES
                            || matches!((&payload, row_limit), (PipelineData::Values(rows), Some(limit)) if rows.len() >= limit)
                        {
                            return Ok(payload);
                        }
                        return Err(report_payload_unavailable());
                    }
                    VALUE_PIPE_UNAVAILABLE => return Err(report_payload_unavailable()),
                    VALUE_PIPE_EMPTY => return Ok(PipelineData::Empty),
                    _ => {}
                }
            }
        }
        let bytes = bytes.map_err(report_public_input_error)?;
        Ok(if bytes.is_empty() {
            PipelineData::Empty
        } else {
            PipelineData::Bytes(bytes)
        })
    }

    fn read_public_input(self, mut reader: impl Read, limit: usize) -> io::Result<PublicInput> {
        let mut prefix = Vec::new();
        match crate::io_guard::read_prefix(&mut reader, &mut prefix, limit) {
            Ok(()) => {}
            Err(crate::io_guard::ReadPrefixError::Allocation { byte_count }) => {
                drop(prefix);
                return self.drain_typed_public_input(
                    reader,
                    byte_count,
                    io::ErrorKind::OutOfMemory.into(),
                );
            }
            Err(error) => return Err(error.into()),
        }
        let count = prefix.len();
        if count == limit {
            match reader.read_exact(&mut [0]) {
                Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {}
                Err(error) => return Err(error),
                Ok(()) => {
                    drop(prefix);
                    return self.drain_typed_public_input(
                        reader,
                        limit + 1,
                        pipe_input_limit(limit),
                    );
                }
            }
        }
        Ok(PublicInput {
            bytes: Ok(prefix),
            byte_count: count,
        })
    }

    fn drain_typed_public_input(
        self,
        mut reader: impl Read,
        mut count: usize,
        missing_bytes: io::Error,
    ) -> io::Result<PublicInput> {
        // Only a matching value producer with a private payload can finish
        // without retaining public bytes. Ordinary writers fail immediately.
        let Some(end) = self
            .input
            .filter(|end| end.file.and_then(ValuePipeFile::raw_fd).is_some())
        else {
            return Err(missing_bytes);
        };
        let mut buffer = [0; 8192];
        loop {
            let Some(remaining) = end
                .advertised_value_size()
                .and_then(|size| size.checked_sub(count))
            else {
                return Err(missing_bytes);
            };
            // Allow a probe for EOF or more bytes. The writer may publish its
            // next chunk while this read is blocked, so recheck after reading.
            let length = buffer.len().min(remaining.saturating_add(1));
            match reader.read(&mut buffer[..length]) {
                Ok(0) => {
                    return Ok(PublicInput {
                        bytes: Err(missing_bytes),
                        byte_count: count,
                    })
                }
                Ok(n) => count += n,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
    }
}

impl ValuePipeEnd<'_> {
    fn complete(self, kind: u8, output: ValuePipeOutput) {
        self.slot
            .byte_count
            .store(output.byte_count, Ordering::Relaxed);
        if let Some(digest) = output.digest {
            for (slot, word) in self.slot.digest.iter().zip(digest_words(&digest)) {
                slot.store(word, Ordering::Relaxed);
            }
        }
        self.slot.state.store(kind, Ordering::Release);
    }

    fn matches_output_digest(self, digest: [u8; 32]) -> bool {
        self.slot
            .digest
            .iter()
            .zip(digest_words(&digest))
            .all(|(slot, word)| slot.load(Ordering::Relaxed) == word)
    }

    fn advertised_value_size(self) -> Option<usize> {
        matches!(
            self.slot.state.load(Ordering::Acquire),
            VALUE_PIPE_WRITING_VALUES
                | VALUE_PIPE_VALUES
                | VALUE_PIPE_UNAVAILABLE
                | VALUE_PIPE_PREFIX
        )
        .then(|| self.slot.byte_count.load(Ordering::Acquire))
    }
}

fn digest_words(digest: &[u8; 32]) -> impl Iterator<Item = u64> + '_ {
    digest
        .chunks(size_of::<u64>())
        .map(|bytes| u64::from_ne_bytes(bytes.try_into().expect("eight-byte chunk")))
}

pub(crate) struct ValuePipeOutput {
    byte_count: usize,
    digest: Option<[u8; 32]>,
}

pub(crate) struct ValuePipeWriter<'a, W> {
    inner: W,
    slot: Option<&'a ValuePipeSlot>,
    written: usize,
    digest: Option<Sha256>,
}

impl<W: Write> ValuePipeWriter<'_, W> {
    pub(crate) fn finish(self) -> ValuePipeOutput {
        ValuePipeOutput {
            byte_count: self.written,
            digest: self.digest.map(|digest| digest.finalize().into()),
        }
    }
}

impl<W: Write> Write for ValuePipeWriter<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if let Some(slot) = self.slot {
            // Publish before calling write, which can block waiting for the
            // consumer. Keep the allowance monotonic across partial writes.
            slot.byte_count
                .fetch_max(self.written.saturating_add(bytes.len()), Ordering::Release);
        }
        let written = self.inner.write(bytes)?;
        self.written += written;
        if let Some(digest) = &mut self.digest {
            digest.update(&bytes[..written]);
        }
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn pipe_input_limit(limit: usize) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("input exceeds the {limit} byte limit"),
    )
}

fn report_public_input_error(error: io::Error) -> i32 {
    eprintln!("jsh: value pipeline stdin: {error}");
    1
}

fn report_payload_unavailable() -> i32 {
    eprintln!("jsh: value pipeline: structured payload unavailable or exceeds transfer limits");
    1
}

fn write_value_payload(
    fd: RawFd,
    truncate: bool,
    encode: impl FnOnce(&mut ValuePayloadWriter) -> io::Result<()>,
) -> io::Result<()> {
    // Avoid even attempting a write that could raise SIGXFSZ. This is an
    // implementation file, so shell/user limits must never kill the producer
    // for what would otherwise be a successful write to stdout.
    let mut limit = std::mem::MaybeUninit::<libc::rlimit>::uninit();
    // SAFETY: getrlimit writes a valid rlimit on success.
    if unsafe { libc::getrlimit(libc::RLIMIT_FSIZE, limit.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let limit = unsafe { limit.assume_init() }.rlim_cur;
    let mut writer = ValuePayloadWriter {
        fd,
        offset: 0,
        limit: limit.min(value_wire::MAX_WIRE_BYTES as libc::rlim_t) as usize,
    };
    encode(&mut writer)?;
    // SAFETY: fd owns the private payload, and offset fits its wire cap.
    if truncate && unsafe { libc::ftruncate(fd, writer.offset as libc::off_t) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

struct ValuePayloadWriter {
    fd: RawFd,
    offset: usize,
    limit: usize,
}

impl Write for ValuePayloadWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit - self.offset {
            return Err(io::Error::other(
                "value payload exceeds the file size limit",
            ));
        }
        // SAFETY: the fd is kept open by the wire endpoint, and bytes is
        // readable up to the length specified here.
        let count = unsafe {
            libc::pwrite(
                self.fd,
                bytes.as_ptr().cast(),
                bytes.len(),
                self.offset as libc::off_t,
            )
        };
        if count < 0 {
            return Err(io::Error::last_os_error());
        }
        self.offset += count as usize;
        Ok(count as usize)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct ValuePayloadReader {
    fd: RawFd,
    offset: usize,
}

impl Read for ValuePayloadReader {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        // SAFETY: the fd is kept open by the wire endpoint, and bytes is
        // writable up to the length specified here.
        let count = unsafe {
            libc::pread(
                self.fd,
                bytes.as_mut_ptr().cast(),
                bytes.len(),
                self.offset as libc::off_t,
            )
        };
        if count < 0 {
            return Err(io::Error::last_os_error());
        }
        self.offset += count as usize;
        Ok(count as usize)
    }
}

/// A producer can fail while a later operation is pulling its rows. Keep
/// the producing stage attached through buffering and final output.
#[derive(Debug)]
pub(crate) struct StreamFailure {
    pub(crate) stage: Option<usize>,
    pub(crate) message: String,
}

impl From<String> for StreamFailure {
    fn from(message: String) -> Self {
        Self {
            stage: None,
            message,
        }
    }
}

impl std::fmt::Display for StreamFailure {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(&self.message)
    }
}

impl std::error::Error for StreamFailure {}

thread_local! {
    /// Why a lazy stage ended its stream early, until a consumer reports it.
    ///
    /// Stream items are plain values with no error variant, so a stage that fails
    /// while producing rows (a closure error at row N, a malformed line under
    /// `from-ndjson --strict`) ends its iterator and leaves the reason here. Code
    /// that drains a stream checks this before trusting what it collected, so a
    /// truncated input never passes for a complete one. Pipeline runners clear it
    /// on entry, so a failure from an abandoned pipeline cannot leak into the next.
    ///
    /// It is per thread: a pipeline's stages are built and drained on the thread
    /// running that pipeline (`par-each` workers receive owned chunks, never a
    /// stream), and unrelated pipelines on other threads, such as concurrent
    /// tests, cannot observe each other's failures.
    static STREAM_FAILURE: RefCell<Option<StreamFailure>> = const { RefCell::new(None) };
}

/// Record why a lazy stage stopped. The first failure wins: every later stage
/// only sees the truncated stream that failure left behind.
pub(crate) fn record_stream_failure(error: impl Into<StreamFailure>) {
    STREAM_FAILURE.with(|slot| {
        slot.borrow_mut().get_or_insert_with(|| error.into());
    });
}

/// Claim the pending failure, if any, so exactly one place reports it.
pub(crate) fn take_stream_failure() -> Option<String> {
    take_stream_error().map(|error| error.message)
}

pub(crate) fn take_stream_error() -> Option<StreamFailure> {
    STREAM_FAILURE.with(|slot| slot.borrow_mut().take())
}

fn stream_failure_pending() -> bool {
    STREAM_FAILURE.with(|slot| slot.borrow().is_some())
}

/// Preserve the producer's position when a later stage pulls a failed reader.
pub(crate) fn attribute_stream_failure(index: usize) {
    STREAM_FAILURE.with(|slot| {
        if let Some(error) = slot.borrow_mut().as_mut() {
            error.stage.get_or_insert(index);
        }
    });
}

/// Check that a drained stream completed before committing a result.
/// Leave the diagnostic pending so the pipeline runner can report it.
pub(crate) fn check_stream_completion() -> Result<(), i32> {
    if stream_failure_pending() {
        return Err(1);
    }
    match crate::signal::pending_status() {
        Some(status) => Err(status),
        None => Ok(()),
    }
}

/// Forget a failure that an earlier, abandoned pipeline left unreported.
pub(crate) fn clear_stream_failure() {
    take_stream_failure();
}

pub enum PipelineData {
    Empty,
    Bytes(Vec<u8>),
    Values(Vec<Value>),
    /// Lazy stream of values. Producers can yield rows without
    /// materializing the whole list. `into_values()` collects.
    Stream(ValueStream),
    /// A collection that prefix consumers can read lazily. Other consumers
    /// materialize it and handle it like `Values`, including native rendering.
    DeferredValues(ValueStream),
}

impl std::fmt::Debug for PipelineData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PipelineData::Empty => write!(f, "Empty"),
            PipelineData::Bytes(b) => write!(f, "Bytes({} bytes)", b.len()),
            PipelineData::Values(v) => write!(f, "Values({} items)", v.len()),
            PipelineData::Stream(_) => write!(f, "Stream(..)"),
            PipelineData::DeferredValues(_) => write!(f, "DeferredValues(..)"),
        }
    }
}

fn check_output() -> io::Result<()> {
    // A result computed from a truncated stream (a count, a saved file, a
    // rendered table) must not be presented as the pipeline's answer.
    if let Some(error) = take_stream_error() {
        return Err(io::Error::other(error));
    }
    if crate::signal::pending_status().is_some() {
        return Err(io::Error::from(io::ErrorKind::Interrupted));
    }
    Ok(())
}

/// A one-shot reduction has exactly one numeric result. Keep the usual
/// signal, stream and descriptor checks, but write a complete line without
/// a one-element vector, a line buffer or the table renderer.
pub(crate) fn write_number(value: Value) -> io::Result<()> {
    check_output()?;
    let mut output = stdout_destination()?;
    if let Value::Int(n) = value {
        // A signed i64 needs at most 20 bytes plus the newline.
        let mut line = [0u8; 21];
        let mut rest = &mut line[..];
        writeln!(rest, "{n}")?;
        let len = 21 - rest.len();
        output.write_all(&line[..len])
    } else {
        debug_assert!(matches!(value, Value::Float(_)));
        output.write_all(format!("{}\n", value.display_text()).as_bytes())
    }
}

impl PipelineData {
    /// Keep the existing byte representation used across shell process boundaries.
    pub(crate) fn write_fork_output(&self, mut output: impl Write) -> io::Result<()> {
        match self {
            Self::Empty => Ok(()),
            Self::Bytes(bytes) => output.write_all(bytes),
            Self::Values(values) => write_fork_values(output, values.iter(), false),
            Self::Stream(_) | Self::DeferredValues(_) => {
                unreachable!("materialized before rendering stdout")
            }
        }
    }

    /// Coerce to `Vec<Value>`. Bytes are parsed as JSON (array or NDJSON).
    /// Streams are drained.
    pub fn into_values(self) -> Result<Vec<Value>, i32> {
        match self {
            PipelineData::Empty => Ok(Vec::new()),
            PipelineData::Values(v) => Ok(v),
            PipelineData::Stream(it) | PipelineData::DeferredValues(it) => {
                let values: Vec<Value> = it.collect();
                // A stage that failed ended the stream early. Computing over the
                // remainder would present partial input as complete, so fail and
                // leave the message pending for whoever reports this pipeline.
                check_stream_completion()?;
                Ok(values)
            }
            PipelineData::Bytes(b) => {
                use crate::value::JsonValueInput;
                let text = std::str::from_utf8(&b).map_err(|error| {
                    eprintln!(
                        "jsh: invalid UTF-8 at byte {} in JSON input",
                        error.valid_up_to() + 1
                    );
                    1
                })?;
                let s = text.trim();
                if s.is_empty() {
                    return Ok(Vec::new());
                }
                let document_error = match serde_json::from_str(s) {
                    Ok(JsonValueInput(value)) => {
                        return Ok(match value {
                            Value::List(items) => items,
                            other => vec![other],
                        })
                    }
                    Err(error) => error,
                };
                // NDJSON
                let mut out = Vec::new();
                for (index, line) in text.lines().enumerate() {
                    let line = line.trim();
                    if line.is_empty() {
                        continue;
                    }
                    match serde_json::from_str(line) {
                        Ok(JsonValueInput(v)) => out.push(v),
                        Err(_) if out.is_empty() => {
                            eprintln!("jsh: cannot parse pipeline input as JSON: {document_error}");
                            return Err(1);
                        }
                        Err(error) => {
                            eprintln!("jsh: cannot parse pipeline input as JSON (record on line {}): {error}", index + 1);
                            return Err(1);
                        }
                    }
                }
                Ok(out)
            }
        }
    }

    /// Return a uniform iterator over values regardless of variant. Bytes are
    /// eagerly decoded; Stream is consumed lazily.
    pub fn into_value_iter(self) -> Result<ValueStream, i32> {
        match self {
            PipelineData::Stream(it) => Ok(it),
            other => {
                let vs = other.into_values()?;
                Ok(Box::new(vs.into_iter()))
            }
        }
    }

    /// Leave a deferred collection lazy only when the caller can control how
    /// many rows it requests and handle failure before exposing its result.
    pub(crate) fn into_prefix_iter(self) -> Result<ValueStream, i32> {
        match self {
            Self::DeferredValues(values) => Ok(values),
            other => other.into_value_iter(),
        }
    }

    pub(crate) fn take_prefix(self, count: usize) -> Result<Self, i32> {
        let rows = match self {
            Self::Stream(values) | Self::DeferredValues(values) => {
                let rows = values.take(count).collect();
                check_stream_completion()?;
                rows
            }
            other => {
                let mut rows = other.into_values()?;
                rows.truncate(count);
                rows
            }
        };
        Ok(Self::Values(rows))
    }

    pub(crate) fn materialize_deferred_values(self) -> Result<Self, i32> {
        match self {
            deferred @ Self::DeferredValues(_) => deferred.into_values().map(Self::Values),
            other => Ok(other),
        }
    }

    /// Transform each value without pulling from a lazy stream until requested.
    /// Byte input is decoded eagerly, preserving the normal JSON boundary errors.
    pub fn map_values<F>(self, map: F) -> Result<Self, i32>
    where
        F: FnMut(Value) -> Value + Send + 'static,
    {
        match self {
            Self::Stream(values) => Ok(Self::Stream(Box::new(values.map(map)))),
            other => Ok(Self::Values(
                other.into_values()?.into_iter().map(map).collect(),
            )),
        }
    }

    /// Filter values while retaining laziness for streaming inputs.
    pub fn filter_values<F>(self, predicate: F) -> Result<Self, i32>
    where
        F: FnMut(&Value) -> bool + Send + 'static,
    {
        match self {
            Self::Stream(values) => Ok(Self::Stream(Box::new(values.filter(predicate)))),
            other => Ok(Self::Values(
                other.into_values()?.into_iter().filter(predicate).collect(),
            )),
        }
    }

    /// End a lazy stream as soon as the shell has a pending interrupt or
    /// termination request.
    ///
    /// A value pipeline runs inside the shell process, so nothing else stops
    /// `range 0..100000000 | count` when Ctrl-C or SIGTERM arrives: the signal
    /// handlers only latch a flag for the executor to act on between commands.
    /// Pipeline runners wrap every stage's output in this check (an atomic load
    /// per row); sinks then see the latched signal and report the interruption
    /// instead of a result computed from part of the input.
    pub fn interruptible(self) -> Self {
        self.interruptible_at(None)
    }

    pub(crate) fn interruptible_at(self, stage: Option<usize>) -> Self {
        let check = |mut values: ValueStream| -> ValueStream {
            Box::new(
                std::iter::from_fn(move || {
                    if crate::signal::pending_status().is_some() {
                        return None;
                    }
                    let value = values.next();
                    if value.is_none() {
                        // Attribute on the first iterator to see the failure.
                        // Successful rows need no thread-local access.
                        if let Some(index) = stage {
                            attribute_stream_failure(index);
                        }
                    }
                    value
                })
                .fuse(),
            )
        };
        match self {
            Self::Stream(values) => Self::Stream(check(values)),
            Self::DeferredValues(values) => Self::DeferredValues(check(values)),
            other => other,
        }
    }

    /// Whether the variant is a lazy Stream (useful for short-circuit ops).
    pub fn is_stream(&self) -> bool {
        matches!(self, PipelineData::Stream(_))
    }

    /// Render the public bytes of a pipeline result.
    /// - `Values` / `Stream` → pretty JSON array
    /// - `Bytes` → passthrough
    /// - `Empty` → empty
    pub fn into_bytes(self) -> Vec<u8> {
        match self {
            PipelineData::Empty => Vec::new(),
            PipelineData::Bytes(b) => b,
            PipelineData::Values(vs) => values_to_pretty_json_bytes(&vs),
            PipelineData::Stream(it) | PipelineData::DeferredValues(it) => pretty_json_bytes(it),
        }
    }

    /// Print to stdout. Values use `Display` (table / record / scalar).
    /// Streams print each value on its own line as they arrive so a long
    /// pipeline doesn't have to buffer everything before any output.
    pub fn write_to_stdout(self) -> io::Result<()> {
        check_output()?;
        if let Self::DeferredValues(values) = self {
            return Self::Values(values.collect()).write_to_stdout();
        }
        if matches!(&self, PipelineData::Empty)
            || matches!(&self, PipelineData::Values(values) if values.is_empty())
        {
            return Ok(());
        }
        let mut output = io::LineWriter::new(stdout_destination()?);
        match self {
            PipelineData::Empty => {}
            PipelineData::Bytes(bytes) => output.write_all(&bytes)?,
            PipelineData::Values(values) => {
                if values.len() == 1 {
                    // A scalar's display form has no line ending of its own;
                    // without one, `range 1..5 | math sum; echo next` printed
                    // `15next`. Records and tables already end their lines.
                    let mut tracked = LastByte::new(&mut output);
                    write!(tracked, "{}", values[0])?;
                    if tracked.last.is_some_and(|byte| byte != b'\n') {
                        output.write_all(b"\n")?;
                    }
                } else if values.iter().all(|value| value.is_record()) {
                    write!(output, "{}", crate::value::render_table(&values))?;
                } else {
                    for value in values {
                        writeln!(output, "{}", value.display_text())?;
                    }
                }
            }
            PipelineData::Stream(values) => {
                for value in values {
                    writeln!(output, "{}", value.display_text())?;
                }
                // Rows before a failing one are already out, as with any
                // stream; the failure still decides the pipeline's status.
                if let Some(error) = take_stream_error() {
                    output.flush()?;
                    return Err(io::Error::other(error));
                }
                if crate::signal::pending_status().is_some() {
                    output.flush()?;
                    return Err(io::Error::from(io::ErrorKind::Interrupted));
                }
            }
            PipelineData::DeferredValues(_) => unreachable!("materialized before rendering stdout"),
        }
        output.flush()
    }
}

/// Bind each write to this exact destination. The process-wide stdout
/// buffer retains bytes after a failed flush (e.g. /dev/full). Restoring
/// fd 1 would otherwise leak those bytes into the next command's output.
pub(crate) fn stdout_destination() -> io::Result<std::fs::File> {
    use std::os::fd::FromRawFd;
    io::stdout().flush()?;
    // SAFETY: fcntl returns a new descriptor owned by the resulting File.
    let descriptor = unsafe { nix::libc::fcntl(1, nix::libc::F_DUPFD_CLOEXEC, 3) };
    if descriptor < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { std::fs::File::from_raw_fd(descriptor) })
}

/// Forwards writes while remembering the final byte, so a rendered value can
/// be terminated with a newline without first buffering its whole text.
struct LastByte<W> {
    inner: W,
    last: Option<u8>,
}

impl<W> LastByte<W> {
    fn new(inner: W) -> Self {
        Self { inner, last: None }
    }
}

impl<W: Write> Write for LastByte<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(buf)?;
        if written > 0 {
            self.last = Some(buf[written - 1]);
        }
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn values_to_pretty_json_bytes(vs: &[Value]) -> Vec<u8> {
    pretty_json_bytes(vs.iter())
}

fn pretty_json_bytes(values: impl Iterator<Item = impl Borrow<Value>>) -> Vec<u8> {
    let mut out = Vec::new();
    if write_pretty_json(&mut out, values, false).is_err() {
        out.clear();
        out.push(b'\n');
    }
    out
}

pub(crate) fn write_fork_range(
    output: impl Write,
    range: std::ops::RangeInclusive<i64>,
) -> io::Result<()> {
    write_fork_values(output, range.map(Value::Int), true)
}

fn write_fork_values(
    mut output: impl Write,
    mut values: impl Iterator<Item = impl Borrow<Value>>,
    interruptible: bool,
) -> io::Result<()> {
    if interruptible && crate::signal::pending_status().is_some() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let first = values.next();
    let second = values.next();
    if let (Some(value), None) = (&first, &second) {
        let value = value.borrow();
        if !value.is_record() {
            return writeln!(output, "{}", value.display_text());
        }
    }
    write_pretty_json(
        output,
        first.into_iter().chain(second).chain(values),
        interruptible,
    )
}

pub(crate) fn write_pretty_json(
    mut output: impl Write,
    values: impl Iterator<Item = impl Borrow<Value>>,
    interruptible: bool,
) -> io::Result<()> {
    use serde::ser::SerializeSeq;

    let mut serializer = serde_json::Serializer::pretty(&mut output);
    let mut sequence = serde::Serializer::serialize_seq(&mut serializer, None)?;
    for value in values {
        if interruptible && crate::signal::pending_status().is_some() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        sequence.serialize_element(&SerializableValue(value))?;
    }
    sequence.end()?;
    output.write_all(b"\n")
}

#[cfg(test)]
mod output_tests {
    use super::*;

    #[test]
    fn public_json_writer_matches_the_owned_projection() {
        let values = vec![
            Value::String("quoted \" café\n".into()),
            Value::Record(indexmap::indexmap! {
                "z".into() => Value::Binary(vec![0, 255]),
                "a".into() => Value::List(vec![
                    Value::Float(-0.0), Value::Float(f64::NAN), Value::Float(1.25e-40),
                ]),
            }),
            Value::Int(i64::MAX),
            Value::Bool(true),
            Value::Null,
        ];
        let projection: Vec<_> = values.iter().map(Value::to_json).collect();
        let mut expected = serde_json::to_vec_pretty(&projection).unwrap();
        expected.push(b'\n');
        assert_eq!(values_to_pretty_json_bytes(&values), expected);
        let stream = PipelineData::Stream(Box::new(values.into_iter()));
        assert_eq!(stream.into_bytes(), expected);
    }
}
