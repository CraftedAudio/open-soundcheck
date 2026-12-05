// SPDX-License-Identifier: GPL-3.0-or-later

//! CSV / pasted channel lists (FR-28, SPEC "Data formats → Console CSV").
//!
//! One row per channel: `channel,name[,color]`. Comma, semicolon or tab
//! separated (taken from the first row: tab, else semicolon, else comma);
//! quotes allowed around fields, `""` inside quotes is a quote; a first row
//! that does not start with a number is a header and is skipped; colors as
//! `#RRGGBB` or a preset name.

use osmt_core::{normalize_color, preset_color, MAX_TRACKS};

use crate::ConsoleChannel;

/// A row that was skipped or partly used, for the import preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsvProblem {
    /// 1-based line number in the text.
    pub line: usize,
    /// What is wrong, in plain words.
    pub message: String,
}

/// The channels read from a CSV text and the problems found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CsvResult {
    /// Channels in the order of the text; each channel at most once (a later
    /// row for the same channel replaces the earlier one).
    pub channels: Vec<ConsoleChannel>,
    /// Rows that were skipped or partly used.
    pub problems: Vec<CsvProblem>,
}

/// Parses a channel list (see the module docs).
pub fn parse_channel_list(text: &str) -> CsvResult {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut out = CsvResult::default();
    let mut sep = None;
    let mut first = true;
    for (i, raw) in text.lines().enumerate() {
        let line_no = i + 1;
        if raw.trim().is_empty() {
            continue;
        }
        let sep = *sep.get_or_insert_with(|| detect_separator(raw));
        let fields = split_fields(raw, sep);
        let is_first = std::mem::replace(&mut first, false);
        let ch_text = fields.first().map(|f| f.trim()).unwrap_or("");
        let Ok(channel) = ch_text.parse::<i64>() else {
            if !is_first {
                out.problems.push(CsvProblem {
                    line: line_no,
                    message: format!("\"{ch_text}\" is not a channel number; row skipped"),
                });
            }
            continue;
        };
        let channel = match u32::try_from(channel) {
            Ok(c) if (1..=MAX_TRACKS as u32).contains(&c) => c,
            _ => {
                out.problems.push(CsvProblem {
                    line: line_no,
                    message: format!("channel {channel} is outside 1–{MAX_TRACKS}; row skipped"),
                });
                continue;
            }
        };
        let name = fields.get(1).map(|f| f.trim()).unwrap_or("").to_owned();
        let color_text = fields.get(2).map(|f| f.trim()).unwrap_or("");
        let color = if color_text.is_empty() {
            None
        } else {
            let c =
                normalize_color(color_text).or_else(|| preset_color(color_text).map(str::to_owned));
            if c.is_none() {
                out.problems.push(CsvProblem {
                    line: line_no,
                    message: format!("unknown color \"{color_text}\"; name used without it"),
                });
            }
            c
        };
        let row = ConsoleChannel {
            channel,
            name,
            color,
        };
        if let Some(prev) = out.channels.iter_mut().find(|c| c.channel == channel) {
            out.problems.push(CsvProblem {
                line: line_no,
                message: format!("channel {channel} is listed again; this row is used"),
            });
            *prev = row;
        } else {
            out.channels.push(row);
        }
    }
    out
}

/// Tab if the row has one outside quotes, else semicolon, else comma.
fn detect_separator(row: &str) -> char {
    let mut quoted = false;
    let (mut tab, mut semi) = (false, false);
    for c in row.chars() {
        match c {
            '"' => quoted = !quoted,
            '\t' if !quoted => tab = true,
            ';' if !quoted => semi = true,
            _ => {}
        }
    }
    if tab {
        '\t'
    } else if semi {
        ';'
    } else {
        ','
    }
}

/// Splits one row, honoring quotes (`""` inside quotes is a quote).
fn split_fields(row: &str, sep: char) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = row.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    cur.push('"');
                } else {
                    quoted = false;
                }
            } else {
                cur.push(c);
            }
        } else if c == '"' && cur.trim().is_empty() {
            cur.clear();
            quoted = true;
        } else if c == sep {
            fields.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    fields.push(cur);
    fields
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ch(channel: u32, name: &str, color: Option<&str>) -> ConsoleChannel {
        ConsoleChannel {
            channel,
            name: name.into(),
            color: color.map(str::to_owned),
        }
    }

    #[test]
    fn separators_are_detected() {
        let want = vec![ch(1, "Kick In", None), ch(2, "Snare Top", None)];
        for text in [
            "1,Kick In\n2,Snare Top\n",
            "1;Kick In\r\n2;Snare Top\r\n",
            "1\tKick In\n2\tSnare Top",
        ] {
            let r = parse_channel_list(text);
            assert_eq!(r.channels, want, "{text:?}");
            assert!(r.problems.is_empty());
        }
        // Semicolon list with commas in a name (European spreadsheet export).
        let r = parse_channel_list("1;Vox, lead;red\n");
        assert_eq!(r.channels, [ch(1, "Vox, lead", Some("#E5484D"))]);
    }

    #[test]
    fn quotes_and_escaped_quotes() {
        let r = parse_channel_list("1,\"Kick, In\"\n2,\"12\"\" Snare\",blue\n3, \"Tom\" \n");
        assert_eq!(
            r.channels,
            [
                ch(1, "Kick, In", None),
                ch(2, "12\" Snare", Some("#0090FF")),
                ch(3, "Tom", None)
            ]
        );
    }

    #[test]
    fn header_row_is_skipped_but_only_the_first() {
        let r = parse_channel_list("\u{feff}Channel,Name,Color\n\n1,Kick,#46a758\nch,oops\n");
        assert_eq!(r.channels, [ch(1, "Kick", Some("#46A758"))]);
        assert_eq!(
            r.problems,
            [CsvProblem {
                line: 4,
                message: "\"ch\" is not a channel number; row skipped".into()
            }]
        );
    }

    #[test]
    fn colors_hex_and_names() {
        let r = parse_channel_list("1,A,#00a2c7\n2,B,Light Grey\n3,C,mauve\n4,D,\n");
        assert_eq!(
            r.channels,
            [
                ch(1, "A", Some("#00A2C7")),
                ch(2, "B", Some("#D9D9D9")),
                ch(3, "C", None),
                ch(4, "D", None)
            ]
        );
        assert_eq!(r.problems.len(), 1);
        assert_eq!(r.problems[0].line, 3);
    }

    #[test]
    fn bad_rows_are_reported_and_skipped() {
        let r = parse_channel_list("1,Kick\n0,Zero\n257,Big\n-3,Neg\nx,Text\n2\n2,Snare again\n");
        assert_eq!(
            r.channels,
            [ch(1, "Kick", None), ch(2, "Snare again", None)]
        );
        let lines: Vec<usize> = r.problems.iter().map(|p| p.line).collect();
        assert_eq!(lines, [2, 3, 4, 5, 7]);
        assert!(r.problems[1].message.contains("257"));
    }

    #[test]
    fn empty_text() {
        assert_eq!(parse_channel_list(""), CsvResult::default());
        assert_eq!(parse_channel_list("\n \n"), CsvResult::default());
    }
}
