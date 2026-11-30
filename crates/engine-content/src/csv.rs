//! CSV for imports and exports (the contrib set): a small RFC 4180 reader
//! and writer with no dependency.
//!
//! * **Exports are safe to open in a spreadsheet.** A cell that starts with
//!   `=`, `+`, `-`, `@`, a tab or a carriage return is written with a `'`
//!   in front, so Excel, LibreOffice and Google Sheets show it as text and
//!   never run it as a formula (CSV formula injection). An import takes
//!   that `'` off again, so an export imports back unchanged.
//! * **Imports are bounded** by size and rows sized from the machine
//!   ([`Limits::for_machine`], `[limits] csv_import_mb`), checked before a
//!   row is parsed further.

/// What an import may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_bytes: usize,
    pub max_rows: usize,
}

impl Limits {
    /// Sized from the machine (`engine_core::limits`).
    pub fn for_machine() -> Limits {
        let l = engine_core::limits::current();
        Limits {
            max_bytes: l.csv_import_bytes as usize,
            max_rows: l.csv_import_rows,
        }
    }
}

/// A parsed file: the header's names (trimmed) and each record with the
/// line it starts on (the header is line 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    pub header: Vec<String>,
    pub rows: Vec<(usize, Vec<String>)>,
}

const TRIGGERS: [char; 6] = ['=', '+', '-', '@', '\t', '\r'];

/// `cell` as a spreadsheet will show it: text, never a formula.
pub fn defuse(cell: &str) -> std::borrow::Cow<'_, str> {
    if cell.starts_with(TRIGGERS) {
        std::borrow::Cow::Owned(format!("'{cell}"))
    } else {
        std::borrow::Cow::Borrowed(cell)
    }
}

/// The value an exported cell stood for ([`defuse`] undone).
pub fn restore(cell: &str) -> &str {
    match cell.strip_prefix('\'') {
        Some(rest) if rest.starts_with(TRIGGERS) => rest,
        _ => cell,
    }
}

/// Writes CSV: a UTF-8 byte order mark (so spreadsheets read accents
/// right), the header, then rows; `\r\n` line ends; cells defused and
/// quoted where needed.
pub struct Writer {
    out: String,
    width: usize,
}

impl Writer {
    pub fn new(header: &[&str]) -> Writer {
        let mut w = Writer {
            out: String::from("\u{feff}"),
            width: header.len(),
        };
        w.row(header);
        w
    }

    /// One record (padded or cut to the header's width).
    pub fn row(&mut self, cells: &[&str]) {
        for i in 0..self.width {
            if i > 0 {
                self.out.push(',');
            }
            let cell = defuse(cells.get(i).copied().unwrap_or(""));
            if cell.contains([',', '"', '\n', '\r']) || cell.starts_with(' ') || cell.ends_with(' ')
            {
                self.out.push('"');
                self.out.push_str(&cell.replace('"', "\"\""));
                self.out.push('"');
            } else {
                self.out.push_str(&cell);
            }
        }
        self.out.push_str("\r\n");
    }

    pub fn finish(self) -> String {
        self.out
    }
}

/// Parse `text` (a leading byte order mark is skipped; blank lines are
/// ignored). An error names the line: an unterminated quote, a file or a
/// row count over `limits`, a header with an empty or repeated name, a
/// record with more cells than the header. Missing cells at the end of a
/// record are empty.
pub fn parse(text: &str, limits: &Limits) -> Result<Table, String> {
    if text.len() > limits.max_bytes {
        return Err(format!(
            "the file is {} KiB; this server takes up to {} KiB per import",
            text.len() / 1024,
            limits.max_bytes / 1024
        ));
    }
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut records: Vec<(usize, Vec<String>)> = Vec::new();
    let mut cell = String::new();
    let mut record: Vec<String> = Vec::new();
    let mut quoted = false;
    let mut was_quoted = false;
    let mut line = 1usize;
    let mut start = 1usize;
    let mut chars = text.chars().peekable();
    let finish_record = |record: &mut Vec<String>,
                         cell: &mut String,
                         was_quoted: &mut bool,
                         records: &mut Vec<(usize, Vec<String>)>,
                         start: usize|
     -> Result<(), String> {
        record.push(std::mem::take(cell));
        *was_quoted = false;
        let r = std::mem::take(record);
        if !(r.len() == 1 && r[0].is_empty()) {
            if records.len() > limits.max_rows {
                return Err(format!(
                    "more than {} rows; this server takes up to {} rows per import",
                    limits.max_rows, limits.max_rows
                ));
            }
            records.push((start, r));
        }
        Ok(())
    };
    while let Some(c) = chars.next() {
        if quoted {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    cell.push('"');
                }
                '"' => quoted = false,
                '\n' => {
                    line += 1;
                    cell.push('\n');
                }
                _ => cell.push(c),
            }
            continue;
        }
        match c {
            '"' if cell.is_empty() && !was_quoted => {
                quoted = true;
                was_quoted = true;
            }
            ',' => {
                record.push(std::mem::take(&mut cell));
                was_quoted = false;
            }
            '\r' if chars.peek() == Some(&'\n') => {}
            '\n' | '\r' => {
                finish_record(&mut record, &mut cell, &mut was_quoted, &mut records, start)?;
                line += 1;
                start = line;
            }
            _ => cell.push(c),
        }
    }
    if quoted {
        return Err(format!("line {start}: a quoted cell is never closed"));
    }
    if !cell.is_empty() || !record.is_empty() {
        finish_record(&mut record, &mut cell, &mut was_quoted, &mut records, start)?;
    }
    let mut it = records.into_iter();
    let Some((_, header)) = it.next() else {
        return Err("the file is empty: the first line names the columns".into());
    };
    let header: Vec<String> = header
        .into_iter()
        .map(|h| restore(h.trim()).to_lowercase())
        .collect();
    for (i, h) in header.iter().enumerate() {
        if h.is_empty() {
            return Err(format!("line 1: column {} has no name", i + 1));
        }
        if header[..i].contains(h) {
            return Err(format!("line 1: the column `{h}` is named twice"));
        }
    }
    let mut rows = Vec::new();
    for (n, mut r) in it {
        if r.len() > header.len() {
            return Err(format!(
                "line {n}: {} cells, but the header names {} columns",
                r.len(),
                header.len()
            ));
        }
        r.resize(header.len(), String::new());
        let r = r.into_iter().map(|c| restore(&c).to_string()).collect();
        rows.push((n, r));
    }
    if rows.len() > limits.max_rows {
        return Err(format!(
            "{} rows; this server takes up to {} rows per import",
            rows.len(),
            limits.max_rows
        ));
    }
    Ok(Table { header, rows })
}

#[cfg(test)]
mod tests {
    use super::*;

    const L: Limits = Limits {
        max_bytes: 1 << 20,
        max_rows: 100,
    };

    #[test]
    fn exports_are_defused_and_round_trip() {
        let mut w = Writer::new(&["title", "price", "note"]);
        w.row(&["=HYPERLINK(\"http://evil\")", "-5", "a, \"quoted\"\nline"]);
        w.row(&["@SUM(A1)", "+1", "\tx"]);
        w.row(&["plain", "12"]);
        let out = w.finish();
        assert!(out.starts_with('\u{feff}'));
        assert!(
            out.contains("\"'=HYPERLINK(\"\"http://evil\"\")\""),
            "{out}"
        );
        assert!(out.contains("'@SUM(A1),'+1,'\tx"), "{out}");
        let t = parse(&out, &L).unwrap();
        assert_eq!(t.header, vec!["title", "price", "note"]);
        assert_eq!(t.rows[0].1[0], "=HYPERLINK(\"http://evil\")");
        assert_eq!(t.rows[0].1[1], "-5");
        assert_eq!(t.rows[0].1[2], "a, \"quoted\"\nline");
        assert_eq!(t.rows[1].1, vec!["@SUM(A1)", "+1", "\tx"]);
        assert_eq!(t.rows[2].1, vec!["plain", "12", ""]);
        // Line numbers follow the file (the quoted cell spans two lines).
        assert_eq!(
            t.rows.iter().map(|r| r.0).collect::<Vec<_>>(),
            vec![2, 4, 5]
        );
    }

    #[test]
    fn bad_files_are_refused_with_their_line() {
        assert!(parse("", &L).unwrap_err().contains("empty"));
        assert!(parse("a,a\n1,2", &L).unwrap_err().contains("twice"));
        assert!(parse("a,b\n1,2,3", &L).unwrap_err().contains("line 2"));
        assert!(parse("a\n\"open", &L).unwrap_err().contains("never closed"));
        let small = Limits {
            max_bytes: 10,
            max_rows: 100,
        };
        assert!(
            parse("a,b\n1,2\n3,4\n5,6", &small)
                .unwrap_err()
                .contains("KiB")
        );
        let few = Limits {
            max_bytes: 1 << 20,
            max_rows: 2,
        };
        assert!(parse("a\n1\n2\n3\n4\n", &few).unwrap_err().contains("rows"));
        // Blank lines and CRLF.
        let t = parse("a,b\r\n\r\n1,2\r\n", &L).unwrap();
        assert_eq!(t.rows, vec![(3, vec!["1".to_string(), "2".to_string()])]);
    }
}
