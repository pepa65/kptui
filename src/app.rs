use std::io::{self, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::{
	cursor::{MoveTo, RestorePosition, SavePosition},
	event::{self, Event, KeyEvent},
	queue,
	style::{Print, ResetColor, SetForegroundColor},
	terminal::{Clear, ClearType},
};
use keepass::db::GroupId;
use keepass::{Database, DatabaseKey};
use ratatui::{
	Frame, Terminal,
	backend::{CrosstermBackend, IntoCrossterm},
	style::Style,
	widgets::{Block, ListState, TableState},
};
use zeroize::{Zeroize, Zeroizing};

use crate::config::{Config, load_config};
use crate::db::Entry;
use crate::groups::GroupInfo;
use crate::input::SECRET_CAP;
use crate::input::edit::{handle_edit_input, process_pending_save};
use crate::input::fieldedit::FieldEditor;
use crate::input::index::handle_index_input;
use crate::input::login::{attempt_unlock, create_database_with_password, database_missing, handle_login_input, request_unlock};
use crate::input::settings::handle_settings_input;
use crate::theme::{Theme, load_theme};
use crate::ui::edit::{EditView, TerminalNotes, draw_edit, draw_edit_with_terminal_notes};
use crate::ui::index::draw_index;
use crate::ui::login::draw_login;
use crate::ui::settings::draw_settings;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Screen {
	Login,
	Index,
	Edit,
	Settings,
	Groups,
}

#[derive(PartialEq, Eq)]
pub enum KeyfileChangeStep {
	Current,
	Path,
}

#[derive(PartialEq, Eq)]
pub enum PasswordChangeStep {
	Current,
	New,
	ConfirmNew,
}

#[derive(PartialEq, Eq)]
pub enum ImportStep {
	Path,
	KdbxPassword,
}

#[derive(PartialEq, Eq)]
pub enum ExportStep {
	Path,
	Confirm,
}

/// What the attribute editor is changing.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AttributeEdit {
	/// The name of a new attribute (`None`), or of an existing one.
	Name(Option<usize>),
	/// The value of an attribute.
	Value(usize),
}

pub struct TotpCache {
	pub code: Zeroizing<String>,
	pub next: Zeroizing<String>,
	pub expires: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KdfChange {
	Iterations(u64),
	Memory(u64),
}

pub struct App {
	pub screen: Screen,
	pub login_settings: bool,
	pub db_version: Option<String>,
	pub password: Zeroizing<String>,
	pub changing_keyfile: bool,
	pub keyfile_change_step: KeyfileChangeStep,
	pub keyfile_path_buffer: String,
	pub totp_cache: Option<TotpCache>,
	pub query: Zeroizing<String>,
	pub search_notes: bool,
	pub max_len: usize,
	pub index_state: TableState,
	pub index_page_size: usize,
	pub confirm_index_delete: Option<usize>,
	pub delete_to_bin: bool,
	pub edit_state: ListState,
	pub edit_entry: Option<Entry>,
	pub edit_original: Option<Entry>,
	pub edit_target: Option<usize>,
	pub editing_field: bool,
	pub field_editor: Option<FieldEditor>,
	pub field_editor_scroll: usize,
	pub pending_save: Option<keepass::config::DatabaseVersion>,
	pub pending_unlock: bool,
	pub pending_kdf_change: Option<KdfChange>,
	pub pending_settings_save: Option<crate::input::settings::SettingsSave>,
	pub confirm_delete: bool,
	pub confirm_exit: bool,

	/// The additional attributes of the open entry are shown.
	pub attributes_open: bool,
	pub attribute_state: ListState,
	pub attribute_edit: Option<AttributeEdit>,
	pub attribute_scroll: usize,
	pub attribute_label_rows: Vec<(u16, usize)>,
	pub confirm_attribute_delete: bool,
	/// Whether the password of the open entry is shown (Control-R), instead of dots.
	pub show_password: bool,
	pub entries: Vec<Entry>,
	/// The entries on the Index.
	pub filtered: Vec<usize>,
	pub index_groups: Vec<usize>,
	/// All groups below the root group.
	pub groups: Vec<GroupInfo>,
	pub group_page: crate::groups_page::GroupPage,
	/// The group being browsed (`None`: the root group).
	pub group: Option<GroupId>,
	pub kdbx: Option<Database>,
	pub db_key: Option<DatabaseKey>,
	pub theme: Theme,
	pub config: Config,

	pub creating_database: bool,
	pub confirming_new_db_password: bool,
	pub new_db_confirm: Zeroizing<String>,

	pub available_themes: Vec<String>,
	pub settings_state: ListState,
	pub show_field_cursor: usize,
	pub choosing_theme: bool,
	pub theme_state: ListState,

	pub changing_password: bool,
	pub password_change_step: PasswordChangeStep,
	pub current_password_buffer: Zeroizing<String>,
	pub new_password_buffer: Zeroizing<String>,
	pub new_password_confirm: Zeroizing<String>,

	pub importing_database: bool,
	pub import_step: ImportStep,
	pub import_kdbx_password_buffer: Zeroizing<String>,
	pub pending_import_path: Option<PathBuf>,

	pub exporting_database: bool,
	pub export_step: ExportStep,
	pub pending_export_path: Option<PathBuf>,

	pub login_error: Option<String>,

	pub last_activity: Instant,

	pub status: Option<String>,

	pub should_quit: bool,
	pub slim_mode: bool,
	pub tmux_buffer: crate::tmux::TmuxBuffer,
}

impl App {
	pub fn tmux_copy(&self) -> bool {
		!self.config.clear_tmux.is_zero() && crate::tmux::available()
	}

	pub(crate) fn recycle_bin_scope(&self) -> Option<(&Database, GroupId)> {
		let db = self.kdbx.as_ref()?;
		let bin = db.recycle_bin?;
		db.group_is_within(self.group?, bin).then_some((db, bin))
	}

	pub fn entry_field_visible(&self, field: usize) -> bool {
		crate::config::ENTRY_FIELDS
			.get(field)
			.is_some_and(|&(field, _)| (field == crate::config::EntryField::Name && self.edit_target.is_none()) || !self.config.hide_fields.contains(&field))
	}

	pub fn visible_entry_fields(&self) -> impl Iterator<Item = usize> + '_ {
		(0..crate::config::ENTRY_FIELDS.len()).filter(|&field| self.entry_field_visible(field))
	}

	fn compute_filtered(&self) -> Vec<usize> {
		let query = Zeroizing::new(self.query.to_lowercase());
		let recycle_bin_scope = self.recycle_bin_scope();

		let mut indices: Vec<usize> = self
			.entries
			.iter()
			.enumerate()
			.filter(|(_, entry)| {
				if query.is_empty() {
					return entry.group == self.group;
				}
				if let Some((db, bin)) = recycle_bin_scope
					&& !entry.group.is_some_and(|group| db.group_is_within(group, bin))
				{
					return false;
				}
				Zeroizing::new(entry.name.to_lowercase()).contains(query.as_str())
					|| Zeroizing::new(entry.user.to_lowercase()).contains(query.as_str())
					|| (self.search_notes && Zeroizing::new(entry.notes.to_lowercase()).contains(query.as_str()))
			})
			.map(|(i, _)| i)
			.collect();

		indices.sort_by(|&a, &b| {
			let ea = &self.entries[a];
			let eb = &self.entries[b];
			let a = Zeroizing::new(ea.name.to_lowercase());
			let b = Zeroizing::new(eb.name.to_lowercase());
			a.cmp(&b)
		});

		indices
	}

	pub fn refresh_filter(&mut self) {
		self.groups = self.kdbx.as_ref().map(crate::groups::groups_of).unwrap_or_default();
		if self.group.is_some_and(|id| !self.groups.iter().any(|group| group.id == id)) {
			self.group = None;
		}

		self.index_groups = if self.query.is_empty() { crate::groups::children(&self.groups, self.group) } else { Vec::new() };
		self.filtered = self.compute_filtered();

		let count = self.row_count();
		self.index_state.select(if count == 0 { None } else { Some(0) });
	}

	/// The number of child groups and matching entries on the Index.
	pub fn row_count(&self) -> usize {
		self.index_groups.len() + self.filtered.len()
	}

	pub fn index_group_at(&self, row: usize) -> Option<&GroupInfo> {
		self.index_groups.get(row).and_then(|&index| self.groups.get(index))
	}

	pub fn index_entry_at(&self, row: usize) -> Option<usize> {
		self.filtered.get(row.checked_sub(self.index_groups.len())?).copied()
	}

	/// The entry on the selected Index row, as an index into `entries`.
	pub fn selected_entry(&self) -> Option<usize> {
		self.index_entry_at(self.index_state.selected()?)
	}

	/// The Index row showing an entry.
	pub fn row_of_entry(&self, entry: usize) -> Option<usize> {
		self.filtered.iter().position(|&index| index == entry).map(|row| self.index_groups.len() + row)
	}

	/// The path of a group, like `/Internet/Email`.
	pub fn group_path(&self, group: Option<GroupId>) -> String {
		crate::groups::path(&self.groups, group)
	}
}

pub fn maybe_auto_exit(app: &mut App) {
	if !matches!(app.screen, Screen::Index | Screen::Edit | Screen::Settings | Screen::Groups) {
		return;
	}

	if app.config.auto_exit.is_zero() || app.last_activity.elapsed() < app.config.auto_exit {
		return;
	}

	app.should_quit = true;
}

// Test convenience: invalid test configurations are failures, never defaults.
#[cfg(test)]
pub fn start(slim_mode: bool, password: Zeroizing<String>) -> App {
	try_start(slim_mode, password).expect("test configuration should load")
}

pub fn try_start(slim_mode: bool, password: Zeroizing<String>) -> anyhow::Result<App> {
	let mut config = load_config()?;
	let _ = crate::theme::ensure_default_themes();
	if !config.is_recovering() && config.default_database.is_none() {
		let default_path = crate::util::default_new_database_path();
		if default_path.is_file() {
			config.default_database = Some(default_path);
			let _ = crate::config::save_config(&config);
		}
	}
	let theme = load_theme(config.theme.as_deref()).unwrap_or_default();
	let mut app = App {
		screen: Screen::Login,
		login_settings: false,
		db_version: None,
		password,
		changing_keyfile: false,
		keyfile_change_step: KeyfileChangeStep::Current,
		keyfile_path_buffer: String::new(),
		totp_cache: None,
		query: Zeroizing::new(String::with_capacity(crate::input::SECRET_CAP)),
		search_notes: false,
		max_len: 0,
		theme,
		config,
		available_themes: Vec::new(),
		settings_state: ListState::default(),
		show_field_cursor: 0,
		choosing_theme: false,
		theme_state: ListState::default(),
		changing_password: false,
		password_change_step: PasswordChangeStep::Current,
		current_password_buffer: Zeroizing::new(String::with_capacity(SECRET_CAP)),
		new_password_buffer: Zeroizing::new(String::with_capacity(SECRET_CAP)),
		new_password_confirm: Zeroizing::new(String::with_capacity(SECRET_CAP)),
		importing_database: false,
		import_step: ImportStep::Path,
		import_kdbx_password_buffer: Zeroizing::new(String::with_capacity(SECRET_CAP)),
		pending_import_path: None,
		exporting_database: false,
		export_step: ExportStep::Path,
		pending_export_path: None,
		login_error: None,
		last_activity: Instant::now(),
		index_state: TableState::default().with_selected(Some(0)),
		index_page_size: 1,
		confirm_index_delete: None,
		delete_to_bin: false,
		edit_state: ListState::default(),
		edit_entry: None,
		edit_original: None,
		edit_target: None,
		editing_field: false,
		field_editor: None,
		field_editor_scroll: 0,
		pending_save: None,
		pending_unlock: false,
		pending_kdf_change: None,
		pending_settings_save: None,
		confirm_delete: false,
		confirm_exit: false,
		attributes_open: false,
		attribute_state: ListState::default(),
		attribute_edit: None,
		attribute_scroll: 0,
		attribute_label_rows: Vec::new(),
		confirm_attribute_delete: false,
		show_password: false,
		entries: Vec::new(),
		filtered: Vec::new(),
		index_groups: Vec::new(),
		groups: Vec::new(),
		group_page: Default::default(),
		group: None,
		kdbx: None,
		db_key: None,
		creating_database: false,
		confirming_new_db_password: false,
		new_db_confirm: Zeroizing::new(String::with_capacity(SECRET_CAP)),
		status: None,
		should_quit: false,
		slim_mode,
		tmux_buffer: crate::tmux::TmuxBuffer::default(),
	};
	app.db_version = app.config.default_database.as_deref().and_then(crate::db::kdbx_version);
	if app.config.is_recovering() {
		app.password.zeroize();
		crate::input::command::open_settings(&mut app);
		app.login_settings = true;
		app.status = app.config.recovery_message();
		return Ok(app);
	}
	if !app.password.is_empty() {
		if database_missing(&app) {
			create_database_with_password(&mut app);
		} else {
			request_unlock(&mut app);
		}
	}
	Ok(app)
}

pub fn draw(frame: &mut Frame, app: &mut App) -> Option<EditView> {
	frame.render_widget(Block::default().style(Style::default().bg(app.theme.background)), frame.area());
	match app.screen {
		Screen::Login => draw_login(frame, app),
		Screen::Index => draw_index(frame, app),
		Screen::Edit => return draw_edit(frame, app),
		Screen::Settings => return draw_settings(frame, app),
		Screen::Groups => crate::groups_page::draw(frame, app),
	}
	None
}

pub fn handle_key(app: &mut App, key: KeyEvent) {
	app.last_activity = Instant::now();
	match app.screen {
		Screen::Login => handle_login_input(app, key),
		Screen::Index => handle_index_input(app, key),
		Screen::Edit => handle_edit_input(app, key),
		Screen::Settings => handle_settings_input(app, key),
		Screen::Groups => crate::groups_page::handle(app, key),
	}
}

pub fn run(terminal: &mut Terminal<CrosstermBackend<io::Stdout>>, slim_mode: bool, password: Zeroizing<String>) -> io::Result<()> {
	let mut app = try_start(slim_mode, password).map_err(|error| io::Error::other(format!("{error:#}")))?;
	const TICK_RATE: Duration = Duration::from_millis(200);
	let mut last_scroll = 0usize;
	let mut last_len = 0usize;
	let mut previous_notes = TerminalNotes::default();
	let mut terminal_notes = TerminalNotes::default();
	let mut previous_area = None;
	loop {
		terminal_notes.clear();
		terminal.draw(|frame| {
			if previous_area.replace(frame.area()) != Some(frame.area()) {
				previous_notes.clear();
			}
			if app.screen == Screen::Edit {
				draw_edit_with_terminal_notes(frame, &mut app, Some(&mut terminal_notes));
			} else {
				draw(frame, &mut app);
			}
		})?;
		if app.screen != Screen::Edit {
			last_scroll = 0;
			last_len = 0;
		} else {
			let cur_len = app.field_editor.as_ref().map_or(0, |e| e.text().len());
			let changed = app.field_editor_scroll != last_scroll || cur_len != last_len;
			last_scroll = app.field_editor_scroll;
			last_len = cur_len;
			if changed {
				terminal.clear()?;
				terminal_notes.clear();
				previous_notes.clear();
				terminal.draw(|frame| {
					draw_edit_with_terminal_notes(frame, &mut app, Some(&mut terminal_notes));
				})?;
			}
		}
		if terminal_notes != previous_notes {
			if !terminal_notes.tails.is_empty() || !terminal_notes.wraps.is_empty() {
				// Erase the screen padding so the terminal can omit it from a native copy.
				let writer = terminal.backend_mut();
				queue!(writer, SavePosition)?;
				if let Some(entry) = &app.edit_entry
					&& !terminal_notes.wraps.is_empty()
				{
					queue!(writer, SetForegroundColor(app.theme.text.into_crossterm()))?;
					for (row, range) in &terminal_notes.wraps {
						queue!(writer, MoveTo(0, *row), Print(&entry.notes[range.clone()]))?;
					}
					queue!(writer, ResetColor)?;
				}
				for &(x, y) in &terminal_notes.tails {
					queue!(writer, MoveTo(x, y), Clear(ClearType::UntilNewLine))?;
				}
				queue!(writer, RestorePosition)?;
				writer.flush()?;
			}
			std::mem::swap(&mut previous_notes, &mut terminal_notes);
		}
		if app.pending_unlock {
			attempt_unlock(&mut app);
			continue;
		}
		if app.pending_settings_save.is_some() {
			crate::input::settings::process_settings_save(&mut app);
			continue;
		}
		if app.pending_kdf_change.is_some() {
			crate::input::settings::process_kdf_change(&mut app);
			continue;
		}
		if crate::groups_page::pending(&app) {
			crate::groups_page::process_pending(&mut app);
			continue;
		}
		if app.pending_save.is_some() {
			process_pending_save(&mut app);
			continue;
		}

		let has_event = event::poll(TICK_RATE)?;
		maybe_auto_exit(&mut app);
		if app.should_quit {
			break;
		}

		if has_event && let Event::Key(key) = event::read()? {
			handle_key(&mut app, key);
		}

		if app.should_quit {
			break;
		}
	}

	Ok(())
}

#[cfg(test)]
mod startup_tests {
	use super::*;

	#[test]
	fn malformed_toml_never_gets_replaced_even_when_default_vault_exists() {
		let path = crate::util::expand_tilde("~/.config/kptui/config.toml");
		std::fs::create_dir_all(path.parent().unwrap()).unwrap();
		let vault = crate::util::default_new_database_path();
		std::fs::create_dir_all(vault.parent().unwrap()).unwrap();
		std::fs::write(&vault, b"existing vault sentinel").unwrap();
		let text = "database = [\n";
		std::fs::write(&path, text).unwrap();
		assert!(try_start(false, Zeroizing::new(String::new())).is_err());
		assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
		assert_eq!(std::fs::read(&vault).unwrap(), b"existing vault sentinel");
	}

	#[test]
	fn invalid_values_open_configuration_and_esc_does_not_unlock() {
		let path = crate::util::expand_tilde("~/.config/kptui/config.toml");
		std::fs::create_dir_all(path.parent().unwrap()).unwrap();
		let text = "auto_exit = -1\ndatabase = \"/keep/vault.kdbx\"\n";
		std::fs::write(&path, text).unwrap();
		let mut app = try_start(false, Zeroizing::new("unused password".to_string())).unwrap();
		assert!(app.screen == Screen::Settings && app.login_settings);
		assert!(app.password.is_empty());
		assert!(app.config.field_invalid("auto_exit"));
		assert!(crate::config::save_config(&app.config).is_err());
		handle_key(&mut app, crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Esc));
		assert!(app.should_quit);
		assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
	}
}
