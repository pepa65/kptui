use ratatui::{
	Frame,
	layout::{Constraint, Direction, Layout},
	style::Style,
	text::{Line, Span},
	widgets::{Cell, Padding, Paragraph, Row, Table, TableState},
};
use unicode_width::UnicodeWidthStr;

use crate::app::App;
use crate::db::Entry;
use crate::theme::Theme;
use crate::util::wrap_help_items;

pub(crate) const SEARCH_HEIGHT: u16 = 2;

pub(crate) fn header_height(slim_mode: bool) -> u16 {
	u16::from(!slim_mode)
}

fn help_items(app: &App) -> [&'static str; 7] {
	let esc = if !app.query.is_empty() {
		"[Esc] Clear"
	} else if app.group.is_some() {
		"[Esc] Up"
	} else {
		"[Esc] Quit"
	};
	if app.slim_mode {
		["[^f]", "[^g]", "[Enter]", esc, "[^n]", "[^d]", "[^c]"]
	} else {
		["[^f] Filter", "[^g] Groups", "[Enter] Open", esc, "[^n] New", "[^d] Delete", "[^c] Config"]
	}
}

fn masked_user<'a>(entry: &'a Entry, theme: &Theme) -> Line<'a> {
	let normal = Style::new().fg(theme.text);
	let spans = vec![Span::styled(entry.user.as_str(), normal)];
	Line::from(spans)
}

fn slim_row<'a>(entry: &'a Entry, theme: &Theme) -> Line<'a> {
	let normal = Style::new().fg(theme.text);
	let spans = vec![Span::styled(entry.name.as_str(), normal)];
	Line::from(spans)
}

pub fn draw_index(frame: &mut Frame, app: &mut App) {
	let full_area = frame.area();
	let help_width = full_area.width;
	let help_lines = wrap_help_items(&help_items(app), help_width);
	let help_height = help_lines.len() as u16;
	let vertical = Layout::default()
		.direction(Direction::Vertical)
		.constraints([Constraint::Length(SEARCH_HEIGHT), Constraint::Fill(1), Constraint::Length(help_height)])
		.split(full_area);
	let help_text = help_lines.join("\n");
	let help = if let Some(status) = &app.status {
		// Replace the help text with the latest status message.
		Paragraph::new(status.as_str()).style(Style::new().fg(app.theme.warning))
	} else {
		Paragraph::new(help_text).style(Style::new().fg(app.theme.accent))
	};
	frame.render_widget(help, vertical[2]);

	let index_area = vertical[1];
	let visible_rows = usize::from(index_area.height.saturating_sub(header_height(app.slim_mode)));
	app.index_page_size = visible_rows.max(1);

	let count = app.row_count();
	let selected = app.index_state.selected().filter(|&row| row < count);
	let mut offset = app.index_state.offset().min(count.saturating_sub(visible_rows.max(1)));
	if visible_rows > 0
		&& let Some(selected) = selected
	{
		offset = offset.clamp(selected.saturating_sub(visible_rows - 1), selected);
	}
	*app.index_state.offset_mut() = offset;
	let end = offset.saturating_add(visible_rows).min(count);

	let rows = (offset..end).filter_map(|row| {
		if let Some(group) = app.index_group_at(row) {
			let name = format!("{}/", group.name);
			let style = Style::new().fg(app.theme.accent);
			return Some(if app.slim_mode {
				Row::new([Cell::from(format!("{name} {}", group.contents))]).style(style)
			} else {
				Row::new([Cell::from(name), Cell::from(""), Cell::from(group.contents.as_str())]).style(style)
			});
		}
		let entry = &app.entries[app.index_entry_at(row)?];
		Some(if app.slim_mode {
			Row::new([Cell::from(slim_row(entry, &app.theme))])
		} else {
			Row::new([Cell::from(entry.name.as_str()), Cell::from(masked_user(entry, &app.theme)), Cell::from(entry.date_last_modify.as_str())])
		})
	});

	let column_widths = if app.slim_mode {
		vec![Constraint::Percentage(100)]
	} else {
		vec![Constraint::Percentage(30), Constraint::Percentage(40), Constraint::Fill(1)]
	};
	let mut table_index = Table::new(rows, column_widths)
		.column_spacing(1)
		.style(Style::new().fg(app.theme.text))
		.row_highlight_style(Style::new().fg(app.theme.selection_fg).bg(app.theme.selection_bg).bold());
	if !app.slim_mode {
		let last = "Modified";
		table_index = table_index.header(Row::new(["Name", "User", last]).style(Style::new().bold().fg(app.theme.header)));
	}
	let mut visible_state = TableState::default().with_selected(selected.filter(|&row| (offset..end).contains(&row)).map(|row| row - offset));
	frame.render_stateful_widget(table_index, index_area, &mut visible_state);

	let query_area = vertical[0];
	let fields = if app.search_notes { "[Name/User/Notes]" } else { "[Name/User]" };
	let title = format!("Index {} {fields} ", crate::groups_page::path(app, app.group));
	let section = super::section(&title, &app.theme, 0).padding(Padding::ZERO);
	let field = section.inner(query_area);
	app.max_len = usize::from(field.width).min(crate::input::SECRET_CAP);
	let input_text = app.query.clone();
	let input = Paragraph::new(input_text.as_str());
	let cursor_column = UnicodeWidthStr::width(input_text.as_str());
	let cursor_x = field.x.saturating_add(u16::try_from(cursor_column).unwrap_or(u16::MAX).min(field.width.saturating_sub(1)));
	frame.set_cursor_position((cursor_x, field.y));
	super::draw_input(frame, query_area, section, input, &app.theme);
}

#[cfg(test)]
mod tests {
	use super::*;
	use crossterm::event::{KeyCode, KeyEvent};
	use ratatui::{Terminal, backend::TestBackend};
	use zeroize::Zeroizing;

	#[test]
	fn index_navigates_child_groups_and_clears_search_before_leaving() {
		let mut app = crate::app::start(false, Zeroizing::new(String::new()));
		let mut db = keepass::Database::new();
		let mut root = db.root_mut();
		let mut work = root.add_group();
		work.name = "Work".into();
		let work_id = work.id();
		work.add_entry().set_unprotected("Title", "Direct");
		work.add_group().name = "Nested".into();
		app.entries = crate::db::entries_of(&db);
		app.kdbx = Some(db);
		app.refresh_filter();
		assert_eq!(app.selected_entry(), None);
		assert_eq!(app.row_of_entry(0), Some(1));

		let mut terminal = Terminal::new(TestBackend::new(100, 12)).unwrap();
		let frame = terminal.draw(|frame| draw_index(frame, &mut app)).unwrap();
		let rendered: String = frame.buffer.content.iter().map(|cell| cell.symbol()).collect();
		assert!(rendered.contains("Work/"));
		assert!(rendered.contains("(1 group, 1 entry)"));

		let press = |app: &mut App, key| crate::input::index::handle_index_input(app, KeyEvent::from(key));
		press(&mut app, KeyCode::Right);
		assert_eq!(app.group, Some(work_id));
		press(&mut app, KeyCode::Char('D'));
		assert!(help_items(&app).contains(&"[Esc] Clear"));
		press(&mut app, KeyCode::Esc);
		assert!(app.query.is_empty());
		assert_eq!(app.group, Some(work_id));
		assert!(help_items(&app).contains(&"[Esc] Up"));
		press(&mut app, KeyCode::Esc);
		assert_eq!(app.group, None);
		assert_eq!(app.index_state.selected(), Some(0));
		assert!(help_items(&app).contains(&"[Esc] Quit"));
		press(&mut app, KeyCode::Esc);
		assert!(app.should_quit);
	}

	#[test]
	fn index_window_tracks_selection_and_preserves_global_offset() {
		let mut app = crate::app::start(false, Zeroizing::new(String::new()));
		app.entries = (0..999)
			.map(|i| {
				let mut entry = Entry::default();
				entry.name = format!("Vault {i:03}");
				entry
			})
			.collect();
		app.filtered = (0..999).collect();
		let mut terminal = Terminal::new(TestBackend::new(100, 12)).unwrap();
		app.index_state.select(Some(998));
		let frame = terminal.draw(|frame| draw_index(frame, &mut app)).unwrap();
		assert_eq!(app.index_state.selected(), Some(998));
		assert_eq!(app.index_state.offset(), 999 - app.index_page_size);
		let rendered: String = frame.buffer.content.iter().map(|cell| cell.symbol()).collect();
		assert!(rendered.contains("Vault 998"));
		assert!(!rendered.contains("Vault 000"));

		app.index_state.select(Some(0));
		let frame = terminal.draw(|frame| draw_index(frame, &mut app)).unwrap();
		assert_eq!(app.index_state.offset(), 0);
		let rendered: String = frame.buffer.content.iter().map(|cell| cell.symbol()).collect();
		assert!(rendered.contains("Vault 000"));
		assert!(!rendered.contains("Vault 998"));
	}
}
