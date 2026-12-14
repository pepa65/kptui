use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use keepass::config::DatabaseVersion;
use zeroize::{Zeroize, Zeroizing};

use crate::app::{App, Screen, TotpCache};
use crate::db::{parse_totp_edit_value, save_database_as, totp_edit_value};
use crate::input::command::preview_entry;
use crate::input::fieldedit::{EditAction, FieldEditor};
use std::time::Instant;

const GROUP_INDEX: usize = 1;
const NAME_INDEX: usize = 0;
const USER_INDEX: usize = 2;
const PASSWORD_INDEX: usize = 3;
const URL_INDEX: usize = 4;
const TOTP_INDEX: usize = 5;
pub(crate) const ATTRIBUTES_INDEX: usize = 6;
pub(crate) const NOTES_INDEX: usize = 7;

fn is_reveal_key(key: &KeyEvent) -> bool {
	matches!(key.code, KeyCode::Char('r' | 'R')) && key.modifiers.contains(KeyModifiers::CONTROL)
}

pub fn handle_edit_input(app: &mut App, key: KeyEvent) {
	if app.attributes_open {
		crate::input::attributes::handle_attributes_input(app, key);
		return;
	}
	if app.editing_field {
		// Control-R shows or hides the password while editing it, too.
		if is_reveal_key(&key) && app.edit_state.selected() == Some(PASSWORD_INDEX) {
			app.show_password = !app.show_password;
			return;
		}
		handle_field_input(app, key);
		return;
	}

	if app.confirm_exit {
		handle_exit_confirmation(app, key.code);
		return;
	}

	match key.code {
		KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
			request_save(app);
		}
		KeyCode::Char('c' | 'C') if key.modifiers.contains(KeyModifiers::CONTROL) && app.tmux_copy() => copy_selected_field(app),
		_ if is_reveal_key(&key) => {
			app.status = None;
			app.show_password = !app.show_password;
		}
		_ => {
			app.status = None;
			match key.code {
				KeyCode::Esc => request_close_edit(app),
				KeyCode::Enter => start_editing_field(app),
				KeyCode::PageUp => {
					app.field_editor_scroll = app.field_editor_scroll.saturating_sub(1);
				}
				KeyCode::PageDown => {
					app.field_editor_scroll = app.field_editor_scroll.saturating_add(1);
				}
				KeyCode::Down => move_selection(app, 1),
				KeyCode::Up => move_selection(app, -1),
				_ => {}
			}
		}
	}
}

fn copy_selected_field(app: &mut App) {
	let Some(selected) = app.edit_state.selected().filter(|&field| app.entry_field_visible(field)) else { return };
	let Some(entry) = app.edit_entry.as_ref() else { return };
	if selected == TOTP_INDEX && app.totp_cache.as_ref().is_none_or(|cache| cache.expires <= Instant::now()) {
		app.totp_cache =
			crate::db::current_totp_code(&entry.totp).map(|code| TotpCache { code: code.code, next: code.next, expires: Instant::now() + code.valid_for });
	}
	let (label, value) = match selected {
		NAME_INDEX => ("Name", entry.name.as_str()),
		USER_INDEX => ("User", entry.user.as_str()),
		PASSWORD_INDEX => ("Password", entry.password.as_str()),
		URL_INDEX => ("URL", entry.url.as_str()),
		TOTP_INDEX => ("TOTP", app.totp_cache.as_ref().map_or("", |cache| cache.code.as_str())),
		NOTES_INDEX => ("Notes", entry.notes.as_str()),
		_ => return,
	};
	app.status = Some(if value.is_empty() {
		format!("{label} is empty, nothing copied")
	} else {
		match app.tmux_buffer.copy(value, app.config.clear_tmux) {
			Ok(()) => format!("{label} copied to tmux; expires in {}s", app.config.clear_tmux.as_secs()),
			Err(error) => format!("{label} not copied: {error:#}"),
		}
	});
}

fn move_selection(app: &mut App, delta: i32) {
	let fields: Vec<_> = app.visible_entry_fields().collect();
	let next = app
		.edit_state
		.selected()
		.and_then(|selected| fields.iter().position(|&field| field == selected))
		.map_or(0, |row| (row as i32 + delta).rem_euclid(fields.len() as i32) as usize);
	let next = fields.get(next).copied();
	app.edit_state.select(next);
}

fn start_editing_field(app: &mut App) {
	let Some(selected) = app.edit_state.selected().filter(|&field| app.entry_field_visible(field)) else { return };

	let Some(entry) = app.edit_entry.as_ref() else {
		return;
	};

	match selected {
		GROUP_INDEX => {
			crate::groups_page::open(app, true);
			return;
		}
		NAME_INDEX => {
			app.field_editor = Some(FieldEditor::with_text(&entry.name));
		}

		USER_INDEX => {
			app.field_editor = Some(FieldEditor::with_text(&entry.user));
		}

		PASSWORD_INDEX => {
			app.field_editor = Some(FieldEditor::with_text(&entry.password));
		}

		URL_INDEX => {
			app.field_editor = Some(FieldEditor::with_text(&entry.url));
		}

		TOTP_INDEX => {
			app.field_editor = Some(FieldEditor::with_text(totp_edit_value(&entry.totp)));
		}

		ATTRIBUTES_INDEX => {
			crate::input::attributes::open(app);
			return;
		}

		NOTES_INDEX => {
			app.field_editor = Some(FieldEditor::with_multiline_text(&entry.notes));
		}

		_ => return,
	}

	app.editing_field = true;
	app.status = None;
}

fn handle_field_input(app: &mut App, key: KeyEvent) {
	let action = match app.field_editor.as_mut() {
		Some(editor) => editor.handle_key(key),
		None => {
			app.editing_field = false;
			return;
		}
	};

	match action {
		EditAction::Continue => {}

		EditAction::Accept => commit_field(app),

		EditAction::Cancel => {
			app.editing_field = false;
			app.field_editor = None;
		}
	}
}

/// Wipes the old value, then moves the new one in without copying.
fn set_field(slot: &mut String, mut value: Zeroizing<String>) {
	slot.zeroize();
	*slot = std::mem::take(&mut *value);
}

fn commit_field(app: &mut App) {
	let selected = app.edit_state.selected().unwrap_or(0);

	let mut value = app.field_editor.take().map(|editor| editor.into_text()).unwrap_or_else(|| Zeroizing::new(String::new()));

	if selected == TOTP_INDEX {
		match parse_totp_edit_value(&value) {
			Ok(totp) => {
				if let Some(entry) = app.edit_entry.as_mut() {
					entry.totp.zeroize();
					entry.totp = totp;
				}
				app.editing_field = false;
				app.totp_cache = None;
			}
			Err(err) => {
				app.status = Some(format!("TOTP should be SECRET DIGITS PERIOD: {err}"));
				app.field_editor = Some(FieldEditor::with_text(value.as_str()));
			}
		}
		return;
	}
	if let Some(entry) = app.edit_entry.as_mut() {
		match selected {
			NAME_INDEX => {
				entry.name = if value.trim().is_empty() { String::new() } else { std::mem::take(&mut *value) };
			}
			USER_INDEX => set_field(&mut entry.user, value),
			PASSWORD_INDEX => set_field(&mut entry.password, value),
			URL_INDEX => entry.url = std::mem::take(&mut *value),
			NOTES_INDEX => set_field(&mut entry.notes, value),
			_ => {}
		}
	}
	app.editing_field = false;
}

fn request_close_edit(app: &mut App) {
	if has_unsaved_changes(app) {
		app.confirm_exit = true;
		app.status = Some("Save changes? [y] Yes  [n] No".to_string());
	} else {
		reset_edit_state(app);
	}
}

fn has_unsaved_changes(app: &App) -> bool {
	let (Some(entry), Some(original)) = (app.edit_entry.as_ref(), app.edit_original.as_ref()) else {
		return false;
	};

	entry.name != original.name
		|| entry.user != original.user
		|| entry.password != original.password
		|| entry.url != original.url
		|| entry.totp != original.totp
		|| entry.notes != original.notes
		|| entry.attributes != original.attributes
		|| entry.group != original.group
}

fn handle_exit_confirmation(app: &mut App, key: KeyCode) {
	match crate::input::normalize_shortcut(key) {
		KeyCode::Char('y') => {
			request_save(app);
		}
		KeyCode::Char('n') => {
			app.confirm_exit = false;
			reset_edit_state(app);
			app.status = Some("Changes discarded".to_string());
		}
		KeyCode::Esc => {
			app.confirm_exit = false;
			app.status = None;
		}
		_ => {}
	}
}

fn request_save(app: &mut App) {
	let version = match app.kdbx.as_ref().map(|db| &db.config.version) {
		Some(DatabaseVersion::KDB4(0)) => DatabaseVersion::KDB4(0),
		_ => DatabaseVersion::KDB4(1),
	};
	app.status = Some(format!("Saving as {version}..."));
	app.pending_save = Some(version);
}

fn reset_edit_state(app: &mut App) {
	crate::input::attributes::close(app);
	app.edit_entry = None;
	app.edit_original = None;
	app.edit_target = None;
	app.editing_field = false;
	app.field_editor = None;
	app.field_editor_scroll = 0;
	app.confirm_exit = false;
	app.edit_state.select(None);
	app.screen = Screen::Index;
	app.totp_cache = None;
	app.show_password = false;
}

pub(crate) fn process_pending_save(app: &mut App) {
	let Some(version) = app.pending_save.take() else {
		return;
	};

	if app.screen == Screen::Settings {
		crate::input::settings::process_format_save(app, version);
		return;
	}

	let close_after_save = app.confirm_exit;
	let (Some(db), Some(key), Some(path)) = (app.kdbx.as_mut(), app.db_key.as_ref(), app.config.default_database.as_ref()) else {
		app.status = Some("Not saved: database is locked".to_string());
		app.confirm_exit = false;
		return;
	};

	let mut candidate = db.clone();
	let mut entry = app
		.edit_entry
		.clone()
		.filter(|entry| app.edit_target.map_or_else(|| !entry.name.trim().is_empty(), |i| i < app.entries.len()));
	let entries = entry.as_mut().map_or(&mut [][..], std::slice::from_mut);
	let message = format!("Saved as {version}");
	if let Err(error) = save_database_as(path, key, &mut candidate, entries, version) {
		app.confirm_exit = false;
		app.status = Some(format!("Failed to save: {error:#}"));
		return;
	}
	*db = candidate;
	let saved_idx = entry.map(|entry| {
		if let Some(index) = app.edit_target
			&& let Some(slot) = app.entries.get_mut(index)
		{
			*slot = entry;
			index
		} else {
			app.entries.push(entry);
			app.entries.len() - 1
		}
	});
	app.refresh_filter();
	reset_edit_state(app);
	if let Some(saved_idx) = saved_idx
		&& let Some(row) = app.row_of_entry(saved_idx)
	{
		app.index_state.select(Some(row));
		if !close_after_save {
			preview_entry(app);
		}
	}
	app.status = Some(message);
}

#[cfg(test)]
mod save_shortcut_tests {
	use super::*;

	#[test]
	fn confirmed_exit_writes_changes_to_disk() {
		let path = std::env::temp_dir().join(format!("kptui-confirm-save-{}.kdbx", std::process::id()));
		let password = Zeroizing::new("save-test".to_string());
		let (mut db, key, _) = crate::db::create_database(&path, 1, &password, None, crate::config::MIB).unwrap();
		db.config.version = DatabaseVersion::KDB4(0);
		let mut app = crate::app::start(false, Zeroizing::new(String::new()));
		app.kdbx = Some(db);
		app.db_key = Some(key);
		app.config.default_database = Some(path.clone());

		// Cover a new entry, then updates to the existing entry in both formats.
		for minor in [0, 1] {
			app.kdbx.as_mut().unwrap().config.version = DatabaseVersion::KDB4(minor);
			app.screen = Screen::Edit;
			app.edit_target = if app.entries.is_empty() { None } else { Some(0) };
			let original = app.entries.first().cloned().unwrap_or_default();
			let mut edited = original.clone();
			edited.name = format!("Name {minor}");
			edited.user = format!("User {minor}");
			edited.password = format!("Password {minor}");
			edited.url = format!("https://example.com/{minor}");
			edited.totp = "otpauth://totp/?secret=JBSWY3DPEHPK3PXP&digits=6&period=30".to_string();
			edited.notes = format!("Notes {minor}\nSecond line");
			app.edit_original = Some(original);
			app.edit_entry = Some(edited.clone());

			handle_edit_input(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
			assert!(app.confirm_exit);
			handle_edit_input(&mut app, KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
			assert!(app.confirm_exit);
			assert_eq!(app.pending_save, Some(DatabaseVersion::KDB4(minor)));
			assert_eq!(app.status, Some(format!("Saving as KDBX4.{minor}...")));
			process_pending_save(&mut app);
			assert!(app.screen == Screen::Index);
			assert!(!app.confirm_exit);
			assert_eq!(app.status, Some(format!("Saved as KDBX4.{minor}")));

			let (reopened, _, entries) = crate::db::unlock_database(&path, &password, None).unwrap();
			assert_eq!(reopened.config.version, DatabaseVersion::KDB4(minor));
			assert_eq!(entries.len(), 1);
			let entry = &entries[0];
			assert_eq!(entry.name, edited.name);
			assert_eq!(entry.user, edited.user);
			assert_eq!(entry.password, edited.password);
			assert_eq!(entry.url, edited.url);
			assert_eq!(entry.totp, edited.totp);
			assert_eq!(entry.notes, edited.notes);
		}
		std::fs::remove_file(path).unwrap();
	}

	#[test]
	fn saves_database_when_selected_entry_is_absent() {
		let path = std::env::temp_dir().join(format!("kptui-save-without-entry-{}.kdbx", std::process::id()));
		let password = Zeroizing::new("save-test".to_string());
		let (mut db, key, _) = crate::db::create_database(&path, 1, &password, None, crate::config::MIB).unwrap();
		db.root_mut().add_entry().set_unprotected(keepass::db::fields::TITLE, "Existing entry");
		let mut app = crate::app::start(false, Zeroizing::new(String::new()));
		app.kdbx = Some(db);
		app.db_key = Some(key);
		app.config.default_database = Some(path.clone());

		for minor in [0, 1] {
			if minor == 1 {
				app.edit_entry = Some(crate::db::Entry::default());
				app.edit_target = Some(100);
			}
			app.pending_save = Some(DatabaseVersion::KDB4(minor));
			process_pending_save(&mut app);
			assert_eq!(app.status, Some(format!("Saved as KDBX4.{minor}")));
			let (db, _, entries) = crate::db::unlock_database(&path, &password, None).unwrap();
			assert_eq!(db.config.version, DatabaseVersion::KDB4(minor));
			assert_eq!(entries.len(), 1);
			assert_eq!(entries[0].name, "Existing entry");
		}
		std::fs::remove_file(path).unwrap();
	}

	#[test]
	fn save_shortcut_preserves_the_current_format() {
		let mut app = crate::app::start(false, Zeroizing::new(String::new()));
		for minor in [0, 1] {
			let mut db = keepass::Database::new();
			db.config.version = DatabaseVersion::KDB4(minor);
			app.kdbx = Some(db);
			handle_edit_input(&mut app, KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
			assert_eq!(app.pending_save, Some(DatabaseVersion::KDB4(minor)));
		}
	}
}
