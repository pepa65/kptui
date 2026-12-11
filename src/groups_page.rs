use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use keepass::{Database, db::GroupId};
use ratatui::{
	Frame,
	layout::{Constraint, Layout},
	style::Style,
	widgets::{List, ListState, Paragraph},
};

use crate::{
	app::{App, Screen},
	db::{entries_of, save_database},
	input::fieldedit::{EditAction, FieldEditor},
};

#[derive(Default)]
pub struct GroupPage {
	picker: bool,
	list: ListState,
	rows: Vec<GroupId>,
	#[cfg(all(feature = "gui", target_os = "linux", target_env = "gnu"))]
	list_area: ratatui::layout::Rect,
	name: Option<(bool, FieldEditor)>,
	delete: Option<(GroupId, bool)>,
	pending: Option<GroupSave>,
	moving: Option<GroupId>,
}

enum GroupSave {
	Move { id: GroupId, destination: Option<GroupId> },
	Delete { id: GroupId, use_bin: bool, in_bin: bool },
	Name { parent: Option<GroupId>, rename: bool, name: String },
}

pub(crate) fn pending(app: &App) -> bool {
	app.group_page.pending.is_some()
}

#[cfg(all(feature = "gui", target_os = "linux", target_env = "gnu"))]
pub(crate) fn click_row(app: &mut App, grid_row: usize) -> Option<Option<GroupId>> {
	let page = &mut app.group_page;
	if page.name.is_some() || page.delete.is_some() || page.pending.is_some() {
		return None;
	}
	let visible_row = grid_row.checked_sub(usize::from(page.list_area.y))?;
	if visible_row >= usize::from(page.list_area.height) {
		return None;
	}
	let row = page.list.offset() + visible_row;
	let group = if row == 0 { None } else { Some(*page.rows.get(row - 1)?) };
	page.list.select(Some(row));
	Some(group)
}

pub fn path(app: &App, id: Option<GroupId>) -> String {
	let mut path = app.group_path(id);
	if id.is_some() {
		path.push('/');
	}
	path
}

pub fn open(app: &mut App, picker: bool) {
	let selected = if picker { app.edit_entry.as_ref().and_then(|entry| entry.group) } else { app.group };
	open_at(app, picker, selected);
}

fn open_at(app: &mut App, picker: bool, selected: Option<GroupId>) {
	app.group_page = GroupPage { picker, ..GroupPage::default() };
	refresh_rows(app, selected);
	app.status = None;
	app.screen = Screen::Groups;
}

pub(crate) fn request_delete_from_index(app: &mut App, id: GroupId) {
	open_at(app, false, Some(id));
	request_delete(app, id);
}

fn request_delete(app: &mut App, id: GroupId) {
	if let Some(db) = &app.kdbx {
		app.group_page.delete = Some((id, db.recycle_bin_enabled));
	}
}

fn refresh_rows(app: &mut App, selected: Option<GroupId>) {
	let mut rows: Vec<_> = app
		.groups
		.iter()
		.map(|group| group.id)
		.filter(|&id| !app.group_page.moving.is_some_and(|moving| app.kdbx.as_ref().is_some_and(|db| db.group_is_within(id, moving))))
		.collect();
	rows.sort_by_cached_key(|&id| path(app, Some(id)));
	let row = rows.iter().position(|&id| Some(id) == selected).map_or(0, |i| i + 1);
	app.group_page.rows = rows;
	app.group_page.list.select(Some(row));
}

fn select(app: &mut App, group: Option<GroupId>) {
	if let Some(id) = app.group_page.moving {
		app.group_page.pending = Some(GroupSave::Move { id, destination: group });
		app.status = Some("Moving group...".into());
	} else if app.group_page.picker {
		if let Some(entry) = &mut app.edit_entry {
			entry.group = group;
		}
		app.screen = Screen::Edit;
	} else {
		app.group = group;
		app.refresh_filter();
		app.screen = Screen::Index;
	}
}

pub(crate) fn persist_change(app: &mut App, change: impl FnOnce(&mut Database) -> anyhow::Result<()>) -> anyhow::Result<()> {
	let db = app.kdbx.as_mut().ok_or_else(|| anyhow::anyhow!("Database is locked"))?;
	let key = app.db_key.as_ref().ok_or_else(|| anyhow::anyhow!("Database key is unavailable"))?;
	let path = app.config.default_database.as_ref().ok_or_else(|| anyhow::anyhow!("Database path is unavailable"))?;
	let mut candidate = db.clone();
	change(&mut candidate)?;
	save_database(path, key, &mut candidate, &mut [])?;
	*db = candidate;
	let edited_id = app.edit_target.and_then(|i| app.entries.get(i)).and_then(|entry| entry.id);
	app.entries = entries_of(db);
	app.edit_target = edited_id.and_then(|id| app.entries.iter().position(|entry| entry.id == Some(id)));
	app.refresh_filter();
	Ok(())
}

pub fn handle(app: &mut App, key: KeyEvent) {
	if pending(app) {
		return;
	}
	let row = app.group_page.list.selected().unwrap_or(0);
	let group = row.checked_sub(1).and_then(|i| app.group_page.rows.get(i)).copied();
	if let Some((id, use_bin)) = app.group_page.delete {
		let Some(db) = app.kdbx.as_ref() else { return };
		let in_bin = db.recycle_bin.is_some_and(|bin| db.group_is_within(id, bin) || db.group_is_within(bin, id));
		match key.code {
			KeyCode::Char('t' | 'T') if !in_bin => app.group_page.delete = Some((id, !use_bin)),
			KeyCode::Esc | KeyCode::Char('n' | 'N') => app.group_page.delete = None,
			KeyCode::Char('y' | 'Y') => {
				app.group_page.delete = None;
				app.group_page.pending = Some(GroupSave::Delete { id, use_bin, in_bin });
				app.status = Some("Deleting group...".into());
			}
			_ => {}
		}
		return;
	}
	if let Some((rename, editor)) = &mut app.group_page.name {
		match editor.handle_key(key) {
			EditAction::Continue => return,
			EditAction::Cancel => app.group_page.name = None,
			EditAction::Accept => {
				let rename = *rename;
				let name = editor.text().trim().to_string();
				if name.is_empty() || name.contains('/') {
					app.status = Some("Enter a group name without slashes".into());
					return;
				}
				app.group_page.pending = Some(GroupSave::Name { parent: group, rename, name });
				app.status = Some(if rename { "Renaming group..." } else { "Adding group..." }.into());
			}
		}
		return;
	}
	app.status = None;
	let plain_or_ctrl = key.modifiers.is_empty() || key.modifiers == KeyModifiers::CONTROL;
	match key.code {
		KeyCode::Esc => {
			if let Some(id) = app.group_page.moving.take() {
				refresh_rows(app, Some(id));
			} else {
				app.screen = if app.group_page.picker { Screen::Edit } else { Screen::Index };
			}
		}
		KeyCode::Up => app.group_page.list.select(Some(row.saturating_sub(1))),
		KeyCode::Down => app.group_page.list.select(Some((row + 1).min(app.group_page.rows.len()))),
		KeyCode::Home => app.group_page.list.select(Some(0)),
		KeyCode::End => app.group_page.list.select(Some(app.group_page.rows.len())),
		KeyCode::Enter => select(app, group),
		KeyCode::Char('m') if key.modifiers.is_empty() && !app.group_page.picker && app.group_page.moving.is_none() => {
			if let (Some(id), Some(db)) = (group, &app.kdbx) {
				if db.recycle_bin.is_some_and(|bin| db.group_is_within(bin, id)) {
					app.status = Some("The Recycle Bin must stay in place".into());
				} else {
					let parent = app.groups.iter().find(|g| g.id == id).and_then(|g| g.parent);
					app.group_page.moving = Some(id);
					refresh_rows(app, parent);
				}
			}
		}
		KeyCode::Char('n') if plain_or_ctrl && app.group_page.moving.is_none() => {
			app.group_page.name = Some((false, FieldEditor::with_text("")));
		}
		KeyCode::Char('r') if plain_or_ctrl && !app.group_page.picker && app.group_page.moving.is_none() => {
			if let Some(group) = app.groups.iter().find(|candidate| Some(candidate.id) == group) {
				app.group_page.name = Some((true, FieldEditor::with_text(group.name.clone())));
			}
		}
		KeyCode::Char('d') if plain_or_ctrl && !app.group_page.picker && app.group_page.moving.is_none() => {
			if let Some(group) = group {
				request_delete(app, group);
			}
		}
		_ => {}
	}
}

pub(crate) fn process_pending(app: &mut App) {
	let Some(operation) = app.group_page.pending.take() else { return };
	let mut selected = None;
	let result = match operation {
		GroupSave::Move { id, destination } => {
			let result = persist_change(app, |db| {
				let destination = destination.unwrap_or_else(|| db.root().id());
				anyhow::ensure!(db.move_group(id, destination), "Group could not be moved");
				Ok(())
			});
			if result.is_ok() {
				app.group_page.moving = None;
				selected = Some(id);
			}
			result.map(|()| "Group moved")
		}
		GroupSave::Delete { id, use_bin, in_bin } => {
			let moved = use_bin && !in_bin;
			let result = persist_change(app, |db| {
				if !in_bin {
					db.recycle_bin_enabled = use_bin;
				}
				let changed = if moved {
					let bin = db.ensure_recycle_bin();
					db.move_group(id, bin)
				} else {
					db.remove_group(id)
				};
				anyhow::ensure!(changed, "Group could not be deleted");
				Ok(())
			});
			if result.is_ok() {
				if moved {
					selected = app.kdbx.as_ref().and_then(|db| db.recycle_bin);
				}
				if let Some(db) = &app.kdbx
					&& db.recycle_bin.is_some_and(|bin| app.group.is_some_and(|group| db.group_is_within(group, bin)))
				{
					app.group = None;
					app.refresh_filter();
				}
			}
			result.map(|()| if moved { "Group moved to Recycle Bin" } else { "Group deleted" })
		}
		GroupSave::Name { parent, rename, name } => {
			let result = persist_change(app, |db| {
				let id = parent.unwrap_or_else(|| db.root().id());
				let mut target = db.group_mut(id).ok_or_else(|| anyhow::anyhow!("Group is missing"))?;
				if rename {
					target.name = name;
					selected = Some(id);
				} else {
					let mut child = target.add_group();
					child.name = name;
					selected = Some(child.id());
				}
				Ok(())
			});
			if result.is_ok() {
				app.group_page.name = None;
			}
			result.map(|()| if rename { "Group renamed" } else { "Group added" })
		}
	};
	app.status = Some(match result {
		Ok(message) => {
			refresh_rows(app, selected);
			message.into()
		}
		Err(error) => format!("Save failed: {error:#}"),
	});
}

pub fn draw(frame: &mut Frame, app: &mut App) {
	let help: String = if let Some((id, use_bin)) = app.group_page.delete {
		let bin = app.kdbx.as_ref().and_then(|db| db.recycle_bin);
		let in_bin = app.kdbx.as_ref().is_some_and(|db| bin.is_some_and(|bin| db.group_is_within(id, bin) || db.group_is_within(bin, id)));
		if bin == Some(id) {
			"Empty Recycle Bin?  [y] Confirm  [Esc] Cancel".into()
		} else if in_bin {
			"Permanently delete group and contents?  [y] Confirm  [Esc] Cancel".into()
		} else if use_bin {
			"Move group and contents to Recycle Bin ([t] Toggle)?  [y] Confirm  [Esc] Cancel".into()
		} else {
			"Permanently ([t] Toggle) delete group and contents?  [y] Confirm  [Esc] Cancel".into()
		}
	} else if app.group_page.name.is_some() {
		"[Enter] Save  [Esc] Cancel".into()
	} else if let Some(id) = app.group_page.moving {
		let group = app.groups.iter().find(|group| group.id == id);
		let name = group.map_or("", |group| group.name.as_str());
		let parent = path(app, group.and_then(|group| group.parent));
		format!("Move {name} from {parent}  [Enter] Choose destination  [Esc] Cancel")
	} else if app.group_page.picker {
		"[Enter] Select  [n] New  [Esc] Cancel".into()
	} else {
		"[Enter] Select  [n] New  [r] Rename  [m] Move  [d] Delete  [Esc] Back".into()
	};
	let [body, footer] = Layout::vertical([Constraint::Fill(1), Constraint::Length(2)]).areas(frame.area());
	let mut rows: Vec<_> = std::iter::once("/".to_string()).chain(app.group_page.rows.iter().map(|&id| path(app, Some(id)))).collect();
	let mut list_state = app.group_page.list;
	let mut cursor = None;
	if let Some((rename, editor)) = &app.group_page.name {
		let selected = list_state.selected().unwrap_or(0);
		let selected_path = &rows[selected];
		let prefix = if *rename {
			let name = selected_path.trim_end_matches('/');
			name.rfind('/').map_or("", |slash| &name[..=slash])
		} else {
			selected_path.as_str()
		};
		let width = usize::from(body.width);
		let prefix_width = unicode_width::UnicodeWidthStr::width(prefix);
		let (view, col) = editor.single_line_view(width.saturating_sub(prefix_width).max(1));
		let text = format!("{prefix}{}", view.as_str());
		let edit_row = if *rename {
			rows[selected] = text;
			selected
		} else {
			rows.insert(selected + 1, text);
			selected + 1
		};
		list_state.select(Some(edit_row));
		cursor = Some((edit_row, prefix_width + col));
	}
	let block = crate::ui::section("Groups ", &app.theme, 0);
	let inner = block.inner(body);
	#[cfg(all(feature = "gui", target_os = "linux", target_env = "gnu"))]
	{
		app.group_page.list_area = inner;
	}
	let list = List::new(rows).block(block).highlight_style(Style::new().fg(app.theme.selection_fg).bg(app.theme.selection_bg));
	frame.render_stateful_widget(list, body, &mut list_state);
	*app.group_page.list.offset_mut() = list_state.offset();
	if let Some((row, col)) = cursor
		&& let Some(row) = row.checked_sub(list_state.offset())
		&& row < usize::from(inner.height)
		&& col < usize::from(inner.width)
	{
		frame.set_cursor_position((inner.x + col as u16, inner.y + row as u16));
	}
	let help = match &app.status {
		Some(status) if pending(app) => status.clone(),
		Some(status) => format!("{help}\n{status}"),
		None => help,
	};
	frame.render_widget(Paragraph::new(help).style(Style::new().fg(app.theme.accent)).wrap(ratatui::widgets::Wrap { trim: true }), footer);
}

#[cfg(test)]
mod tests {
	use super::*;
	use zeroize::Zeroizing;

	#[cfg(all(feature = "gui", target_os = "linux", target_env = "gnu"))]
	#[test]
	fn group_clicks_follow_scroll_offset_and_ignore_the_footer() {
		let mut app = crate::app::start(false, Zeroizing::new(String::new()));
		let first = GroupId::new();
		let second = GroupId::new();
		app.group_page.rows = vec![first, second];
		app.group_page.list_area = ratatui::layout::Rect::new(0, 1, 30, 2);
		assert_eq!(click_row(&mut app, 0), None);
		assert_eq!(click_row(&mut app, 1), Some(None));
		*app.group_page.list.offset_mut() = 1;
		assert_eq!(click_row(&mut app, 2), Some(Some(second)));
		assert_eq!(app.group_page.list.selected(), Some(2));
		assert_eq!(click_row(&mut app, 3), None);
		app.group_page.delete = Some((second, false));
		assert_eq!(click_row(&mut app, 1), None);
	}

	#[test]
	fn deleted_group_moves_to_bin_and_disappears_from_the_root_index() {
		let mut app = crate::app::start(false, Zeroizing::new(String::new()));
		let password = Zeroizing::new("test password".into());
		let path = crate::util::expand_tilde("~/groups-test.kdbx");
		let (mut db, key, _) = crate::db::create_database(&path, 1, &password, None, crate::config::MIB).unwrap();
		let mut root = db.root_mut();
		let mut group = root.add_group();
		group.name = "Nested".into();
		let id = group.id();
		group.add_entry().set_unprotected("Title", "Example");
		app.entries = entries_of(&db);
		app.kdbx = Some(db);
		app.db_key = Some(key);
		app.config.default_database = Some(path.clone());
		app.refresh_filter();
		assert!(app.filtered.is_empty());

		app.screen = Screen::Index;
		crate::app::handle_key(&mut app, KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
		assert!(app.screen == Screen::Groups);
		assert_eq!(app.group_page.list.selected(), Some(1));
		assert_eq!(app.group_page.delete, Some((id, false)));
		handle(&mut app, KeyEvent::from(KeyCode::Char('t')));
		handle(&mut app, KeyEvent::from(KeyCode::Char('y')));
		assert_eq!(app.status.as_deref(), Some("Deleting group..."));
		process_pending(&mut app);
		assert!(app.screen == Screen::Groups);
		assert!(app.filtered.is_empty());
		let (db, _, _) = crate::db::unlock_database(&path, &password, None).unwrap();
		let bin = db.recycle_bin.unwrap();
		assert!(db.recycle_bin_enabled);
		assert!(db.group_is_within(id, bin));

		open(&mut app, false);
		handle(&mut app, KeyEvent::from(KeyCode::Down));
		handle(&mut app, KeyEvent::from(KeyCode::Char('d')));
		assert_eq!(app.group_page.delete, Some((bin, true)));
		handle(&mut app, KeyEvent::from(KeyCode::Char('y')));
		assert_eq!(app.status.as_deref(), Some("Deleting group..."));
		process_pending(&mut app);
		let (db, _, entries) = crate::db::unlock_database(&path, &password, None).unwrap();
		assert!(entries.is_empty());
		assert_eq!(db.recycle_bin, None);

		// Add below the root, then rename the selected child without leaving Groups.
		handle(&mut app, KeyEvent::from(KeyCode::Char('n')));
		for ch in "Work".chars() {
			handle(&mut app, KeyEvent::from(KeyCode::Char(ch)));
		}
		handle(&mut app, KeyEvent::from(KeyCode::Enter));
		assert_eq!(app.status.as_deref(), Some("Adding group..."));
		process_pending(&mut app);
		assert!(app.screen == Screen::Groups);
		assert_eq!(app.group_page.list.selected(), Some(1));
		let child = app.group_page.rows[0];

		handle(&mut app, KeyEvent::from(KeyCode::Char('r')));
		handle(&mut app, KeyEvent::from(KeyCode::End));
		handle(&mut app, KeyEvent::from(KeyCode::Char('2')));
		handle(&mut app, KeyEvent::from(KeyCode::Enter));
		assert_eq!(app.status.as_deref(), Some("Renaming group..."));
		process_pending(&mut app);
		assert!(app.screen == Screen::Groups);
		assert_eq!(app.kdbx.as_ref().unwrap().group(child).unwrap().name, "Work2");
		handle(&mut app, KeyEvent::from(KeyCode::Enter));
		assert!(app.screen == Screen::Index);
		assert_eq!(app.group, Some(child));

		let db = app.kdbx.as_mut().unwrap();
		let descendant = db.group_mut(child).unwrap().add_group().id();
		let destination = db.root_mut().add_group().id();
		app.refresh_filter();
		open(&mut app, false);
		handle(&mut app, KeyEvent::from(KeyCode::Char('m')));
		assert!(!app.group_page.rows.contains(&child));
		assert!(!app.group_page.rows.contains(&descendant));
		handle(&mut app, KeyEvent::from(KeyCode::Down));
		handle(&mut app, KeyEvent::from(KeyCode::Enter));
		assert_eq!(app.status.as_deref(), Some("Moving group..."));
		process_pending(&mut app);
		assert!(app.screen == Screen::Groups);
		let (db, _, _) = crate::db::unlock_database(&path, &password, None).unwrap();
		assert_eq!(db.group(destination).unwrap().group_ids().next(), Some(child));
		assert!(db.group_is_within(descendant, child));
	}
}
