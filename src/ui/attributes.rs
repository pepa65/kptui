//! The view of the additional attributes of the open entry (see `input::attributes`).

use std::borrow::Cow;

use ratatui::{
	Frame,
	layout::{Constraint, Layout, Rect},
	style::Style,
	text::{Line, Span},
	widgets::Paragraph,
};

use super::edit::EditView;
use crate::app::{App, AttributeEdit};
use crate::input::fieldview::{cursor_position, wrap_at_edge, wrap_ranges};
use crate::util::wrap_help_items;

fn shown(text: &str, hide: bool) -> Cow<'_, str> {
	if hide { Cow::Owned(super::edit::masked(text)) } else { Cow::Borrowed(text) }
}

fn help_items(slim_mode: bool, edit: Option<AttributeEdit>, protected: bool, tmux_copy: bool) -> Vec<&'static str> {
	match (edit, slim_mode) {
		(Some(AttributeEdit::Name(_)), true) => vec!["[Enter]", "[Esc]"],
		(Some(AttributeEdit::Name(_)), false) => vec!["[Enter] Save name", "[Esc] Cancel"],
		(Some(AttributeEdit::Value(_)), true) => vec!["[^s]", "[Esc]"],
		(Some(AttributeEdit::Value(_)), false) => vec!["[^s] Save value", "[Esc] Cancel"],
		(None, _) => {
			let mut items = vec!["[Enter] Edit", "[n] New", "[r] Rename", "[d] Delete", if protected { "[p] Unprotect" } else { "[p] Protect" }];
			items.extend(tmux_copy.then_some(if slim_mode { "[^c]" } else { "[^c] Copy" }));
			items.push("[Esc] Back");
			items
		}
	}
}

pub fn draw_attributes(frame: &mut Frame, app: &mut App) -> Option<EditView> {
	let area = frame.area();
	let entry = app.edit_entry.as_ref()?;
	let theme = &app.theme;
	let normal = Style::new().fg(theme.text);
	let label_style = Style::new().fg(theme.header).bold();
	let placeholder = Style::new().fg(theme.text).bold();
	let editing_style = Style::new().fg(theme.selection_fg).bg(theme.selection_bg);
	let accent_style = Style::new().fg(theme.selection_fg).bg(theme.accent);

	let selected = app.attribute_state.selected().and_then(|index| entry.attributes.get(index));
	let protected = selected.is_some_and(|attribute| attribute.protected);
	let help_lines = wrap_help_items(&help_items(app.slim_mode, app.attribute_edit, protected, selected.is_some() && app.tmux_copy()), area.width);
	let help_height = u16::try_from(help_lines.len()).unwrap_or(u16::MAX);
	let [body, help_area] = Layout::vertical([Constraint::Fill(1), Constraint::Length(help_height)]).areas(area);
	let name = if entry.name.is_empty() { "New Entry" } else { entry.name.as_str() };
	let title = format!("Attributes of {name}");
	let section = super::section(&title, theme, 0);
	let value_area = section.inner(body);
	frame.render_widget(section, body);
	app.attribute_label_rows.clear();

	let value_title = match (app.attribute_edit, selected) {
		(Some(AttributeEdit::Name(None)), _) => "New attribute name ".to_string(),
		(Some(AttributeEdit::Name(Some(_))), Some(attribute)) => format!("Rename \"{}\" ", attribute.name),
		(Some(AttributeEdit::Value(_)), Some(attribute)) => format!("{}:", attribute.name),
		_ => String::new(),
	};
	let inner = if app.attribute_edit.is_some() {
		let [label, input] = Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(value_area);
		frame.render_widget(Paragraph::new(value_title).style(label_style), label);
		input
	} else {
		value_area
	};
	let width = usize::from(inner.width.saturating_sub(1));
	let height = usize::from(inner.height);

	match (app.attribute_edit, app.field_editor.as_ref()) {
		(Some(AttributeEdit::Name(_)), Some(editor)) => {
			let row = Rect { height: 1.min(inner.height), ..inner };
			let (visible, cursor_column) = editor.single_line_range(usize::from(row.width));
			frame.render_widget(Paragraph::new(&editor.text()[visible]).style(super::input_style(theme)), row);
			if editor.selection().is_none()
				&& let Some(cell) = frame.buffer_mut().cell_mut((row.x.saturating_add(u16::try_from(cursor_column).unwrap_or(u16::MAX)), row.y))
			{
				cell.set_style(accent_style);
			}
		}
		(Some(AttributeEdit::Value(_)), Some(editor)) => {
			let hide = protected;
			let text = editor.text();
			let ranges = wrap_ranges(text, width);
			let (cursor_row, cursor_column) = cursor_position(text, &ranges, editor.cursor());
			if cursor_row < app.attribute_scroll {
				app.attribute_scroll = cursor_row;
			} else if cursor_row >= app.attribute_scroll + height.max(1) {
				app.attribute_scroll = cursor_row + 1 - height.max(1);
			}
			let lines: Vec<Line> = ranges
				.iter()
				.skip(app.attribute_scroll)
				.take(height)
				.map(|range| Line::from(shown(&text[range.clone()], hide)))
				.collect();
			frame.render_widget(Paragraph::new(lines).style(super::input_style(theme)), inner);
			let row = cursor_row - app.attribute_scroll;
			if editor.selection().is_none()
				&& cursor_column < usize::from(inner.width)
				&& row < height
				&& let Some(cell) = frame.buffer_mut().cell_mut((
					inner.x.saturating_add(u16::try_from(cursor_column).unwrap_or(u16::MAX)),
					inner.y.saturating_add(u16::try_from(row).unwrap_or(u16::MAX)),
				)) {
				cell.set_style(accent_style);
			}
		}
		_ => {
			let current = app.attribute_state.selected();
			let mut lines = Vec::new();
			let mut labels = Vec::new();
			for (index, attribute) in entry.attributes.iter().enumerate() {
				let active = current == Some(index);
				labels.push((lines.len(), index));
				lines.push(Line::from(vec![
					Span::styled(attribute.name.as_str(), if active { editing_style } else { label_style }),
					Span::styled(":", label_style),
				]));
				if attribute.value.is_empty() {
					lines.push(Line::from(Span::styled("(empty)", placeholder)));
				} else {
					let hide = attribute.protected;
					lines.extend(
						wrap_at_edge(&attribute.value, usize::from(inner.width))
							.into_iter()
							.map(|range| Line::from(shown(&attribute.value[range], hide))),
					);
				}
			}
			if lines.is_empty() {
				lines.push(Line::from(Span::styled("(empty)", placeholder)));
			}
			if app.attribute_scroll == usize::MAX {
				app.attribute_scroll = current.and_then(|index| labels.get(index)).map_or(0, |&(row, _)| row);
			}
			app.attribute_scroll = app.attribute_scroll.min(lines.len().saturating_sub(height));
			app.attribute_label_rows.extend(labels.into_iter().filter_map(|(row, index)| {
				let visible = row.checked_sub(app.attribute_scroll)?;
				(visible < height).then_some((inner.y + visible as u16, index))
			}));
			frame.render_widget(Paragraph::new(lines.into_iter().skip(app.attribute_scroll).take(height).collect::<Vec<_>>()).style(normal), inner);
		}
	}

	let help = match &app.status {
		Some(status) => Paragraph::new(status.as_str()).style(Style::new().fg(theme.warning)),
		None => Paragraph::new(help_lines.join("\n")).style(Style::new().fg(theme.accent)),
	};
	frame.render_widget(help, help_area);
	// The GUI's mouse selection isn't supported here.
	None
}

#[cfg(test)]
mod tests {
	use super::{help_items, shown};
	use crate::app::AttributeEdit;
	use unicode_width::UnicodeWidthStr;

	#[test]
	fn hidden_values_keep_their_width() {
		assert_eq!(shown("1234", true), crate::DOT.repeat(4));
		assert_eq!(shown("猫z", true).width(), "猫z".width());
	}

	#[test]
	fn value_save_is_available_only_in_the_editor() {
		assert!(help_items(false, Some(AttributeEdit::Value(0)), true, false).contains(&"[^s] Save value"));
		assert!(!help_items(false, None, true, false).iter().any(|item| item.starts_with("[^s]")));
		assert!(help_items(false, None, true, false).contains(&"[p] Unprotect"));
	}
}
