//! Tidies up real-world SubRip files that `subparse` rejects with "invalid digit found in string".
//!
//! `subparse` treats the first line after a blank line as a cue number, so one stray blank line
//! inside a cue makes the whole file unreadable. Only separators are changed here; every line of
//! text is kept. A file that `subparse` can read must not be repaired: text that looks like a cue
//! would become one.

/// Characters that make a line look empty without being removed by `str::trim`.
const INVISIBLE: [char; 2] = ['\u{feff}', '\u{200b}'];

/// Returns `content` with the cue separators made regular:
///
/// * a blank line that is not followed by a new cue is removed, so the text joins the cue before it
/// * a cue without a number gets the previous number plus one
/// * a cue that directly follows the previous one gets a separating blank line if its number is one
///   higher
pub fn repair(content: &str) -> String {
    let lines: Vec<&str> = content.lines().collect();
    let mut output: Vec<String> = Vec::with_capacity(lines.len());
    let mut last_index: Option<i64> = None;
    let mut position = 0;

    while position < lines.len() {
        let line = lines[position];
        let at_block_start = output.last().is_none_or(|previous| previous.is_empty());

        if visible(line).is_empty() {
            let next = next_visible(&lines, position);
            let separates = last_index.is_none() || next.is_none_or(|next| starts_block(&lines, next));
            if separates {
                output.push(String::new());
            } else if !line.trim().is_empty() {
                output.push(line.to_string());
            }
            position += 1;
            continue;
        }

        let next_index = last_index.and_then(|index| index.checked_add(1)).unwrap_or(1);
        // Within text, only the number that is due begins a cue. Any other one is part of the dialog.
        let may_begin_cue = at_block_start || parse_index(line) == Some(next_index);
        let timing_position = cue_timing_position(&lines, position, at_block_start).filter(|_| may_begin_cue);
        if let Some(timing_position) = timing_position {
            let index = if timing_position == position {
                next_index
            } else {
                parse_index(line).expect("checked by cue_timing_position")
            };
            if !at_block_start {
                output.push(String::new());
            }
            output.push(index.to_string());
            output.push(visible(lines[timing_position]).to_string());
            last_index = Some(index);
            position = timing_position + 1;
            continue;
        }

        output.push(line.to_string());
        position += 1;
    }

    output.join("\n")
}

fn visible(line: &str) -> &str {
    line.trim_matches(|c: char| c.is_whitespace() || INVISIBLE.contains(&c))
}

fn next_visible(lines: &[&str], after: usize) -> Option<usize> {
    (after + 1..lines.len()).find(|&i| !visible(lines[i]).is_empty())
}

/// Whether the text after a blank line has to stay apart from the cue before it: a new cue begins
/// here, or a timing line follows that must not be read as dialog.
fn starts_block(lines: &[&str], position: usize) -> bool {
    cue_timing_position(lines, position, true).is_some() || lines.get(position + 1).is_some_and(|line| is_timing(line))
}

/// If a cue begins at `position`, returns the position of its timing line. This equals `position`
/// for a cue whose number is missing.
fn cue_timing_position(lines: &[&str], position: usize, at_block_start: bool) -> Option<usize> {
    if at_block_start && is_timing(lines[position]) {
        return Some(position);
    }

    parse_index(lines[position])?;
    // Blank lines between the number and the timing are only skipped at the start of a block,
    // otherwise a number spoken in the dialog could be mistaken for a cue number.
    let timing_position = if at_block_start {
        next_visible(lines, position)?
    } else {
        position + 1
    };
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
    line.starts_with(|c: char| c.is_ascii_digit() || c == '-')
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

        assert_eq!(repair(&content), content.strip_suffix('\n').unwrap());
    }

    #[test]
    fn keeps_a_number_after_a_blank_line_as_dialog() {
        let content = format!("{CUE_1}The year was\n\n1984\n\n{CUE_2}");

        assert_eq!(
            repair(&content),
            format!("{CUE_1}The year was\n1984\n\n2\n00:00:03,000 --> 00:00:04,000\nB")
        );
    }

    #[test]
    fn joins_a_cue_number_separated_from_its_timing_line() {
        let content = "1\n\n00:00:01,000 --> 00:00:02,000\nA\n";

        assert_eq!(repair(content), format!("{CUE_1}A"));
    }

    #[test]
    fn separates_a_cue_that_follows_repaired_text_without_a_blank_line() {
        let content = format!("{CUE_1}A\n\nB\n{CUE_2}");

        assert_eq!(
            repair(&content),
            format!("{CUE_1}A\nB\n\n2\n00:00:03,000 --> 00:00:04,000\nB")
        );
    }

    #[test]
    fn does_not_swallow_a_cue_with_a_malformed_number_or_timing_line() {
        for broken in [
            "2\n00:00:03.000 --> 00:00:04.000\nB",
            "2\n00:00:03,000 --> 00:00:04,000 X1:10 X2:20\nB",
            "2.\n00:00:03,000 --> 00:00:04,000\nB",
        ] {
            let content = format!("{CUE_1}A\n\n{broken}");

            // Left as it is, so that subparse still reports the bad line.
            assert_eq!(repair(&content), content);
        }
    }

    #[test]
    fn keeps_a_number_and_timing_line_in_the_text_as_dialog() {
        let content = format!("{CUE_1}It was\n1984\n00:00:55,000 --> 00:00:57,000\non the display\n\n{CUE_2}");

        assert_eq!(repair(&content), content.strip_suffix('\n').unwrap());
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
}
