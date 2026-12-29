//! Tidies up real-world SubRip files that `subparse` rejects with "invalid digit found in string".
//!
//! `subparse` treats the first line after a blank line as a cue number, so one stray blank line
//! inside a cue makes the whole file unreadable. Only separators are changed here; every line of
//! text is kept. A file that the parser can read must not be repaired: text that looks like a cue
//! would become one.

use std::borrow::Cow;

/// Characters that make a line look empty without being removed by `str::trim`.
pub(crate) const INVISIBLE: [char; 2] = ['\u{feff}', '\u{200b}'];

/// Returns `content` with the cue separators made regular:
///
/// * a blank line that is not followed by a new cue is removed, so the text joins the cue before it
/// * a cue without a number gets the previous number plus one
pub fn repair(content: &str) -> String {
    let records: Vec<_> = crate::subtitle::line_records(content).collect();
    let lines: Vec<_> = records.iter().map(|&(body, _)| body).collect();
    let mut next_visible = vec![None; lines.len()];
    let mut next = None;
    for (position, line) in lines.iter().enumerate().rev() {
        next_visible[position] = next;
        if !visible(line).is_empty() {
            next = Some(position);
        }
    }
    let mut output: Vec<(Cow<str>, &str)> = Vec::with_capacity(lines.len());
    let mut last_index: Option<i64> = None;
    let mut position = 0;

    while position < lines.len() {
        let (line, terminator) = records[position];
        let at_block_start = output.last().is_none_or(|(body, _)| body.trim().is_empty());

        if visible(line).is_empty() {
            let separates = last_index.is_none()
                || next_visible[position].is_none_or(|next| starts_block(&lines, next, next_visible[next]));
            if separates {
                if !line.trim().is_empty() {
                    if !at_block_start && next_visible[position].is_some() {
                        output.push(("".into(), terminator));
                    } else if terminator.is_empty()
                        && let Some((_, last_terminator)) = output.last_mut()
                    {
                        *last_terminator = "";
                    }
                    position += 1;
                    continue;
                }
                output.push((line.into(), terminator));
            } else if !line.trim().is_empty() {
                output.push((line.into(), terminator));
            }
            position += 1;
            continue;
        }

        let next_index = last_index.and_then(|index| index.checked_add(1)).unwrap_or(1);
        // After a cue begins, a number and timestamp may be literal dialogue.
        let timing_position = at_block_start
            .then(|| cue_timing_position(&lines, position, next_visible[position]))
            .flatten();
        if let Some(timing_position) = timing_position {
            let index = if timing_position == position {
                next_index
            } else {
                parse_index(line).expect("checked by cue_timing_position")
            };
            let (timing, timing_terminator) = records[timing_position];
            if timing_position == position {
                let index_terminator = if timing_terminator.is_empty() {
                    records[..position].last().map_or("\n", |&(_, terminator)| terminator)
                } else {
                    timing_terminator
                };
                output.push((index.to_string().into(), index_terminator));
            } else {
                output.push((strip_marker_padding(line).into(), terminator));
            }
            output.push((strip_marker_padding(timing).into(), timing_terminator));
            last_index = Some(index);
            position = timing_position + 1;
            continue;
        }

        output.push((line.into(), terminator));
        position += 1;
    }

    let mut repaired = String::with_capacity(content.len());
    let mut previous_terminator = "";
    for (body, terminator) in output {
        if previous_terminator == "\r" && body.is_empty() && terminator == "\n" {
            // Keep two line breaks when removal of marker padding would join CR and LF.
            repaired.push('\r');
        }
        repaired.push_str(&body);
        repaired.push_str(terminator);
        previous_terminator = terminator;
    }
    repaired
}

fn strip_marker_padding(line: &str) -> &str {
    if line.contains(INVISIBLE) { visible(line) } else { line }
}

fn visible(line: &str) -> &str {
    line.trim_matches(|c: char| c.is_whitespace() || INVISIBLE.contains(&c))
}

/// Whether the text after a blank line has to stay apart from the cue before it: a new cue begins
/// here, or a timing line follows that must not be read as dialog.
fn starts_block(lines: &[&str], position: usize, next_visible: Option<usize>) -> bool {
    cue_timing_position(lines, position, next_visible).is_some()
        || lines.get(position + 1).is_some_and(|line| is_timing(line))
}

/// If a cue begins at `position`, returns the position of its timing line. This equals `position`
/// for a cue whose number is missing.
fn cue_timing_position(lines: &[&str], position: usize, next_visible: Option<usize>) -> Option<usize> {
    if is_timing(lines[position]) {
        return Some(position);
    }

    parse_index(lines[position])?;
    // Blank lines between the number and the timing are only skipped at the start of a block,
    // otherwise a number spoken in the dialog could be mistaken for a cue number.
    let timing_position = next_visible?;
    lines
        .get(timing_position)
        .filter(|line| is_timing(line))
        .map(|_| timing_position)
}

fn parse_index(line: &str) -> Option<i64> {
    visible(line).parse().ok()
}

/// Whether the line is meant to be a timing line such as `00:00:01,000 --> 00:00:02,000`. This is
/// deliberately lenient: a malformed one must stay apart from the cue before it, so that `subparse`
/// rejects it instead of it being read as dialog.
fn is_timing(line: &str) -> bool {
    let line = visible(line);
    line.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '+')
        && line.split_once("-->").is_some_and(|(start, _)| start.contains(':'))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CUE_1: &str = "1\n00:00:01,000 --> 00:00:02,000\n";
    const CUE_2: &str = "2\n00:00:03,000 --> 00:00:04,000\nB\n";

    #[test]
    fn leaves_a_well_formed_file_unchanged() {
        let content = format!("{CUE_1}A\n\n\n{CUE_2}\n3\n00:00:05,000 --> 00:00:06,000\n\n");

        assert_eq!(repair(&content), content);
    }

    #[test]
    fn keeps_a_number_after_a_blank_line_as_dialog() {
        let content = format!("{CUE_1}The year was\n\n1984\n\n{CUE_2}");

        assert_eq!(repair(&content), format!("{CUE_1}The year was\n1984\n\n{CUE_2}"));
    }

    #[test]
    fn joins_a_cue_number_separated_from_its_timing_line() {
        let content = "1\n\n00:00:01,000 --> 00:00:02,000\nA\n";

        assert_eq!(repair(content), format!("{CUE_1}A\n"));
    }

    #[test]
    fn does_not_split_repaired_dialogue_on_an_unseparated_number_and_timestamp() {
        let content = format!("{CUE_1}A\n\nB\n{CUE_2}");

        assert_eq!(repair(&content), format!("{CUE_1}A\nB\n{CUE_2}"));
    }

    #[test]
    fn does_not_swallow_a_cue_with_a_malformed_number_or_timing_line() {
        for broken in [
            "2\n00:00:03.000 --> 00:00:04.000\nB",
            "2.\n00:00:03,000 --> 00:00:04,000\nB",
            "2\n+00:00:03,000 --> 00:00:04,000\nB",
        ] {
            let content = format!("{CUE_1}A\n\n{broken}");

            // Left as it is, so that subparse still reports the bad line.
            assert_eq!(repair(&content), content);
        }
    }

    #[test]
    fn keeps_a_number_and_timing_line_in_the_text_as_dialog() {
        let content = format!("{CUE_1}It was\n1984\n00:00:55,000 --> 00:00:57,000\non the display\n\n{CUE_2}");

        assert_eq!(repair(&content), content);
    }

    #[test]
    fn numbers_a_cue_after_the_highest_possible_number() {
        let content = format!(
            "{}\n{}\nA\n\n00:00:03,000 --> 00:00:04,000\nB",
            i64::MAX,
            "00:00:01,000 --> 00:00:02,000"
        );

        assert_eq!(repair(&content), content.replace("\n\n00:00:03", "\n\n1\n00:00:03"));
    }

    #[test]
    fn leaves_text_before_the_first_cue_alone() {
        let content = format!("junk\n\n{CUE_1}A");

        assert_eq!(repair(&content), content);
    }

    #[test]
    fn keeps_a_separator_when_only_an_invisible_line_divides_cues() {
        for mark in ["\u{feff}", "\u{200b}"] {
            let content = format!("{CUE_1}A\n{mark}\n{CUE_2}");

            assert_eq!(repair(&content), format!("{CUE_1}A\n\n{CUE_2}"));
        }
    }

    #[test]
    fn does_not_add_extra_separator_for_invisible_line_after_blank_or_at_eof() {
        let before = format!("{CUE_1}A\n\n\u{200b}\n{CUE_2}");
        assert_eq!(repair(&before), format!("{CUE_1}A\n\n{CUE_2}"));

        let trailing = format!("{CUE_1}A\n\u{feff}");
        assert_eq!(repair(&trailing), format!("{CUE_1}A"));
    }

    #[test]
    fn keeps_unnumbered_plus_signed_timing_line_separate() {
        let content = format!("{CUE_1}A\n\n+00:00:03,000 --> 00:00:04,000\nB");

        assert_eq!(
            repair(&content),
            format!("{CUE_1}A\n\n2\n+00:00:03,000 --> 00:00:04,000\nB")
        );
    }

    #[test]
    fn repairs_bare_cr_line_endings() {
        let content = "1\r00:00:01,000 --> 00:00:02,000\rA\r\rB\r\r2\r00:00:03,000 --> 00:00:04,000\rC\r";
        let expected = "1\r00:00:01,000 --> 00:00:02,000\rA\rB\r\r2\r00:00:03,000 --> 00:00:04,000\rC\r";

        assert_eq!(repair(content), expected);
    }

    #[test]
    fn inserted_index_uses_its_timing_lines_terminator() {
        let input = "1\r\n00:00:01,000 --> 00:00:02,000\nA\r\r00:00:03,000 --> 00:00:04,000\nB";
        assert_eq!(repair(input), input.replace("\r\r00:00:03", "\r\r2\n00:00:03"));
    }

    #[test]
    fn marker_repair_keeps_a_blank_after_bare_cr() {
        let input = "1\r\n00:00:01,000 --> 00:00:02,000\nA\r\u{200b}\n2\r00:00:03,000 --> 00:00:04,000\rB";
        assert_eq!(repair(input), input.replace("\u{200b}\n", "\r\n"));
    }
}
