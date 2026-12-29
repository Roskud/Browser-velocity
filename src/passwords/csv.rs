//! Reads CSV text the way the browsers write their password exports: records
//! of fields, quoted fields with doubled quotes inside them, commas and line
//! breaks inside quotes, CRLF or LF (or CR alone) between records, and an
//! optional byte order mark at the start.
//!
//! The reader never fails: a stray quote that is never closed makes the
//! record that holds it [`Record::unclosed`], so the caller can say so, and
//! nothing is dropped without a word.

use zeroize::Zeroize;

/// One record of the text. A record can hold a password, so its fields are
/// wiped when it is dropped, however the caller leaves it.
#[derive(Clone, PartialEq, Eq)]
pub struct Record {
    /// The line the record starts on (1-based). Lines inside quoted fields
    /// count, as they do in an editor.
    pub line: usize,
    pub fields: Vec<String>,
    /// The text ended inside a quoted field. The record then holds all the
    /// rest of the text.
    pub unclosed: bool,
}

impl Record {
    /// Overwrites the text of every field, in place. [`Drop`] calls this.
    fn wipe(&mut self) {
        for field in &mut self.fields {
            field.zeroize();
        }
    }
}

impl Drop for Record {
    fn drop(&mut self) {
        self.wipe();
    }
}

impl std::fmt::Debug for Record {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Record")
            .field("line", &self.line)
            .field(
                "fields",
                &format_args!("{} fields (redacted)", self.fields.len()),
            )
            .field("unclosed", &self.unclosed)
            .finish()
    }
}

/// The records of `text`, in order. Blank lines are not records.
pub fn records(text: &str) -> Records<'_> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    Records {
        bytes: text.as_bytes(),
        pos: 0,
        line: 1,
    }
}

/// The records of a text, read one at a time.
pub struct Records<'a> {
    bytes: &'a [u8],
    pos: usize,
    line: usize,
}

impl Iterator for Records<'_> {
    type Item = Record;

    fn next(&mut self) -> Option<Record> {
        loop {
            if self.pos >= self.bytes.len() {
                return None;
            }
            let line = self.line;
            let (fields, unclosed) = self.record();
            let blank = !unclosed && fields.len() == 1 && fields[0].trim().is_empty();
            if !blank {
                return Some(Record {
                    line,
                    fields,
                    unclosed,
                });
            }
        }
    }
}

impl Records<'_> {
    /// Length of the line break at `pos`: 2 for CRLF, 1 for LF or CR, else 0.
    fn break_at(&self, pos: usize) -> usize {
        match self.bytes.get(pos) {
            Some(b'\r') if self.bytes.get(pos + 1) == Some(&b'\n') => 2,
            Some(b'\r' | b'\n') => 1,
            _ => 0,
        }
    }

    /// Reads one record from `pos`, leaving `pos` after its line break.
    /// Returns the fields and whether a quoted field was never closed.
    fn record(&mut self) -> (Vec<String>, bool) {
        let mut fields = Vec::new();
        let mut field = Vec::new();
        // Inside a quoted field.
        let mut quoted = false;
        // This field began with a quote: a later quote is a literal one.
        let mut began_quoted = false;
        loop {
            let Some(&byte) = self.bytes.get(self.pos) else {
                fields.push(text(&mut field));
                return (fields, quoted);
            };
            if quoted {
                let start = self.pos;
                while self.pos < self.bytes.len() {
                    let b = self.bytes[self.pos];
                    if matches!(b, b'"' | b'\r' | b'\n') {
                        break;
                    }
                    self.pos += 1;
                }
                if self.pos > start {
                    field.extend_from_slice(&self.bytes[start..self.pos]);
                    continue;
                }
                if byte == b'"' {
                    if self.bytes.get(self.pos + 1) == Some(&b'"') {
                        field.push(b'"');
                        self.pos += 2;
                    } else {
                        quoted = false;
                        self.pos += 1;
                    }
                    continue;
                }
                // A line break inside quotes is part of the field, as written.
                let breaks = self.break_at(self.pos);
                field.extend_from_slice(&self.bytes[self.pos..self.pos + breaks]);
                self.pos += breaks;
                self.line += 1;
                continue;
            }
            match byte {
                b'"' if field.is_empty() && !began_quoted => {
                    quoted = true;
                    began_quoted = true;
                    self.pos += 1;
                }
                b',' => {
                    fields.push(text(&mut field));
                    began_quoted = false;
                    self.pos += 1;
                }
                b'\r' | b'\n' => {
                    let breaks = self.break_at(self.pos);
                    self.pos += breaks;
                    self.line += 1;
                    fields.push(text(&mut field));
                    return (fields, false);
                }
                _ => {
                    // Copy the entire contiguous run of plain bytes in one slice copy.
                    // A quote inside an unquoted field stays literal, matching RFC quirks.
                    let start = self.pos;
                    self.pos += 1;
                    while self.pos < self.bytes.len() {
                        if matches!(self.bytes[self.pos], b',' | b'\r' | b'\n') {
                            break;
                        }
                        self.pos += 1;
                    }
                    field.extend_from_slice(&self.bytes[start..self.pos]);
                }
            }
        }
    }
}

/// The bytes of a field as text. They came from a `&str` and only ASCII
/// bytes were taken out of it, so they are valid UTF-8: reuse the buffer
/// directly instead of allocating a second copy that would not be wiped with
/// `Record`.
fn text(field: &mut Vec<u8>) -> String {
    let bytes = std::mem::take(field);
    match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(err) => {
            let mut raw = err.into_bytes();
            let text = String::from_utf8_lossy(&raw).into_owned();
            raw.zeroize();
            text
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(text: &str) -> Vec<Vec<String>> {
        records(text)
            .map(|mut record| std::mem::take(&mut record.fields))
            .collect()
    }

    fn lines(text: &str) -> Vec<usize> {
        records(text).map(|record| record.line).collect()
    }

    #[test]
    fn a_quoted_comma_is_part_of_the_field() {
        assert_eq!(fields("a,\"b,c\",d\n"), vec![vec!["a", "b,c", "d"]]);
    }

    #[test]
    fn doubled_quotes_are_one_quote() {
        assert_eq!(
            fields("\"say \"\"hi\"\"\",x\n"),
            vec![vec!["say \"hi\"", "x"]]
        );
        assert_eq!(fields("\"\"\"a\"\n"), vec![vec!["\"a"]]);
    }

    #[test]
    fn a_line_break_inside_quotes_stays_in_the_field_and_counts_as_a_line() {
        let parsed: Vec<Record> = records("\"x\ny\",z\nnext,row\n").collect();
        assert_eq!(parsed[0].fields, vec!["x\ny", "z"]);
        assert_eq!(parsed[0].line, 1);
        assert_eq!(parsed[1].fields, vec!["next", "row"]);
        assert_eq!(parsed[1].line, 3, "the record after a two-line one");
    }

    #[test]
    fn crlf_and_lf_both_end_a_record() {
        assert_eq!(fields("a,b\r\nc,d\n"), vec![vec!["a", "b"], vec!["c", "d"]]);
        assert_eq!(lines("a,b\r\nc,d\r\n"), vec![1, 2]);
    }

    #[test]
    fn a_lone_cr_also_ends_a_record() {
        assert_eq!(fields("a\rb\r"), vec![vec!["a"], vec!["b"]]);
    }

    #[test]
    fn a_byte_order_mark_is_not_part_of_the_first_field() {
        let parsed: Vec<Record> = records("\u{feff}url,username,password\n").collect();
        assert_eq!(parsed[0].fields[0], "url");
    }

    #[test]
    fn blank_lines_are_not_records_but_still_count_as_lines() {
        let parsed: Vec<Record> = records("\n\na,b\n\nc,d").collect();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].line, 3);
        assert_eq!(parsed[1].line, 5);
        assert_eq!(parsed[1].fields, vec!["c", "d"]);
    }

    #[test]
    fn empty_fields_and_a_trailing_comma_are_fields() {
        assert_eq!(fields("a,,\n"), vec![vec!["a", "", ""]]);
        assert_eq!(fields("\"\",b\n"), vec![vec!["", "b"]]);
    }

    #[test]
    fn a_quote_inside_an_unquoted_field_is_a_literal_quote() {
        assert_eq!(fields("ab\"c,d\n"), vec![vec!["ab\"c", "d"]]);
    }

    #[test]
    fn an_unclosed_quote_runs_to_the_end_and_is_flagged() {
        let parsed: Vec<Record> = records("a,\"b\nc,d").collect();
        assert_eq!(parsed.len(), 1);
        assert!(parsed[0].unclosed);
        assert_eq!(parsed[0].fields, vec!["a", "b\nc,d"]);
        assert_eq!(parsed[0].line, 1);
    }

    #[test]
    fn text_is_kept_as_it_was_written() {
        assert_eq!(
            fields("пароль,ё,\"日本\"\n"),
            vec![vec!["пароль", "ё", "日本"]]
        );
    }

    #[test]
    fn empty_text_has_no_records() {
        assert!(records("").next().is_none());
        assert!(records("\n\r\n").next().is_none());
    }

    #[test]
    fn wiping_a_record_overwrites_the_text_of_each_field() {
        // Spare capacity is part of the test: a copy can sit there too.
        let mut field = String::with_capacity(64);
        field.push_str("hunter2-pass");
        let mut record = Record {
            line: 1,
            fields: vec![field],
            unclosed: false,
        };
        let cap = record.fields[0].capacity();
        record.wipe();
        assert!(record.fields[0].is_empty());
        // SAFETY: `wipe` does not free the String, so it still owns `cap`
        // bytes at this pointer, and `wipe` wrote every one of them.
        let bytes = unsafe { std::slice::from_raw_parts(record.fields[0].as_ptr(), cap) };
        assert!(bytes.iter().all(|&byte| byte == 0));
    }

    #[test]
    fn a_record_does_not_print_its_fields() {
        let record = Record {
            line: 7,
            fields: vec!["hunter2".into()],
            unclosed: false,
        };
        let shown = format!("{record:?}");
        assert!(!shown.contains("hunter2"), "{shown}");
        assert!(shown.contains("line: 7"), "{shown}");
    }

    #[test]
    fn mixed_line_endings_trailing_garbage_and_unclosed_first_line() {
        let parsed: Vec<Record> =
            records("\u{feff}\"a\rb\"x,c\r\n\"d\n\ne\",f\n\"unclosed").collect();
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].line, 1);
        assert_eq!(parsed[0].fields, vec!["a\rbx", "c"]);
        assert!(!parsed[0].unclosed);
        assert_eq!(parsed[1].line, 3);
        assert_eq!(parsed[1].fields, vec!["d\n\ne", "f"]);
        assert_eq!(parsed[2].line, 6);
        assert!(parsed[2].unclosed);

        let only_unclosed: Vec<Record> = records("\"never closes").collect();
        assert_eq!(only_unclosed.len(), 1);
        assert_eq!(only_unclosed[0].line, 1);
        assert!(only_unclosed[0].unclosed);
    }

    #[test]
    fn parses_five_thousand_row_export_accurately_with_quotes_and_multiline() {
        use std::fmt::Write as _;
        let mut buf = String::from("\u{feff}url,username,password\r\n");
        for i in 0..5_000 {
            let sep = match i % 3 {
                0 => "\r\n",
                1 => "\n",
                _ => "\r",
            };
            if i % 10 == 0 {
                let _ = write!(
                    buf,
                    "https://s{i}.example,\"user,\"\"{i}\"\"\",\"pw\nline2\"{sep}"
                );
            } else if i % 7 == 0 {
                let _ = write!(buf, "https://s{i}.example,пароль{i},ab\"c{sep}");
            } else {
                let _ = write!(buf, "https://s{i}.example,u{i},p{i}{sep}");
            }
        }
        buf.push_str("https://tail.example,\"unclosed");
        let parsed: Vec<Record> = records(&buf).collect();
        // 1 header + 5,000 rows + 1 trailing unclosed row.
        assert_eq!(parsed.len(), 5_002);
        assert_eq!(parsed[0].fields, vec!["url", "username", "password"]);
        assert_eq!(parsed[1].fields[1], "user,\"0\"");
        assert_eq!(parsed[1].fields[2], "pw\nline2");
        assert_eq!(parsed[8].fields[1], "пароль7");
        assert_eq!(parsed[8].fields[2], "ab\"c");
        assert!(parsed.last().unwrap().unclosed);
    }

    #[test]
    fn quoted_trailing_text_crlf_line_counts_and_nul_bytes_stay_exact() {
        let parsed: Vec<Record> =
            records("\"a\"tail,\"\"x\r\n\"l1\r\nl2\",z\r\n,\r\n\"a\0🌙\",end\r\n").collect();
        assert_eq!(parsed.len(), 4);
        assert_eq!(parsed[0].line, 1);
        assert_eq!(parsed[0].fields, vec!["atail", "x"]);
        assert_eq!(parsed[1].line, 2);
        assert_eq!(parsed[1].fields, vec!["l1\r\nl2", "z"]);
        // CRLF inside quotes counts as one physical line break, not two.
        assert_eq!(parsed[2].line, 4);
        assert_eq!(parsed[2].fields, vec!["", ""]);
        assert_eq!(parsed[3].line, 5);
        assert_eq!(parsed[3].fields, vec!["a\0🌙", "end"]);
    }
}
