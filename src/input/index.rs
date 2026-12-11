use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use zeroize::Zeroize;

use crate::app::App;
use crate::input::command::{handle_shortcut, preview_entry};
use crate::input::{secret_pop, secret_push};

fn entry_in_bin(app: &App, index: usize) -> bool {
	app.kdbx.as_ref().is_some_and(|db| {
		db.recycle_bin
			.is_some_and(|bin| app.entries.get(index).and_then(|entry| entry.group).is_some_and(|group| db.group_is_within(group, bin)))
	})
}

fn entry_delete_hint(use_bin: bool, in_bin: bool) -> String {
	let question = if in_bin {
		"Permanently delete entry?"
	} else if use_bin {
		"Move entry to Recycle Bin ([t] Toggle)?"
	} else {
		"Permanently ([t] Toggle) delete entry?"
	};
	format!("{question}  [y] Confirm  [Esc] Cancel")
}

fn start_delete_confirmation(app: &mut App, index: usize) {
	app.confirm_index_delete = Some(index);
	app.delete_to_bin = app.kdbx.as_ref().is_some_and(|db| db.recycle_bin_enabled);
	app.status = Some(entry_delete_hint(app.delete_to_bin, entry_in_bin(app, index)));
}

fn handle_delete_confirmation(app: &mut App, key: KeyCode) {
	let Some(index) = app.confirm_index_delete else { return };
	let in_bin = entry_in_bin(app, index);
	match crate::input::normalize_shortcut(key) {
		KeyCode::Char('t') if !in_bin => {
			app.delete_to_bin = !app.delete_to_bin;
			app.status = Some(entry_delete_hint(app.delete_to_bin, false));
		}
		KeyCode::Esc | KeyCode::Char('n') => {
			app.confirm_index_delete = None;
			app.status = None;
		}
		KeyCode::Char('y') => {
			app.confirm_index_delete = None;
			let Some(id) = app.entries.get(index).and_then(|entry| entry.id) else {
				app.status = Some("Entry has not been saved".into());
				return;
			};
			let use_bin = app.delete_to_bin;
			let moved = use_bin && !in_bin;
			app.status = Some(
				match crate::groups_page::persist_change(app, |db| {
					if !in_bin {
						db.recycle_bin_enabled = use_bin;
					}
					if moved {
						let bin = db.ensure_recycle_bin();
						anyhow::ensure!(db.move_entry(id, bin), "Entry could not be moved");
					} else {
						db.entry_mut(id).ok_or_else(|| anyhow::anyhow!("Entry no longer exists"))?.remove();
					}
					Ok(())
				}) {
					Ok(()) if moved => "Entry moved to Recycle Bin".into(),
					Ok(()) => "Entry deleted".into(),
					Err(error) => format!("Delete failed: {error:#}"),
				},
			);
		}
		_ => {}
	}
}

fn move_selection_to(app: &mut App, selected: usize) {
	let row_count = app.row_count();
	if row_count == 0 {
		return;
	}

	app.status = None;
	app.index_state.select(Some(selected.min(row_count - 1)));
}

fn go_to_parent(app: &mut App) {
	let Some(current) = app.group else { return };
	app.group = app.groups.iter().find(|group| group.id == current).and_then(|group| group.parent);
	app.status = None;
	app.refresh_filter();
	if let Some(row) = app.index_groups.iter().position(|&index| app.groups[index].id == current) {
		app.index_state.select(Some(row));
	}
}

pub fn handle_index_input(app: &mut App, key: KeyEvent) {
	if app.confirm_index_delete.is_some() {
		handle_delete_confirmation(app, key.code);
		return;
	}

	if key.modifiers.contains(KeyModifiers::CONTROL) {
		if let KeyCode::Char(c) = key.code {
			app.status = None;
			if c.eq_ignore_ascii_case(&'d') {
				if let Some(group) = app.index_state.selected().and_then(|row| app.index_group_at(row)) {
					crate::groups_page::request_delete_from_index(app, group.id);
				} else if let Some(index) = app.selected_entry() {
					start_delete_confirmation(app, index);
				}
			} else if c.eq_ignore_ascii_case(&'f') {
				app.search_notes = !app.search_notes;
				app.refresh_filter();
			} else {
				handle_shortcut(app, c.to_ascii_lowercase());
			}
		}
		return;
	}

	match key.code {
		KeyCode::Char(c) => {
			app.status = None;

			if app.query.len() < app.max_len {
				secret_push(&mut app.query, c);
				app.refresh_filter();
			}
		}

		KeyCode::Backspace => {
			app.status = None;
			secret_pop(&mut app.query);
			app.refresh_filter();
		}

		KeyCode::Enter | KeyCode::Right => {
			app.status = None;
			if let Some(group) = app.index_state.selected().and_then(|row| app.index_group_at(row)) {
				app.group = Some(group.id);
				app.refresh_filter();
			} else if key.code == KeyCode::Enter {
				preview_entry(app);
			}
		}

		KeyCode::Left => go_to_parent(app),

		KeyCode::Esc if !app.query.is_empty() => {
			app.status = None;
			app.query.zeroize();
			app.refresh_filter();
		}

		KeyCode::Esc if app.group.is_some() => go_to_parent(app),

		KeyCode::Esc => {
			app.should_quit = true;
		}

		KeyCode::Down => {
			let row_count = app.row_count();

			if row_count == 0 {
				return;
			}

			app.status = None;

			let selected = app.index_state.selected().unwrap_or(0);

			let next = if selected >= row_count - 1 { 0 } else { selected + 1 };

			app.index_state.select(Some(next));
		}

		KeyCode::Up => {
			let row_count = app.row_count();

			if row_count == 0 {
				return;
			}

			app.status = None;

			let selected = app.index_state.selected().unwrap_or(0);

			let prev = if selected == 0 { row_count - 1 } else { selected - 1 };

			app.index_state.select(Some(prev));
		}

		KeyCode::PageDown => {
			let row_count = app.row_count();
			if row_count == 0 {
				return;
			}

			app.status = None;
			let selected = app.index_state.selected().unwrap_or(0);
			let next = selected.saturating_add(app.index_page_size).min(row_count - 1);
			app.index_state.select(Some(next));
		}

		KeyCode::PageUp => {
			let row_count = app.row_count();
			if row_count == 0 {
				return;
			}

			app.status = None;
			let selected = app.index_state.selected().unwrap_or(0);
			let prev = selected.saturating_sub(app.index_page_size);
			app.index_state.select(Some(prev));
		}

		KeyCode::Home => {
			move_selection_to(app, 0);
		}

		KeyCode::End if app.row_count() > 0 => {
			move_selection_to(app, app.row_count() - 1);
		}

		_ => {}
	}
}
