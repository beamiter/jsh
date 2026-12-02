/// Data processing and transformation commands
/// Provides CSV, JSON, filtering, aggregation, and transformation utilities
use crate::environment::ShellState;
use crate::stream::for_each_stdin_line;
use std::collections::HashMap;
use std::io::IsTerminal;

/// filter - Keep only lines matching a pattern
pub fn builtin_filter(args: &[String]) -> i32 {
    filter(args, false)
}

pub(crate) fn filter(args: &[String], disposable_stdin_pipe: bool) -> i32 {
    if args.is_empty() {
        eprintln!("Usage: filter <pattern>");
        return 1;
    }
    if std::io::stdin().is_terminal() {
        eprintln!("filter: requires piped input, e.g.: cat file | filter <pattern>");
        return 1;
    }

    let pattern = &args[0];
    for_each_stdin_line("filter", disposable_stdin_pipe, |line| {
        if line.contains(pattern) {
            println!("{}", line);
        }
    })
}

/// map - Transform each line using a pattern
pub fn builtin_map(args: &[String]) -> i32 {
    map(args, false)
}

pub(crate) fn map(args: &[String], disposable_stdin_pipe: bool) -> i32 {
    if args.is_empty() {
        eprintln!("Usage: map <transform_pattern>");
        return 1;
    }
    if std::io::stdin().is_terminal() {
        eprintln!("map: requires piped input, e.g.: cat file | map <pattern>");
        return 1;
    }

    let pattern = &args[0];
    let placeholders = regex::Regex::new(r"\{([0-9]+)\}").expect("valid field placeholder pattern");
    for_each_stdin_line("map", disposable_stdin_pipe, |line| {
        // Zero-based whitespace-delimited fields are substituted into the
        // template once. Inserted field text is never treated as a template.
        let fields: Vec<&str> = line.split_whitespace().collect();
        let result = placeholders.replace_all(pattern, |capture: &regex::Captures<'_>| {
            capture[1]
                .parse::<usize>()
                .ok()
                .and_then(|index| fields.get(index).copied())
                .unwrap_or_else(|| capture.get(0).unwrap().as_str())
                .to_owned()
        });
        println!("{}", result);
    })
}

/// group-by - Group lines by a field
pub fn builtin_group_by(args: &[String], _state: &mut ShellState) -> i32 {
    if args.is_empty() {
        eprintln!("Usage: group-by <field_index>");
        return 1;
    }
    if std::io::stdin().is_terminal() {
        eprintln!("group-by: requires piped input, e.g.: cat file | group-by <field>");
        return 1;
    }

    let field_idx: usize = match args[0].parse() {
        Ok(n) => n,
        Err(_) => {
            eprintln!("Invalid field index");
            return 1;
        }
    };

    let mut groups: HashMap<String, Vec<String>> = HashMap::new();

    let status = for_each_stdin_line("group-by", false, |line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let key = if field_idx < fields.len() {
            fields[field_idx].to_string()
        } else {
            "unknown".to_string()
        };

        groups.entry(key).or_default().push(line);
    });
    if status != 0 {
        return status;
    }

    for (key, lines) in groups {
        println!("Group: {}", key);
        for line in lines {
            println!("  {}", line);
        }
    }

    0
}

/// select - Select specific fields from each line
pub fn builtin_select(args: &[String]) -> i32 {
    if args.is_empty() {
        eprintln!("Usage: select <field1> [field2] ...");
        return 1;
    }
    if std::io::stdin().is_terminal() {
        eprintln!("select: requires piped input, e.g.: cat file | select <fields>");
        return 1;
    }

    let indices: Vec<usize> = args.iter().filter_map(|s| s.parse().ok()).collect();

    if indices.is_empty() {
        eprintln!("No valid field indices provided");
        return 1;
    }

    for_each_stdin_line("select", false, |line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let selected: Vec<&str> = indices
            .iter()
            .filter_map(|&i| fields.get(i).copied())
            .collect();

        println!("{}", selected.join(" "));
    })
}

/// uniq - Remove duplicate consecutive lines
pub fn builtin_uniq(args: &[String]) -> i32 {
    uniq(args, false)
}

pub(crate) fn uniq(args: &[String], disposable_stdin_pipe: bool) -> i32 {
    if std::io::stdin().is_terminal() {
        eprintln!("uniq: requires piped input, e.g.: cat file | uniq");
        return 1;
    }
    let count = args.iter().any(|a| a == "-c");

    let mut prev: Option<String> = None;
    let mut count_val = 0;

    let status = for_each_stdin_line("uniq", disposable_stdin_pipe, |line| {
        if prev.as_ref() == Some(&line) {
            count_val += 1;
        } else {
            if let Some(previous) = &prev {
                if count {
                    println!("{} {}", count_val, previous);
                } else {
                    println!("{}", previous);
                }
            }
            prev = Some(line);
            count_val = 1;
        }
    });
    if status != 0 {
        return status;
    }

    if let Some(previous) = prev {
        if count {
            println!("{} {}", count_val, previous);
        } else {
            println!("{}", previous);
        }
    }

    0
}

/// shuffle - Randomly shuffle lines
pub fn builtin_shuffle(_args: &[String]) -> i32 {
    if std::io::stdin().is_terminal() {
        eprintln!("shuffle: requires piped input, e.g.: cat file | shuffle");
        return 1;
    }
    let mut lines = Vec::new();
    let status = for_each_stdin_line("shuffle", false, |line| lines.push(line));
    if status != 0 {
        return status;
    }

    // Simple shuffle using XORShift
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1);

    let mut rng = seed;
    for i in (1..lines.len()).rev() {
        rng = rng.wrapping_mul(1103515245).wrapping_add(12345);
        let j = (rng as usize) % (i + 1);
        lines.swap(i, j);
    }

    for line in lines {
        println!("{}", line);
    }

    0
}

/// dedupe - Remove all duplicates (unordered)
pub fn builtin_dedupe(_args: &[String]) -> i32 {
    dedupe(false)
}

pub(crate) fn dedupe(disposable_stdin_pipe: bool) -> i32 {
    if std::io::stdin().is_terminal() {
        eprintln!("dedupe: requires piped input, e.g.: cat file | dedupe");
        return 1;
    }
    use std::collections::HashSet;
    let mut seen = HashSet::new();

    for_each_stdin_line("dedupe", disposable_stdin_pipe, |line| {
        if seen.insert(line.clone()) {
            println!("{}", line);
        }
    })
}
