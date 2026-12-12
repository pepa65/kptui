use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Wraps `text` to `width` columns and returns byte ranges into `text`.
/// Whitespace is preserved, nothing is copied, and every logical line
/// (including blank ones) yields at least one range.
pub fn wrap_ranges(text: &str, width: usize) -> Vec<Range<usize>> {
	wrapped_ranges(text, width, true)
}

/// Wrap at the given column without preferring word boundaries.
pub fn wrap_at_edge(text: &str, width: usize) -> Vec<Range<usize>> {
	wrapped_ranges(text, width, false)
}

fn wrapped_ranges(text: &str, width: usize, word_wrap: bool) -> Vec<Range<usize>> {
	let width = width.max(1);
	let mut out = Vec::new();
	let mut base = 0;

	for raw in text.split('\n') {
		let line = raw.strip_suffix('\r').unwrap_or(raw);
		wrap_line(line, base, width, word_wrap, &mut out);
		base += raw.len() + 1;
	}

	out
}

fn wrap_line(line: &str, base: usize, width: usize, word_wrap: bool, out: &mut Vec<Range<usize>>) {
	let mut start = 0;
	let mut col = 0;
	let mut last_break: Option<usize> = None;

	for (i, cluster) in line.grapheme_indices(true) {
		let w = cluster.width();

		if col > 0 && col + w > width {
			// Prefer breaking after the last whitespace; otherwise cut the word here.
			let cut = last_break.filter(|&b| b > start).unwrap_or(i);
			out.push(base + start..base + cut);
			start = cut;
			col = 0;
			last_break = None;
			for (j, cluster) in line[start..i].grapheme_indices(true) {
				col += cluster.width();
				if cluster.chars().all(char::is_whitespace) {
					last_break = Some(start + j + cluster.len());
				}
			}
		}

		col += w;
		if word_wrap && cluster.chars().all(char::is_whitespace) {
			last_break = Some(i + cluster.len());
		}
	}

	out.push(base + start..base + line.len());
}

/// Row and display column of byte offset `cursor` within the wrapped ranges.
pub fn cursor_position(text: &str, ranges: &[Range<usize>], cursor: usize) -> (usize, usize) {
	let row = ranges.iter().rposition(|r| r.start <= cursor).unwrap_or(0);
	let start = ranges.get(row).map_or(0, |r| r.start);
	let end = cursor.max(start);
	let column = text.get(start..end).map(UnicodeWidthStr::width).unwrap_or(0);
	(row, column)
}

#[cfg(test)]
mod tests {
	use super::*;

	fn lines(text: &str, width: usize) -> Vec<&str> {
		wrap_ranges(text, width).into_iter().map(|r| &text[r]).collect()
	}

	#[test]
	fn wraps_multiline_notes_to_the_available_width() {
		assert_eq!(lines("first line\nsecond line with more text", 12), ["first line", "second line ", "with more ", "text"]);
	}

	#[test]
	fn wraps_long_words_instead_of_clipping_them() {
		assert_eq!(lines("averylongword", 5), ["avery", "longw", "ord"]);
	}

	#[test]
	fn edge_wrap_uses_the_last_column_even_after_a_space() {
		let text = "ab cdef\ngh";
		let rows: Vec<_> = wrap_at_edge(text, 5).into_iter().map(|range| &text[range]).collect();
		assert_eq!(rows, ["ab cd", "ef", "gh"]);
	}

	#[test]
	fn preserves_blank_lines_in_notes() {
		assert_eq!(lines("first\n\nthird", 20), ["first", "", "third"]);
	}

	#[test]
	fn preserves_spaces_and_indentation() {
		assert_eq!(lines("  a  b", 20), ["  a  b"]);
	}

	#[test]
	fn cursor_follows_trailing_spaces_and_newlines() {
		let text = "ab  \ncd";
		let ranges = wrap_ranges(text, 20);
		assert_eq!(cursor_position(text, &ranges, 4), (0, 4)); // after the two spaces
		assert_eq!(cursor_position(text, &ranges, 5), (1, 0)); // start of "cd"
		assert_eq!(cursor_position(text, &ranges, 7), (1, 2)); // end of text
	}
}
