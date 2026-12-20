/// Structured data pipeline: JSON-based data processing builtins.
use serde_json::Value;
use std::borrow::Cow;
use std::collections::HashSet;
use std::io::{self, BufRead, IsTerminal, Write};
use unicode_width::UnicodeWidthStr;

/// Read JSON from stdin (array or newline-delimited objects).
pub fn read_json_stdin() -> Vec<Value> {
    if io::stdin().is_terminal() {
        eprintln!("jsh: this command requires piped JSON input");
        return Vec::new();
    }
    let stdin = io::stdin();
    let mut input = String::new();
    for line in stdin.lock().lines() {
        match line {
            Ok(l) => {
                input.push_str(&l);
                input.push('\n');
            }
            Err(_) => break,
        }
    }
    let input = input.trim();
    if input.is_empty() {
        return Vec::new();
    }

    // Try parsing as JSON array first
    if let Ok(Value::Array(arr)) = serde_json::from_str(input) {
        return arr;
    }

    // Try newline-delimited JSON
    let mut records = Vec::new();
    for line in input.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Ok(val) = serde_json::from_str(line) {
            records.push(val);
        }
    }
    records
}

/// Filter records by field comparison.
pub fn filter_where(records: &[Value], field: &str, op: &str, value: &str) -> Vec<Value> {
    records
        .iter()
        .filter(|record| {
            let field_val = record.get(field);
            match field_val {
                Some(v) => compare_value(v, op, value),
                None => false,
            }
        })
        .cloned()
        .collect()
}

fn compare_value(v: &Value, op: &str, rhs: &str) -> bool {
    let lhs_str = match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        _ => v.to_string(),
    };

    // Try numeric comparison
    let lhs_num = lhs_str.parse::<f64>().ok();
    let rhs_num = rhs.parse::<f64>().ok();

    match op {
        "==" | "=" => lhs_str == rhs,
        "!=" => lhs_str != rhs,
        ">" | "-gt" => {
            if let (Some(l), Some(r)) = (lhs_num, rhs_num) {
                l > r
            } else {
                lhs_str.as_str() > rhs
            }
        }
        ">=" | "-ge" => {
            if let (Some(l), Some(r)) = (lhs_num, rhs_num) {
                l >= r
            } else {
                lhs_str.as_str() >= rhs
            }
        }
        "<" | "-lt" => {
            if let (Some(l), Some(r)) = (lhs_num, rhs_num) {
                l < r
            } else {
                lhs_str.as_str() < rhs
            }
        }
        "<=" | "-le" => {
            if let (Some(l), Some(r)) = (lhs_num, rhs_num) {
                l <= r
            } else {
                lhs_str.as_str() <= rhs
            }
        }
        "=~" => lhs_str.contains(rhs),
        _ => false,
    }
}

/// Sort records by a field.
pub fn sort_by(records: &mut [Value], field: &str, reverse: bool) {
    records.sort_by(|a, b| {
        let va = a.get(field);
        let vb = b.get(field);
        let cmp = compare_json_values(va, vb);
        if reverse {
            cmp.reverse()
        } else {
            cmp
        }
    });
}

fn compare_json_values(a: Option<&Value>, b: Option<&Value>) -> std::cmp::Ordering {
    match (a, b) {
        (None, None) => std::cmp::Ordering::Equal,
        (None, Some(_)) => std::cmp::Ordering::Less,
        (Some(_), None) => std::cmp::Ordering::Greater,
        (Some(va), Some(vb)) => {
            // Try numeric comparison
            if let (Some(na), Some(nb)) = (va.as_f64(), vb.as_f64()) {
                return na.partial_cmp(&nb).unwrap_or(std::cmp::Ordering::Equal);
            }
            let sa = value_to_string(va);
            let sb = value_to_string(vb);
            sa.cmp(&sb)
        }
    }
}

fn value_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => String::new(),
        _ => v.to_string(),
    }
}

/// Project only selected fields.
pub fn select_fields(records: &[Value], fields: &[&str]) -> Vec<Value> {
    records
        .iter()
        .map(|record| {
            if let Value::Object(map) = record {
                let mut new_map = serde_json::Map::new();
                for &field in fields {
                    if let Some(v) = map.get(field) {
                        new_map.insert(field.to_string(), v.clone());
                    }
                }
                Value::Object(new_map)
            } else {
                record.clone()
            }
        })
        .collect()
}

/// Pretty-print records as an aligned table.
pub fn to_table(records: &[Value]) -> String {
    if records.is_empty() {
        return String::new();
    }

    // Collect all field names (preserving order from first record)
    let mut columns: Vec<String> = Vec::new();
    for record in records {
        if let Value::Object(map) = record {
            for key in map.keys() {
                if !columns.contains(key) {
                    columns.push(key.clone());
                }
            }
        }
    }
    if columns.is_empty() {
        return String::new();
    }

    // Build rows
    let mut rows: Vec<Vec<String>> = Vec::new();
    rows.push(columns.clone()); // header
    for record in records {
        let row: Vec<String> = columns
            .iter()
            .map(|col| record.get(col).map(value_to_string).unwrap_or_default())
            .collect();
        rows.push(row);
    }

    // Compute column widths
    let mut widths: Vec<usize> = columns.iter().map(|c| c.width()).collect();
    for row in &rows[1..] {
        for (i, cell) in row.iter().enumerate() {
            if i < widths.len() {
                widths[i] = widths[i].max(cell.width());
            }
        }
    }

    // Render
    let mut output = String::new();
    for (ri, row) in rows.iter().enumerate() {
        for (i, cell) in row.iter().enumerate() {
            if i > 0 {
                output.push_str("  ");
            }
            let w = widths.get(i).copied().unwrap_or(0);
            output.push_str(cell);
            output.push_str(&" ".repeat(w.saturating_sub(cell.width())));
        }
        output.push('\n');
        // Separator after header
        if ri == 0 {
            for (i, w) in widths.iter().enumerate() {
                if i > 0 {
                    output.push_str("  ");
                }
                output.push_str(&"-".repeat(*w));
            }
            output.push('\n');
        }
    }
    output
}

/// Read CSV from stdin (first record = headers).
pub fn read_csv_stdin() -> Vec<Value> {
    match read_csv_as_json(io::stdin().lock()) {
        Ok(records) => records,
        Err(error) => {
            eprintln!("from-csv: {error}");
            Vec::new()
        }
    }
}

fn read_csv_as_json(mut reader: impl io::Read) -> io::Result<Vec<Value>> {
    let mut input = Vec::new();
    reader.read_to_end(&mut input)?;
    let text = String::from_utf8_lossy(&input);
    let mut rows = csv_records(&text);
    let Some(headers) = rows.next().transpose()? else {
        return Ok(Vec::new());
    };
    let mut records = Vec::new();
    for row in rows {
        let mut fields = row?.fields.into_iter();
        let mut map = serde_json::Map::new();
        for header in &headers.fields {
            let field = fields.next().unwrap_or_default();
            let value = if let Ok(n) = field.parse::<f64>() {
                Value::Number(
                    serde_json::Number::from_f64(n).unwrap_or(serde_json::Number::from(0)),
                )
            } else {
                Value::String(field.into_owned())
            };
            map.insert(header.to_string(), value);
        }
        records.push(Value::Object(map));
    }
    Ok(records)
}

pub(crate) struct CsvRecord<'a> {
    pub fields: Vec<Cow<'a, str>>,
    pub blank: bool,
}

/// Read a header and logical records with unique column names and no extra
/// cells. Importers can pad short rows with empty cells.
pub(crate) fn csv_records(input: &str) -> impl Iterator<Item = io::Result<CsvRecord<'_>>> {
    csv_records_with_blank_policy(input, false)
}

/// Read only the header and the first nonblank data record for field inference.
pub(crate) fn csv_header_and_sample(
    input: &str,
) -> io::Result<Option<(CsvRecord<'_>, Option<CsvRecord<'_>>)>> {
    let mut records = csv_records_with_blank_policy(input, true);
    let Some(header) = records.next().transpose()? else {
        return Ok(None);
    };
    Ok(Some((header, records.next().transpose()?)))
}

/// Shared validation for contiguous documents and file records. Logical row
/// numbers count blank records and ignore embedded line breaks.
#[derive(Default)]
pub(crate) struct CsvSchema {
    record_number: usize,
    header_width: Option<usize>,
}

impl CsvSchema {
    pub(crate) fn parse<'a>(&mut self, input: &'a str) -> io::Result<(CsvRecord<'a>, &'a str)> {
        let mut fields = Vec::new();
        let (blank, rest) = self.visit_record(input, |_, field| fields.push(field))?;
        if self.header_width.is_none() {
            let mut names = HashSet::new();
            for name in &fields {
                if !names.insert(name.as_ref()) {
                    return Err(self.invalid(format!("duplicate column {name:?}")));
                }
            }
            self.header_width = Some(fields.len());
        }
        Ok((CsvRecord { fields, blank }, rest))
    }

    fn invalid(&self, message: impl std::fmt::Display) -> io::Error {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("record {}: {message}", self.record_number),
        )
    }

    /// A streaming consumer can select columns without constructing a
    /// complete record. Still parse all fields and check the width
    /// before publishing any value to the consumer.
    pub(crate) fn visit_record<'a>(
        &mut self,
        input: &'a str,
        visit: impl FnMut(usize, Cow<'a, str>),
    ) -> io::Result<(bool, &'a str)> {
        self.record_number += 1;
        let (width, blank, rest) =
            parse_csv_record(input, visit).map_err(|detail| self.invalid(detail))?;
        self.check_width(width)?;
        Ok((blank, rest))
    }

    fn check_width(&self, width: usize) -> io::Result<()> {
        if let Some(expected) = self.header_width {
            if width > expected {
                return Err(
                    self.invalid(format!("expected at most {expected} fields, found {width}"))
                );
            }
        }
        Ok(())
    }

    const SHORT_RECORD_BYTES: usize = 64;

    /// Count a short unquoted row in the same pass that checks for
    /// non-ASCII bytes. Leave those rows to the ordinary UTF-8 decoder
    /// so that invalid bytes still take precedence over a width error.
    #[inline]
    pub(crate) fn count_ascii_record(&mut self, input: &[u8]) -> io::Result<Option<bool>> {
        if input.len() >= Self::SHORT_RECORD_BYTES {
            return Ok(None);
        }
        let mut mask = 0u8;
        let mut commas = 0;
        for &byte in input {
            mask |= byte;
            commas += usize::from(byte == b',');
        }
        if !mask.is_ascii() {
            return Ok(None);
        }
        self.record_number += 1;
        self.check_width(commas + 1)?;
        // str::trim also treats vertical tabs as whitespace.
        let blank = commas == 0 && input.iter().all(|b| b.is_ascii_whitespace() || *b == 11);
        Ok(Some(!blank))
    }

    /// Select one field of a complete record. The framing scanner has
    /// already seen every quote, including those after the selected cell.
    pub(crate) fn project_record<'a>(
        &mut self,
        input: &'a str,
        column: Option<usize>,
        quoted: bool,
    ) -> io::Result<(bool, Option<Cow<'a, str>>)> {
        let mut cell = None;
        if quoted {
            let (blank, rest) = self.visit_record(input, |i, value| {
                if column == Some(i) {
                    cell = Some(value);
                }
            })?;
            debug_assert!(rest.is_empty());
            return Ok((blank, cell));
        }
        self.record_number += 1;
        let mut start = 0;
        let mut index = 0;
        if input.len() < Self::SHORT_RECORD_BYTES {
            // A short row usually fits in a cache line. Avoid setting up
            // two separate searches for the selected cell and the tail.
            for (end, byte) in input.bytes().enumerate() {
                if byte == b',' {
                    if column == Some(index) {
                        cell = Some(Cow::Borrowed(input[start..end].trim()));
                    }
                    index += 1;
                    start = end + 1;
                }
            }
        } else {
            // Large text columns may dwarf the requested cell. Once it is
            // found, only count separators in the rest of the record.
            let mut commas = memchr::memchr_iter(b',', input.as_bytes());
            if let Some(column) = column {
                for end in commas.by_ref() {
                    if column == index {
                        cell = Some(Cow::Borrowed(input[start..end].trim()));
                        index += 1;
                        break;
                    }
                    index += 1;
                    start = end + 1;
                }
            }
            index += commas.count();
        }
        self.check_width(index + 1)?;
        // A comma always marks a nonblank record. Trimming also consumes
        // the final CR or LF retained by the streaming record reader.
        let blank = index == 0 && input.trim().is_empty();
        if column == Some(index) {
            cell = Some(Cow::Borrowed(input[start..].trim()));
        }
        Ok((blank, cell))
    }
}

fn csv_records_with_blank_policy(
    input: &str,
    skip_blank_data: bool,
) -> impl Iterator<Item = io::Result<CsvRecord<'_>>> {
    let mut rest = input.strip_prefix('\u{feff}').unwrap_or(input);
    let mut schema = CsvSchema::default();
    std::iter::from_fn(move || {
        if skip_blank_data && schema.header_width.is_some() {
            while let Some(remaining) = after_blank_csv_record(rest) {
                rest = remaining;
                schema.record_number += 1;
            }
        }
        if rest.is_empty() {
            return None;
        }
        let input = std::mem::take(&mut rest);
        Some(schema.parse(input).map(|(record, remaining)| {
            rest = remaining;
            record
        }))
    })
}

fn after_blank_csv_record(input: &str) -> Option<&str> {
    let rest = input.trim_start_matches(csv_padding);
    match rest.as_bytes().first() {
        Some(b'\n') => Some(&rest[1..]),
        Some(b'\r') => Some(rest[1..].strip_prefix('\n').unwrap_or(&rest[1..])),
        None if !input.is_empty() => Some(rest),
        _ => None,
    }
}

fn parse_csv_record<'a>(
    mut rest: &'a str,
    mut visit: impl FnMut(usize, Cow<'a, str>),
) -> Result<(usize, bool, &'a str), &'static str> {
    let mut index = 0;
    let mut blank = true;
    let remaining = loop {
        rest = rest.trim_start_matches(csv_padding);
        if let Some(quoted) = rest.strip_prefix('"') {
            let (field, remaining) = parse_quoted_csv_field(quoted)?;
            visit(index, field);
            rest = remaining.trim_start_matches(csv_padding);
            blank = false;
        } else {
            // All structural characters are ASCII, so a match is always a
            // UTF-8 boundary. The leading padding has already been removed.
            let end = rest
                .as_bytes()
                .iter()
                .position(|byte| matches!(byte, b',' | b'"' | b'\r' | b'\n'))
                .unwrap_or(rest.len());
            let (field, remaining) = rest.split_at(end);
            if remaining.starts_with('"') {
                return Err("quote inside an unquoted field");
            }
            let field = field.trim_end();
            visit(index, Cow::Borrowed(field));
            rest = remaining;
            blank &= field.is_empty();
        }
        index += 1;

        match rest.as_bytes().first() {
            Some(b',') => {
                rest = &rest[1..];
                blank = false;
            }
            Some(b'\n') => break &rest[1..],
            Some(b'\r') => break rest[1..].strip_prefix('\n').unwrap_or(&rest[1..]),
            None => break rest,
            _ => return Err("expected a delimiter after the closing quote"),
        }
    };
    Ok((index, blank, remaining))
}

// Preserve the historical tolerance for padding around unquoted cells, plus
// optional padding outside quotes. Newlines still delimit an unquoted record.
fn csv_padding(c: char) -> bool {
    c.is_whitespace() && !matches!(c, '\r' | '\n')
}

fn parse_quoted_csv_field(mut rest: &str) -> Result<(Cow<'_, str>, &str), &'static str> {
    let mut decoded = None::<String>;
    loop {
        let quote = rest.find('"').ok_or("unterminated quoted field")?;
        let (piece, after_quote) = (&rest[..quote], &rest[quote + 1..]);
        if let Some(remaining) = after_quote.strip_prefix('"') {
            let decoded = decoded.get_or_insert_with(String::new);
            decoded.push_str(piece);
            decoded.push('"');
            rest = remaining;
        } else {
            let field = match decoded {
                Some(mut decoded) => {
                    decoded.push_str(piece);
                    Cow::Owned(decoded)
                }
                None => Cow::Borrowed(piece),
            };
            return Ok((field, after_quote));
        }
    }
}

/// Group records by a field value.
pub fn group_by(records: &[Value], field: &str) -> Value {
    let mut groups: serde_json::Map<String, Value> = serde_json::Map::new();
    for record in records {
        let key = record
            .get(field)
            .map(value_to_string)
            .unwrap_or_else(|| "null".to_string());
        let entry = groups
            .entry(key)
            .or_insert_with(|| Value::Array(Vec::new()));
        if let Value::Array(arr) = entry {
            arr.push(record.clone());
        }
    }
    Value::Object(groups)
}

/// Deduplicate records by entire record or by a specific field.
pub fn unique(records: &[Value], field: Option<&str>) -> Vec<Value> {
    let mut seen = std::collections::HashSet::new();
    let mut result = Vec::new();
    for record in records {
        let key = match field {
            Some(f) => record.get(f).map(|v| v.to_string()).unwrap_or_default(),
            None => record.to_string(),
        };
        if seen.insert(key) {
            result.push(record.clone());
        }
    }
    result
}

/// Count the number of records.
pub fn count(records: &[Value]) -> usize {
    records.len()
}

/// Perform a math operation (sum, avg, min, max) on a numeric field.
pub fn math_op(records: &[Value], op: &str, field: &str) -> Option<f64> {
    let values: Vec<f64> = records
        .iter()
        .filter_map(|r| r.get(field))
        .filter_map(|v| {
            v.as_f64()
                .or_else(|| value_to_string(v).parse::<f64>().ok())
        })
        .collect();
    if values.is_empty() {
        return None;
    }
    match op {
        "sum" => Some(values.iter().sum()),
        "avg" => Some(values.iter().sum::<f64>() / values.len() as f64),
        "min" => values.iter().copied().reduce(f64::min),
        "max" => values.iter().copied().reduce(f64::max),
        _ => None,
    }
}

/// Write JSON array to stdout.
pub fn write_json_stdout(records: &[Value]) {
    let out = serde_json::to_string_pretty(records).unwrap_or_default();
    let stdout = io::stdout();
    let mut handle = stdout.lock();
    handle.write_all(out.as_bytes()).ok();
    handle.write_all(b"\n").ok();
}

#[cfg(test)]
mod csv_projection_tests {
    use super::CsvSchema;

    #[test]
    fn counting_short_ascii_rows_preserves_width_and_blank_semantics() {
        let mut rows = CsvSchema::default();
        rows.parse("a,b\n").unwrap();
        for byte in 0u8..=127 {
            if matches!(byte, b'"' | b'\r' | b'\n') {
                continue;
            }
            let expected = !char::from(byte).is_whitespace();
            assert_eq!(
                rows.count_ascii_record(&[byte, b'\n']).unwrap(),
                Some(expected)
            );
        }
        let mut rows = CsvSchema::default();
        rows.parse("a,b\n").unwrap();
        assert_eq!(rows.count_ascii_record(b" , \r").unwrap(), Some(true));
        assert_eq!(rows.count_ascii_record(b",,\xff").unwrap(), None);
        assert_eq!(rows.count_ascii_record("二,3".as_bytes()).unwrap(), None);
        assert_eq!(rows.count_ascii_record(&[b'x'; 64]).unwrap(), None);
        assert_eq!(
            rows.count_ascii_record(b",,").unwrap_err().to_string(),
            "record 3: expected at most 2 fields, found 3"
        );
    }

    #[test]
    fn selecting_a_column_agrees_with_full_records_and_error_locations() {
        for column in [None, Some(0), Some(1), Some(2)] {
            let mut records = CsvSchema::default();
            let mut projected = CsvSchema::default();
            records.parse("a,b,c\n").unwrap();
            projected.parse("a,b,c\n").unwrap();
            for input in [
                "\n",
                "\r",
                " \t\u{2003}\n",
                " , \r",
                ",,\n",
                "one",
                "one,",
                "one,two,\r",
                "\u{2002}one\t, 二 ,\u{a0}3\u{a0}\n",
                "a,\"b,b\",\"c\"\n",
                "\"a\\b\",\"x\"\"y\nq\",c\n",
                "a,b,mis\"placed\n",
                "a,\"b\"x,c\n",
                "a,b,c,d\n",
                "a,b,c,\"d\"",
                "a,b,unterminated\"",
            ] {
                let expected = records
                    .parse(input)
                    .map(|(row, rest)| {
                        assert!(rest.is_empty());
                        (row.blank, column.and_then(|i| row.fields.get(i).cloned()))
                    })
                    .map_err(|err| err.to_string());
                let actual = projected
                    .project_record(input, column, input.contains('"'))
                    .map_err(|err| err.to_string());
                assert_eq!(actual, expected, "{input:?} {column:?}");
            }
        }
    }
}
