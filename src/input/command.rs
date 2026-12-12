use crate::app::App;
use crate::app::Screen::{Edit, Settings};
use crate::db::Entry;
use crate::input::fieldedit::FieldEditor;

pub fn handle_shortcut(app: &mut App, c: char) {
	match c {
		'n' => new_entry(app),
		'c' => open_settings(app),
		'g' => crate::groups_page::open(app, false),
		_ => {}
	}
}

fn new_entry(app: &mut App) {
	// New entries go into the group being browsed.
	let mut entry = Entry::default();
	entry.group = app.group;
	app.edit_original = Some(entry.clone());
	app.edit_entry = Some(entry);
	app.edit_target = None;
	app.edit_state.select(Some(0));
	app.field_editor = Some(FieldEditor::with_text(""));
	app.editing_field = true;
	app.confirm_delete = false;
	app.confirm_exit = false;
	app.show_password = false;
	app.screen = Edit;
}

pub fn preview_entry(app: &mut App) {
	let Some(entry_idx) = app.selected_entry() else {
		return;
	};

	let Some(entry) = app.entries.get(entry_idx) else {
		return;
	};

	app.edit_entry = Some(entry.clone());
	app.edit_original = Some(entry.clone());
	app.edit_target = Some(entry_idx);
	let first = app.visible_entry_fields().next();
	app.edit_state.select(first);
	app.confirm_delete = false;
	app.confirm_exit = false;
	app.show_password = false;
	app.screen = Edit;
}

pub fn open_settings(app: &mut App) {
	app.status = None;
	app.available_themes = match crate::theme::list_theme_names() {
		Ok(themes) => themes,
		Err(err) => {
			app.status = Some(format!("Couldn't list themes: {err:#}"));
			Vec::new()
		}
	};
	let current_idx = app.config.theme.as_deref().and_then(|current| {
		let current = crate::theme::slugify(current);
		app.available_themes.iter().position(|name| crate::theme::slugify(name) == current)
	});
	let selected = current_idx.or(if app.available_themes.is_empty() { None } else { Some(0) });
	app.theme_state.select(selected);
	app.screen = Settings;
}
