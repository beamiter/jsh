//! Text operations prepare templates and regexes once, then transform rows
//! without converting structured results to a private string encoding.
use super::{
    levenshtein, parse_cell_path, resolve_cell_path, PathSeg, PipelineData, ShellState, Value,
};
use indexmap::IndexMap;
use std::fmt::Write;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

fn text(value: Value) -> String {
    match value {
        Value::String(s) => s,
        other => other.to_display_string(),
    }
}

/// Split the current row on demand. Only the current string and its position
/// are needed even when one input contains millions of lines.
fn split_rows(input: PipelineData, separator: String, lines: bool) -> Result<PipelineData, i32> {
    let streaming = input.is_stream();
    let mut source = input.into_value_iter()?.fuse().peekable();
    let mut current: Option<String> = None;
    let mut offset = 0;
    let mut initial = true;
    let pieces = std::iter::from_fn(move || {
        if current.is_none() {
            current = Some(text(source.next()?));
            offset = 0;
            initial = true;
        }
        let row = current.as_ref()?;
        let rest = &row[offset..];
        if separator.is_empty() {
            // str::split("") includes both empty boundary segments.
            if initial {
                initial = false;
                return Some(Value::String(String::new()));
            }
            if let Some(ch) = rest.chars().next() {
                offset += ch.len_utf8();
                return Some(Value::String(ch.to_string()));
            }
        } else if let Some(pos) = rest.find(&separator) {
            offset += pos + separator.len();
            return Some(Value::String(rest[..pos].to_owned()));
        }
        // "lines" operates on the values joined by LF, dropping just the
        // final empty segment. A nonempty segment needs no lookahead.
        if lines && rest.is_empty() && source.peek().is_none() {
            return None;
        }
        let last = if offset == 0 {
            current.take()?
        } else {
            let last = rest.to_owned();
            current = None;
            last
        };
        Some(Value::String(last))
    })
    .fuse();
    if streaming {
        Ok(PipelineData::Stream(Box::new(pieces)))
    } else {
        Ok(PipelineData::Values(pieces.collect()))
    }
}

fn bytes_as_text(input: PipelineData) -> PipelineData {
    match input {
        PipelineData::Bytes(b) => PipelineData::Values(vec![Value::String(
            String::from_utf8(b)
                .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()),
        )]),
        other => other,
    }
}

pub(super) fn vb_lines(
    input: PipelineData,
    _args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    split_rows(bytes_as_text(input), "\n".into(), true)
}

pub(super) fn vb_split(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let Some(sub @ ("row" | "column")) = args.first().map(String::as_str) else {
        eprintln!("split: expected 'row' or 'column' subcommand");
        return Err(1);
    };
    let Some(sep) = args.get(1).cloned() else {
        eprintln!("split {sub}: missing separator");
        return Err(1);
    };
    let input = bytes_as_text(input);
    if sub == "row" {
        return split_rows(input, sep, false);
    }
    let names = args[2..].to_vec();
    input.map_values(move |v| {
        let mut rec = IndexMap::new();
        for (i, p) in text(v).split(&sep).enumerate() {
            let key = names
                .get(i)
                .cloned()
                .unwrap_or_else(|| format!("column{}", i + 1));
            rec.insert(key, Value::String(p.to_string()));
        }
        Value::Record(rec)
    })
}

pub(super) fn vb_format(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let Some(template) = args.first() else {
        eprintln!("format: missing template");
        return Err(1);
    };
    enum Part {
        Literal(String),
        Field(Vec<PathSeg>),
    }
    let capacity = template.len();
    let mut parts = Vec::new();
    let mut rest = template.as_str();
    while let Some((literal, suffix)) = rest.split_once('{') {
        let Some((key, tail)) = suffix.split_once('}') else {
            break;
        };
        if !literal.is_empty() {
            parts.push(Part::Literal(literal.to_owned()));
        }
        let path = if key.is_empty() || key == "$it" {
            Vec::new()
        } else {
            parse_cell_path(key.trim_start_matches('$'))
        };
        parts.push(Part::Field(path));
        rest = tail;
    }
    if !rest.is_empty() {
        parts.push(Part::Literal(rest.to_owned()));
    }
    input.map_values(move |row| {
        let mut out = String::with_capacity(capacity);
        for part in &parts {
            match part {
                Part::Literal(s) => out.push_str(s),
                Part::Field(path) => {
                    if let Some(value) = resolve_cell_path(&row, path) {
                        write!(out, "{}", value.display_text()).expect("write to string");
                    }
                }
            }
        }
        Value::String(out)
    })
}

type TextOp = Box<dyn Fn(&str) -> Value + Send>;

#[derive(Clone, Copy)]
enum Align {
    Left,
    Right,
    Center,
}

fn padding(
    name: &str,
    width: &str,
    character: &str,
    align: Align,
    display: bool,
) -> Result<TextOp, i32> {
    let pad = if display {
        character.graphemes(true).next().unwrap_or(" ").to_owned()
    } else {
        character.chars().next().unwrap_or(' ').to_string()
    };
    let unit = if display { pad.width() } else { 1 };
    if unit == 0 {
        eprintln!("{name}: padding character must have positive display width");
        return Err(1);
    }
    let Some(width) = width.parse::<usize>().ok().filter(|n| {
        n.div_ceil(unit) <= crate::pipeline_data::MAX_VALUE_PIPE_INPUT_BYTES / pad.len()
    }) else {
        eprintln!("{name}: expected a non-negative width requiring at most 64 MiB of padding");
        return Err(1);
    };
    Ok(Box::new(move |s| {
        let length = if display {
            s.width()
        } else {
            s.chars().count()
        };
        let need = width.saturating_sub(length);
        let before = match align {
            Align::Right => need,
            Align::Left => 0,
            Align::Center => need / 2,
        };
        let after = need - before;
        // A wide grapheme cannot be split. Put spare spaces on the outside.
        let mut out = String::with_capacity(s.len() + need.div_ceil(unit) * pad.len());
        out.extend(std::iter::repeat_n(' ', before % unit));
        for _ in 0..before / unit {
            out.push_str(&pad);
        }
        out.push_str(s);
        for _ in 0..after / unit {
            out.push_str(&pad);
        }
        out.extend(std::iter::repeat_n(' ', after % unit));
        Value::String(out)
    }))
}

pub(super) fn vb_fill(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let mut pad = " ";
    let mut width = "0";
    let mut align = Align::Left;
    let mut display = false;
    let mut args = args.iter().map(String::as_str);
    let usage = || {
        eprintln!("fill: expected [-w WIDTH] [-c CHAR] [-a left|right|center] [--display-width]");
        2
    };
    while let Some(arg) = args.next() {
        match arg {
            "-c" | "--character" => pad = args.next().ok_or_else(usage)?,
            "-w" | "--width" => width = args.next().ok_or_else(usage)?,
            "-a" | "--alignment" => {
                align = match args.next() {
                    Some("left" | "l") => Align::Left,
                    Some("right" | "r") => Align::Right,
                    Some("center" | "c") => Align::Center,
                    _ => return Err(usage()),
                }
            }
            "--display-width" => display = true,
            _ => return Err(usage()),
        }
    }
    apply_text_op(input, padding("fill", width, pad, align, display)?)
}

fn replace_op(args: &[String]) -> Result<TextOp, i32> {
    let mut use_regex = false;
    let mut all = false;
    let mut positional = Vec::new();
    let mut options = true;
    for arg in args {
        match arg.as_str() {
            "--" if options => options = false,
            "-r" | "--regex" if options => use_regex = true,
            "-a" | "--all" if options => all = true,
            _ => positional.push(arg.to_owned()),
        }
    }
    let [from, to]: [String; 2] = positional.try_into().map_err(|_| {
        eprintln!("str replace: need <from> <to>");
        1
    })?;
    if use_regex {
        let rx = regex::Regex::new(&from).map_err(|e| {
            eprintln!("str replace: bad regex: {e}");
            1
        })?;
        Ok(Box::new(move |s| {
            let result = if all {
                rx.replace_all(s, to.as_str())
            } else {
                rx.replace(s, to.as_str())
            };
            Value::String(result.into_owned())
        }))
    } else {
        Ok(Box::new(move |s| Value::String(s.replace(&from, &to))))
    }
}

fn text_op(sub: &str, rest: &[String]) -> Result<TextOp, i32> {
    let arg = rest.first().cloned().unwrap_or_default();
    Ok(match sub {
        "trim" => Box::new(|s| Value::String(s.trim().to_owned())),
        "upcase" | "upper" => Box::new(|s| Value::String(s.to_uppercase())),
        "downcase" | "lower" => Box::new(|s| Value::String(s.to_lowercase())),
        "length" => match rest {
            [] => Box::new(|s| Value::Int(s.chars().count() as i64)),
            [mode] if mode == "--bytes" => Box::new(|s| Value::Int(s.len() as i64)),
            [mode] if mode == "--graphemes" => {
                Box::new(|s| Value::Int(s.graphemes(true).count() as i64))
            }
            [mode] if mode == "--width" => Box::new(|s| Value::Int(s.width() as i64)),
            _ => {
                eprintln!("str length: expected --bytes, --graphemes, --width, or no option");
                return Err(1);
            }
        },
        "contains" => Box::new(move |s| Value::Bool(s.contains(&arg))),
        "starts-with" => Box::new(move |s| Value::Bool(s.starts_with(&arg))),
        "ends-with" => Box::new(move |s| Value::Bool(s.ends_with(&arg))),
        "index-of" => Box::new(move |s| Value::Int(s.find(&arg).map_or(-1, |i| i as i64))),
        "replace" => return replace_op(rest),
        "split" => {
            let sep = rest.first().cloned().unwrap_or_else(|| " ".into());
            Box::new(move |s| {
                Value::List(s.split(&sep).map(|p| Value::String(p.to_owned())).collect())
            })
        }
        "pad-left" | "pad-right" => {
            let pad = rest.get(1).map_or(" ", String::as_str);
            let align = if sub == "pad-left" {
                Align::Right
            } else {
                Align::Left
            };
            return padding(&format!("str {sub}"), &arg, pad, align, false);
        }
        "reverse" => Box::new(|s| Value::String(s.graphemes(true).rev().collect())),
        "distance" => Box::new(move |s| Value::Int(levenshtein(s, &arg) as i64)),
        _ => {
            eprintln!("str: unknown subcommand '{sub}'");
            return Err(1);
        }
    })
}

pub(super) fn vb_str(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let Some((sub, rest)) = args.split_first() else {
        eprintln!("str: missing subcommand");
        return Err(1);
    };
    apply_text_op(input, text_op(sub, rest)?)
}

fn apply_text_op(input: PipelineData, op: TextOp) -> Result<PipelineData, i32> {
    match input {
        PipelineData::Empty => Ok(PipelineData::Empty),
        PipelineData::Bytes(b) => {
            let s = String::from_utf8_lossy(&b);
            Ok(PipelineData::Values(vec![op(s
                .strip_suffix('\n')
                .unwrap_or(&s))]))
        }
        other => other.map_values(move |row| op(&text(row))),
    }
}

pub(super) fn vb_parse(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    // `parse [-r|--regex] <pattern>`. With -r the pattern is a raw regex with
    // named captures; without -r the pattern uses `{field}` templates.
    let mut use_regex = false;
    let mut positional: Vec<&String> = Vec::new();
    for a in args {
        match a.as_str() {
            "-r" | "--regex" => use_regex = true,
            _ => positional.push(a),
        }
    }
    let pat = match positional.first() {
        Some(p) => *p,
        None => {
            eprintln!("parse: missing pattern");
            return Err(1);
        }
    };
    let (rx, names) = if use_regex {
        let rx = match regex::Regex::new(pat) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("parse: bad regex: {}", e);
                return Err(1);
            }
        };
        let names: Vec<String> = rx
            .capture_names()
            .enumerate()
            .filter_map(|(i, n)| {
                n.map(|s| s.to_string()).or_else(|| {
                    if i > 0 {
                        Some(format!("capture{}", i))
                    } else {
                        None
                    }
                })
            })
            .collect();
        (rx, names)
    } else {
        match template_to_regex(pat) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("parse: bad template: {}", e);
                return Err(1);
            }
        }
    };
    let parse = move |line: &str| {
        let caps = rx.captures(line)?;
        let mut rec = IndexMap::with_capacity(names.len());
        for (i, name) in names.iter().enumerate() {
            let val = caps.get(i + 1).map(|m| m.as_str()).unwrap_or_default();
            rec.insert(name.clone(), Value::String(val.to_owned()));
        }
        Some(Value::Record(rec))
    };
    match input {
        PipelineData::Bytes(b) => Ok(PipelineData::Values(
            String::from_utf8_lossy(&b)
                .lines()
                .filter_map(parse)
                .collect(),
        )),
        PipelineData::Stream(values) => Ok(PipelineData::Stream(Box::new(
            values.filter_map(move |v| parse(&text(v))),
        ))),
        other => Ok(PipelineData::Values(
            other
                .into_values()?
                .into_iter()
                .filter_map(|v| parse(&text(v)))
                .collect(),
        )),
    }
}

fn template_to_regex(template: &str) -> Result<(regex::Regex, Vec<String>), String> {
    let mut rx = String::from("^");
    let mut names = Vec::new();
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '{' {
            let mut name = String::new();
            while let Some(&nc) = chars.peek() {
                chars.next();
                if nc == '}' {
                    break;
                }
                name.push(nc);
            }
            if name.is_empty() {
                return Err("empty {} capture".into());
            }
            rx.push_str(&format!("(?P<{}>.*?)", name));
            names.push(name);
        } else {
            // Escape regex metachars
            if "\\.+*?^$()[]|".contains(c) {
                rx.push('\\');
            }
            rx.push(c);
        }
    }
    rx.push('$');
    regex::Regex::new(&rx)
        .map(|r| (r, names))
        .map_err(|e| e.to_string())
}
