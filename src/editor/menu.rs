//! Completion rendering follows the ranked order used for preview, movement
//! and acceptance. A separate sort by kind could highlight the wrong row.
use super::{centered_scroll_offset, history_panel_text, CompletionMenu};
use crate::completer::{self, Completion, CompletionKind};
use crossterm::{
    style::{
        Attribute, Color, Print, ResetColor, SetAttribute, SetBackgroundColor, SetForegroundColor,
    },
    QueueableCommand,
};
use std::io::{self, Write};
use unicode_segmentation::UnicodeSegmentation;

impl CompletionMenu {
    pub(super) fn new(
        completions: Vec<Completion>,
        word_start: usize,
        original_word: String,
    ) -> Self {
        Self {
            matches: (0..completions.len()).collect(),
            completions,
            selected: 0,
            word_start,
            original_word,
        }
    }

    pub(super) fn current(&self) -> Option<&Completion> {
        self.matches
            .get(self.selected)
            .map(|&i| &self.completions[i])
    }

    pub(super) fn refilter(&mut self, widen: bool) {
        self.selected = 0;
        // Appending a character cannot rescue a rejected subsequence.
        if widen {
            self.matches.clear();
            self.matches.extend(0..self.completions.len());
        }
        if !self.original_word.is_empty() {
            self.matches.retain(|&i| {
                completer::matches_subsequence(&self.completions[i].text, &self.original_word)
            });
        }
    }

    fn visible(&self, term_height: u16) -> usize {
        (usize::from(term_height) / 2).min(self.matches.len())
    }

    // Reserve room below the editable text, including the progress line
    // when the choices scroll. Leave at least one row for the caret.
    pub(super) fn rows(&self, term_height: u16) -> u16 {
        let visible = self.visible(term_height);
        // An exact wrap puts the caret on a blank row after the input.
        // Keep the text above that caret before adding a progress line.
        let show_progress = visible < self.matches.len() && visible + 2 < usize::from(term_height);
        visible as u16 + u16::from(show_progress)
    }

    pub(super) fn render(
        &self,
        out: &mut impl Write,
        term_width: u16,
        term_height: u16,
    ) -> io::Result<u16> {
        let total = self.matches.len();
        let width = usize::from(term_width);
        let visible = self.visible(term_height);
        if visible == 0 || width == 0 {
            return Ok(0);
        }
        let offset = centered_scroll_offset(self.selected, total, visible);
        let rows = self.rows(term_height);
        if usize::from(rows) > visible {
            let progress = format!("  {}/{} matches", self.selected + 1, total);
            out.queue(Print("\r\n"))?;
            out.queue(SetAttribute(Attribute::Dim))?;
            out.queue(Print(history_panel_text(&progress, width).0))?;
            out.queue(SetAttribute(Attribute::Reset))?;
        }

        // A visible marker works with NO_COLOR too. Drop the badge and
        // description before sacrificing the name on narrow terminals.
        let prefix: usize = if width >= 8 {
            4
        } else if width >= 2 {
            1
        } else {
            0
        };
        let available = width - prefix;
        let name_limit = if available >= 24 {
            available * 2 / 3
        } else {
            available
        };
        let items: Vec<_> = self.matches[offset..offset + visible]
            .iter()
            .map(|&i| {
                let comp = &self.completions[i];
                let (name, cells) = history_panel_text(&comp.display, name_limit);
                (comp, name, cells)
            })
            .collect();
        let name_width = items.iter().map(|(_, _, cells)| *cells).max().unwrap_or(0);
        let desc_limit = available.saturating_sub(name_width + 2);

        for (i, (comp, name, cells)) in items.into_iter().enumerate() {
            let selected = i + offset == self.selected;
            let (badge, kind) = match comp.kind {
                CompletionKind::Subcommand => ("S", "subcommand"),
                CompletionKind::Flag => ("F", "flag"),
                CompletionKind::Directory => ("/", "directory"),
                CompletionKind::File => (".", "file"),
                CompletionKind::Variable => ("$", "variable"),
                CompletionKind::Builtin => ("B", "builtin"),
                CompletionKind::Alias => ("A", "alias"),
                CompletionKind::Function => ("f", "function"),
                CompletionKind::Command => ("C", "command"),
                CompletionKind::Other => ("*", ""),
            };
            out.queue(Print("\r\n"))?;
            if selected {
                out.queue(SetBackgroundColor(Color::Rgb {
                    r: 50,
                    g: 50,
                    b: 80,
                }))?;
                out.queue(SetForegroundColor(Color::White))?;
                out.queue(SetAttribute(Attribute::Bold))?;
            } else if comp.is_dir {
                out.queue(SetForegroundColor(Color::Blue))?;
            }
            if prefix > 0 {
                out.queue(Print(if selected { "▸" } else { " " }))?;
            }
            if prefix == 4 {
                out.queue(Print(format!(" {badge} ")))?;
            }
            let matches = completer::match_positions(&name, &self.original_word);
            if matches.is_empty() {
                out.queue(Print(name))?;
            } else {
                let mut offsets = matches.into_iter().peekable();
                let mut underlined = false;
                for (offset, g) in name.grapheme_indices(true) {
                    let mut matched = false;
                    while offsets.next_if(|i| *i < offset + g.len()).is_some() {
                        matched = true;
                    }
                    if matched != underlined {
                        out.queue(SetAttribute(if matched {
                            Attribute::Underlined
                        } else {
                            Attribute::NoUnderline
                        }))?;
                        underlined = matched;
                    }
                    out.queue(Print(g))?;
                }
                if underlined {
                    out.queue(SetAttribute(Attribute::NoUnderline))?;
                }
            }
            if selected || comp.is_dir {
                out.queue(ResetColor)?;
                out.queue(SetAttribute(Attribute::Reset))?;
            }
            let desc = comp.description.as_deref().unwrap_or(kind);
            if desc_limit >= 4 && !desc.is_empty() {
                out.queue(Print(" ".repeat(name_width - cells + 2)))?;
                if selected {
                    out.queue(SetForegroundColor(Color::Cyan))?;
                } else {
                    out.queue(SetAttribute(Attribute::Dim))?;
                }
                out.queue(Print(history_panel_text(desc, desc_limit).0))?;
                out.queue(ResetColor)?;
                out.queue(SetAttribute(Attribute::Reset))?;
            }
        }
        Ok(rows)
    }
}
