use std::ffi::OsString;
use std::fmt::Write;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Context;
use keepass::config::DatabaseVersion;
use keepass::db::{EntryId, EntryMut, EntryRef, GroupId, Times, fields};
use keepass::{Database, DatabaseKey};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

pub fn kdbx_version(path: &Path) -> Option<String> {
	let mut header = [0u8; 12];
	File::open(path).ok()?.read_exact(&mut header).ok()?;
	if header[0..4] != [0x03, 0xD9, 0xA2, 0x9A] {
		return None;
	}

	match header[4..8] {
		[0x67, 0xFB, 0x4B, 0xB5] => {
			let minor = u16::from_le_bytes([header[8], header[9]]);
			let major = u16::from_le_bytes([header[10], header[11]]);
			Some(format!("KDBX{major}.{minor}"))
		}
		[0x65, 0xFB, 0x4B, 0xB5] => Some("KDB".to_string()), // KeePass 1.x
		_ => None,
	}
}

fn resolve_totp(e: &EntryRef) -> String {
	if let Some(otp) = e.get_raw_otp_value()
		&& !otp.trim().is_empty()
	{
		return otp.to_string();
	}

	let Some(seed) = e.get("TOTP Seed") else {
		return String::new();
	};
	let seed = seed.trim();
	if seed.is_empty() {
		return String::new();
	}

	let (period, digits) = e
		.get("TOTP Settings")
		.and_then(|settings| settings.split_once(';'))
		.and_then(|(p, d)| Some((p.trim().parse::<u32>().ok()?, d.trim().parse::<u32>().ok()?)))
		.unwrap_or((30, 6));

	let label = e.get_title().unwrap_or("");
	let user = e.get_username().unwrap_or("");
	let encoded_label = urlencoding_encode(&format!("{label}:{user}"));
	let encoded_issuer = urlencoding_encode(label);

	format!("otpauth://totp/{encoded_label}?secret={seed}&period={period}&digits={digits}&issuer={encoded_issuer}")
}

pub struct TotpCode {
	pub code: Zeroizing<String>,
	pub next: Zeroizing<String>,
	pub valid_for: std::time::Duration,
}

pub fn current_totp_code(raw: &str) -> Option<TotpCode> {
	totp_code_at(raw, SystemTime::now().duration_since(UNIX_EPOCH).ok()?)
}

fn totp_code_at(raw: &str, now: std::time::Duration) -> Option<TotpCode> {
	if raw.trim().is_empty() {
		return None;
	}
	let totp: keepass::db::TOTP = raw.parse().ok()?;
	if totp.period == 0 {
		return None;
	}
	let current = totp.value_at(now.as_secs());
	let code = Zeroizing::new(current.code);
	let next = Zeroizing::new(totp.value_at(now.as_secs().checked_add(current.valid_for.as_secs())?).code);
	// The library reports whole seconds from the truncated Unix timestamp.
	// Subtract the fractional second so the cached code expires at the boundary.
	let valid_for = current.valid_for.saturating_sub(std::time::Duration::from_nanos(u64::from(now.subsec_nanos())));
	Some(TotpCode { code, next, valid_for })
}

pub fn totp_edit_value(raw: &str) -> String {
	let Some(query) = raw.split_once('?').map(|(_, query)| query) else {
		return raw.to_string();
	};

	let mut seed = None;
	let mut digits = 6;
	let mut period = 30;

	for part in query.split('&') {
		let Some((key, value)) = part.split_once('=') else {
			continue;
		};

		match key {
			"secret" => seed = Some(value),
			"digits" => {
				if let Ok(value) = value.parse() {
					digits = value;
				}
			}
			"period" => {
				if let Ok(value) = value.parse() {
					period = value;
				}
			}
			_ => {}
		}
	}

	let Some(seed) = seed else {
		return raw.to_string();
	};

	match (digits, period) {
		(6, 30) => seed.to_string(),
		(_, 30) => format!("{seed} {digits}"),
		_ => format!("{seed} {digits} {period}"),
	}
}

pub fn parse_totp_edit_value(input: &str) -> anyhow::Result<String> {
	let parts: Vec<&str> = input.split_whitespace().collect();
	if parts.is_empty() {
		return Ok(String::new());
	}

	if parts.len() > 3 {
		anyhow::bail!("TOTP format is: SEED [DIGITS [PERIOD]]");
	}

	let seed = Zeroizing::new(parts[0].to_ascii_uppercase());
	if seed.is_empty() {
		return Ok(String::new());
	}

	let digits = match parts.get(1) {
		Some(value) => value.parse::<u32>().context("TOTP digits must be a number")?,
		None => 6,
	};
	let period = match parts.get(2) {
		Some(value) => value.parse::<u32>().context("TOTP period must be a number")?,
		None => 30,
	};
	if !matches!(digits, 6 | 8) {
		anyhow::bail!("TOTP digits must be 6 or 8");
	}

	if period == 0 {
		anyhow::bail!("TOTP period must be greater than zero");
	}

	let mut out = String::with_capacity(64 + seed.len());
	let _ = write!(out, "otpauth://totp/?secret={}&digits={digits}&period={period}", seed.as_str());
	Ok(out)
}

fn urlencoding_encode(input: &str) -> String {
	let mut out = String::with_capacity(input.len());
	for b in input.bytes() {
		match b {
			b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
			_ => out.push_str(&format!("%{b:02X}")),
		}
	}
	out
}

/// An additional attribute of an entry: a custom string field, like the
/// "Additional attributes" in KeePassXC's Advanced section.
#[derive(Clone, Default, PartialEq, Eq, Zeroize, ZeroizeOnDrop, serde::Serialize, serde::Deserialize)]
pub struct Attribute {
	pub name: String,
	pub value: String,
	/// Stored as a protected KDBX value and masked in the Attributes view.
	#[zeroize(skip)]
	pub protected: bool,
}

/// Whether a field name is one of the standard fields, not an attribute.
pub fn is_standard_field(name: &str) -> bool {
	fields::KNOWN_FIELDS.contains(&name) || name == fields::OTP
}

/// The order attributes are shown in: by name, ignoring case.
pub fn sort_attributes(attributes: &mut [Attribute]) {
	attributes.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.name.cmp(&b.name)));
}

#[derive(Clone, Default, Zeroize, ZeroizeOnDrop)]
pub struct Entry {
	#[zeroize(skip)]
	pub id: Option<EntryId>,
	/// The group it's in (`None`: the root group).
	#[zeroize(skip)]
	pub group: Option<GroupId>,
	pub name: String,
	pub user: String,
	pub password: String,
	pub url: String,
	pub totp: String,
	pub notes: String,
	pub attributes: Vec<Attribute>,
	pub date_last_modify: String,
}

pub fn unlock_database(path: &Path, password: &Zeroizing<String>, keyfile_path: Option<&Path>) -> anyhow::Result<(Database, DatabaseKey, Vec<Entry>)> {
	let mut file = File::open(path).with_context(|| format!("couldn't open {}", path.display()))?;

	let key = build_database_key(password, keyfile_path)?;
	let db = Database::open(&mut file, key.clone()).map_err(|err| match keyfile_path {
		Some(_) => anyhow::anyhow!("unlock failed with password + keyfile: {err}"),
		None => anyhow::anyhow!("unlock failed with password: {err}"),
	})?;

	let entries = entries_of(&db);
	Ok((db, key, entries))
}

pub fn entries_of(db: &Database) -> Vec<Entry> {
	let groups = crate::groups::entry_groups(db);
	db.iter_all_entries()
		.map(|e| {
			let date_last_modify = e.times.last_modification.map(|dt| dt.strftime("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default();

			let mut attributes: Vec<_> = e
				.fields
				.iter()
				.filter(|(name, _)| !is_standard_field(name))
				.map(|(name, value)| Attribute { name: name.clone(), value: value.get().clone(), protected: value.is_protected() })
				.collect();
			sort_attributes(&mut attributes);

			Entry {
				id: Some(e.id()),
				group: groups.get(&e.id()).copied(),
				name: e.get_title().unwrap_or("(no title)").to_string(),
				user: e.get_username().unwrap_or_default().to_string(),
				password: e.get_password().unwrap_or_default().to_string(),
				url: e.get_url().unwrap_or_default().to_string(),
				totp: resolve_totp(&e),
				notes: e.get(fields::NOTES).unwrap_or_default().to_string(),
				attributes,
				date_last_modify,
			}
		})
		.collect()
}

pub fn create_database(
	path: &Path, kdf_iterations: u64, password: &Zeroizing<String>, keyfile_path: Option<&Path>, kdf_memory: u64,
) -> anyhow::Result<(Database, DatabaseKey, Vec<Entry>)> {
	anyhow::ensure!(
		kdf_memory >= crate::config::MIB && kdf_memory.is_multiple_of(crate::config::MIB),
		"KDF memory must be a positive whole number of MiB"
	);
	anyhow::ensure!(kdf_memory / 1024 <= u64::from(u32::MAX), "KDF memory is too large");
	if path.exists() {
		anyhow::bail!("a file already exists at {}", path.display());
	}

	if let Some(parent) = path.parent() {
		fs::create_dir_all(parent).with_context(|| format!("couldn't create {}", parent.display()))?;
	}
	let mut db = Database::new();
	if let keepass::config::KdfConfig::Argon2 { ref mut iterations, ref mut memory, .. } = db.config.kdf_config {
		*iterations = kdf_iterations;
		*memory = kdf_memory;
	}
	let key = build_database_key(password, keyfile_path)?;
	write_to_disk(path, &key, &mut db, DatabaseVersion::KDB4(1))?;
	Ok((db, key, Vec::new()))
}

pub fn build_database_key(password: &Zeroizing<String>, keyfile_path: Option<&Path>) -> anyhow::Result<DatabaseKey> {
	let mut key = DatabaseKey::new().with_password(password);

	if let Some(path) = keyfile_path {
		let mut keyfile = File::open(path).with_context(|| format!("couldn't open keyfile {}", path.display()))?;

		if keyfile.metadata().with_context(|| format!("couldn't inspect keyfile {}", path.display()))?.len() == 0 {
			anyhow::bail!("keyfile {} is empty", path.display());
		}

		key = key.with_keyfile(&mut keyfile).with_context(|| format!("couldn't read keyfile {}", path.display()))?;
	}

	Ok(key)
}

pub fn reconcile_kdf_iterations(path: &Path, key: &DatabaseKey, db: &mut Database, entries: &mut [Entry], configured_iterations: u64) -> anyhow::Result<bool> {
	let previous_kdf = db.config.kdf_config.clone();
	let iterations = match &mut db.config.kdf_config {
		keepass::config::KdfConfig::Argon2 { iterations, .. } | keepass::config::KdfConfig::Argon2id { iterations, .. } => iterations,
		_ => anyhow::bail!("database does not use Argon2"),
	};

	if *iterations == configured_iterations {
		return Ok(false);
	}

	*iterations = configured_iterations;
	if let Err(err) = save_database(path, key, db, entries) {
		db.config.kdf_config = previous_kdf;
		return Err(err);
	}
	Ok(true)
}

pub fn save_database(path: &Path, key: &DatabaseKey, db: &mut Database, entries: &mut [Entry]) -> anyhow::Result<()> {
	let version = match db.config.version {
		DatabaseVersion::KDB4(0 | 1) => db.config.version.clone(),
		_ => DatabaseVersion::KDB4(1),
	};
	save_database_as(path, key, db, entries, version)
}

pub fn save_database_as(path: &Path, key: &DatabaseKey, db: &mut Database, entries: &mut [Entry], version: DatabaseVersion) -> anyhow::Result<()> {
	for entry in entries.iter_mut() {
		write_entry(db, entry)?;
	}
	write_to_disk(path, key, db, version)
}

fn write_to_disk(path: &Path, key: &DatabaseKey, db: &mut Database, version: DatabaseVersion) -> anyhow::Result<()> {
	let tmp_path = sibling_tmp_path(path);
	let mut options = OpenOptions::new();
	options.write(true).create_new(true);
	#[cfg(unix)]
	{
		use std::os::unix::fs::OpenOptionsExt;
		options.mode(0o600);
	}
	let mut file = options.open(&tmp_path).with_context(|| format!("couldn't create {}", tmp_path.display()))?;
	let previous_version = std::mem::replace(&mut db.config.version, version);
	let result = (|| {
		db.save(&mut file, key).map_err(|err| anyhow::anyhow!("failed to write database: {err}"))?;
		file.sync_all().with_context(|| format!("couldn't sync {}", tmp_path.display()))?;
		fs::rename(&tmp_path, path).with_context(|| format!("couldn't replace {} with {}", path.display(), tmp_path.display()))?;
		Ok(())
	})();
	if result.is_err() {
		db.config.version = previous_version;
		let _ = fs::remove_file(&tmp_path);
	}
	result
}

fn write_entry(db: &mut Database, entry: &mut Entry) -> anyhow::Result<()> {
	match entry.id {
		Some(id) => {
			let parent = entry.group.unwrap_or_else(|| db.root().id());
			anyhow::ensure!(db.move_entry(id, parent), "Entry group no longer exists");
			let mut e = db.entry_mut(id).context("entry no longer exists in the database")?;
			apply_fields(&mut e, entry);
			entry.date_last_modify = e.times.last_modification.map(|dt| dt.strftime("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default();
		}
		None => {
			// New entries without an explicit group go to the root.
			let group = entry.group;
			let target = group.unwrap_or_else(|| db.root().id());
			let mut parent = db.group_mut(target).context("the group no longer exists in the database")?;
			let mut e = parent.add_entry();
			apply_fields(&mut e, entry);
			entry.id = Some(e.id());
			entry.group = group;
			entry.date_last_modify = e.times.last_modification.map(|dt| dt.strftime("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default();
		}
	}

	Ok(())
}

#[cfg(test)]
pub fn delete_entry(path: &Path, key: &DatabaseKey, db: &mut Database, id: EntryId) -> anyhow::Result<()> {
	db.entry_mut(id).context("entry no longer exists in the database")?.remove();

	save_database(path, key, db, &mut [])
}

fn apply_fields(e: &mut EntryMut<'_>, entry: &Entry) {
	let mut changed = e.update_unprotected(fields::TITLE, &entry.name)
		| e.update_protected(fields::USERNAME, &entry.user)
		| e.update_protected(fields::PASSWORD, &entry.password)
		| e.update_unprotected(fields::URL, &entry.url)
		| e.update_protected(fields::OTP, &entry.totp)
		| e.update_protected(fields::NOTES, &entry.notes);

	for attribute in &entry.attributes {
		changed |= if attribute.protected {
			e.update_protected(&attribute.name, &attribute.value)
		} else {
			e.update_unprotected(&attribute.name, &attribute.value)
		};
	}
	// Attributes that were deleted or renamed.
	let count = e.fields.len();
	e.fields.retain(|name, _| is_standard_field(name) || entry.attributes.iter().any(|attribute| attribute.name == *name));
	changed |= e.fields.len() != count;

	if changed {
		e.times.last_modification = Some(Times::now());
	}
}

fn sibling_tmp_path(path: &Path) -> PathBuf {
	let mut name: OsString = path.as_os_str().to_owned();
	name.push(format!(".tmp-{}-{}", process::id(), SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos()));
	PathBuf::from(name)
}

#[cfg(test)]
mod tests {
	use super::{Attribute, Entry, build_database_key, create_database, reconcile_kdf_iterations, save_database, unlock_database};
	use keepass::db::fields;
	use std::fs;
	use std::path::{Path, PathBuf};
	use std::sync::atomic::{AtomicU64, Ordering};
	use zeroize::Zeroizing;

	static NEXT_TEST_DIR: AtomicU64 = AtomicU64::new(0);

	const XML_V1_KEYFILE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<KeyFile>
    <Meta>
        <Version>1.00</Version>
    </Meta>
    <Key>
        <Data>NXyYiJMHg3ls+eBmjbAjWec9lcOToJiofbhNiFMTJMw=</Data>
    </Key>
</KeyFile>"#;

	struct TestDir(PathBuf);

	impl TestDir {
		fn new() -> Self {
			let id = NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed);
			let path = std::env::temp_dir().join(format!("kptui-test-{}-{id}", std::process::id()));
			fs::create_dir_all(&path).expect("test directory should be created");
			Self(path)
		}

		fn join(&self, path: impl AsRef<Path>) -> PathBuf {
			self.0.join(path)
		}
	}

	impl Drop for TestDir {
		fn drop(&mut self) {
			let _ = fs::remove_dir_all(&self.0);
		}
	}

	#[test]
	fn new_database_stores_256_mib_argon2_memory() {
		let dir = TestDir::new();
		let path = dir.join("memory-cost.kdbx");
		let password = Zeroizing::new("memory-test".to_string());
		create_database(&path, 1, &password, None, crate::config::DEFAULT_KDF_MEMORY).unwrap();
		let (database, _, _) = unlock_database(&path, &password, None).unwrap();
		match database.config.kdf_config {
			keepass::config::KdfConfig::Argon2 { memory, iterations, .. } => {
				assert_eq!(memory, 268_435_456);
				assert_eq!(iterations, 1);
			}
			_ => panic!("expected Argon2"),
		}
	}

	#[test]
	fn password_only_databases_still_unlock() {
		let dir = TestDir::new();
		let database_path = dir.join("password-only.kdbx");
		create_database(&database_path, 1, &Zeroizing::new("correct horse".to_string()), None, crate::config::MIB)
			.expect("password-only database should be created");
		unlock_database(&database_path, &Zeroizing::new("correct horse".to_string()), None).expect("password-only database should unlock");
	}

	#[test]
	fn unlock_database_reads_entry_notes() {
		let dir = TestDir::new();
		let database_path = dir.join("notes.kdbx");
		let (mut database, key, mut entries) =
			create_database(&database_path, 1, &Zeroizing::new("correct horse".to_string()), None, crate::config::MIB).expect("database should be created");

		{
			let mut root = database.root_mut();
			let mut entry = root.add_entry();
			entry.set_unprotected(fields::TITLE, "Entry with notes");
			entry.set_protected(fields::NOTES, "first line\nsecond line");
		}

		save_database(&database_path, &key, &mut database, &mut entries).expect("database should be saved");

		let (_, _, entries) = unlock_database(&database_path, &Zeroizing::new("correct horse".to_string()), None).expect("database should unlock");
		let entry = entries.iter().find(|entry| entry.name == "Entry with notes").expect("entry should be loaded");

		assert_eq!(entry.notes, "first line\nsecond line");
	}

	#[test]
	fn unlock_database_defaults_missing_notes_to_empty() {
		let dir = TestDir::new();
		let database_path = dir.join("no-notes.kdbx");
		let (mut database, key, mut entries) =
			create_database(&database_path, 1, &Zeroizing::new("correct horse".to_string()), None, crate::config::MIB).expect("database should be created");

		{
			let mut root = database.root_mut();
			let mut entry = root.add_entry();
			entry.set_unprotected(fields::TITLE, "Entry without notes");
		}

		save_database(&database_path, &key, &mut database, &mut entries).expect("database should be saved");

		let (_, _, entries) = unlock_database(&database_path, &Zeroizing::new("correct horse".to_string()), None).expect("database should unlock");
		let entry = entries.iter().find(|entry| entry.name == "Entry without notes").expect("entry should be loaded");

		assert!(entry.notes.is_empty());
	}

	#[test]
	fn new_entries_are_saved_in_their_group() {
		let dir = TestDir::new();
		let database_path = dir.join("groups.kdbx");
		let password = Zeroizing::new("correct horse".to_string());
		let (mut database, key, _) = create_database(&database_path, 1, &password, None, crate::config::MIB).expect("database should be created");
		let group = {
			let mut root = database.root_mut();
			let mut group = root.add_group();
			group.name = "Email".to_string();
			group.id()
		};

		let entry = |name: &str, group| {
			let mut entry = Entry::default();
			entry.name = name.to_string();
			entry.group = group;
			entry
		};
		let mut entries = vec![entry("Gmail", Some(group)), entry("Router", None)];
		save_database(&database_path, &key, &mut database, &mut entries).expect("database should be saved");

		let (_, _, entries) = unlock_database(&database_path, &password, None).expect("database should unlock");
		let group_of = |name: &str| entries.iter().find(|entry| entry.name == name).expect("entry should be loaded").group;
		assert_eq!(group_of("Gmail"), Some(group));
		assert_eq!(group_of("Router"), None);
	}

	#[test]
	fn attributes_are_read_and_saved() {
		let dir = TestDir::new();
		let database_path = dir.join("attributes.kdbx");
		let password = Zeroizing::new("correct horse".to_string());
		let (mut database, key, mut entries) = create_database(&database_path, 1, &password, None, crate::config::MIB).expect("database should be created");
		{
			let mut root = database.root_mut();
			let mut entry = root.add_entry();
			entry.set_unprotected(fields::TITLE, "GitHub");
			entry.set_protected(fields::PASSWORD, "secret");
			entry.set_protected("PIN", "1234");
			entry.set_unprotected("Account ID", "42");
			entry.set_unprotected("Old", "gone soon");
		}
		save_database(&database_path, &key, &mut database, &mut entries).expect("database should be saved");

		let (mut database, key, mut entries) = unlock_database(&database_path, &password, None).expect("database should unlock");
		let entry = &mut entries[0];
		let names: Vec<(&str, &str, bool)> = entry.attributes.iter().map(|a| (a.name.as_str(), a.value.as_str(), a.protected)).collect();
		assert_eq!(
			names,
			[("Account ID", "42", false), ("Old", "gone soon", false), ("PIN", "1234", true)],
			"standard fields aren't attributes"
		);

		// Rename "Account ID", protect it, drop "Old", change "PIN", add "Recovery codes".
		entry.attributes[0].name = "Account".to_string();
		entry.attributes[0].protected = true;
		entry.attributes.remove(1);
		entry.attributes[1].value = "5678".to_string();
		entry.attributes[1].protected = false;
		entry.attributes.push(Attribute { name: "Recovery codes".to_string(), value: "a-b\nc-d".to_string(), protected: true });
		save_database(&database_path, &key, &mut database, &mut entries).expect("database should be saved");

		let (database, _, entries) = unlock_database(&database_path, &password, None).expect("database should unlock");
		let names: Vec<(&str, &str, bool)> = entries[0].attributes.iter().map(|a| (a.name.as_str(), a.value.as_str(), a.protected)).collect();
		assert_eq!(names, [("Account", "42", true), ("PIN", "5678", false), ("Recovery codes", "a-b\nc-d", true)]);
		let fields = &database.iter_all_entries().next().expect("entry should exist").fields;
		assert_eq!(fields.len(), 6 + 3, "the standard fields, and the three attributes");
		assert_eq!(entries[0].password, "secret");

		let destination = dir.join("imported.kdbx");
		let (mut database, key, _) = create_database(&destination, 1, &password, None, crate::config::MIB).unwrap();
		let mut imported = crate::import::import_kdbx(&database_path, &password).unwrap();
		imported[0].id = None;
		save_database(&destination, &key, &mut database, &mut imported).unwrap();
		let (_, _, imported) = unlock_database(&destination, &password, None).unwrap();
		assert!(imported[0].attributes == entries[0].attributes);

		let csv = dir.join("attributes.csv");
		let json = dir.join("attributes.json");
		crate::export::export_csv(&csv, &entries).unwrap();
		crate::export::export_json(&json, &entries).unwrap();
		assert!(crate::import::import_csv(&csv).unwrap()[0].attributes == entries[0].attributes);
		assert!(crate::import::import_json(&json).unwrap()[0].attributes == entries[0].attributes);
	}

	#[test]
	fn password_and_keyfile_databases_require_both_factors() {
		let dir = TestDir::new();
		let database_path = dir.join("composite.kdbx");
		let keyfile_path = dir.join("database.keyx");
		fs::write(&keyfile_path, XML_V1_KEYFILE).expect("XML v1 keyfile should be written");

		create_database(&database_path, 1, &Zeroizing::new("correct horse".to_string()), Some(&keyfile_path), crate::config::MIB)
			.expect("composite-key database should be created");
		unlock_database(&database_path, &Zeroizing::new("correct horse".to_string()), Some(&keyfile_path))
			.expect("database should unlock with password and keyfile");

		assert!(unlock_database(&database_path, &Zeroizing::new("correct horse".to_string()), None).is_err());
		assert!(unlock_database(&database_path, &Zeroizing::new("wrong password".to_string()), Some(&keyfile_path)).is_err());
	}

	#[test]
	fn password_change_keeps_keyfile_requirement() {
		let dir = TestDir::new();
		let database_path = dir.join("composite.kdbx");
		let keyfile_path = dir.join("database.keyx");
		fs::write(&keyfile_path, [42_u8; 32]).expect("keyfile should be written");

		let (mut database, _, mut entries) =
			create_database(&database_path, 1, &Zeroizing::new("old password".to_string()), Some(&keyfile_path), crate::config::MIB)
				.expect("composite-key database should be created");
		let new_key = build_database_key(&Zeroizing::new("new password".to_string()), Some(&keyfile_path)).expect("new composite key should be built");

		save_database(&database_path, &new_key, &mut database, &mut entries).expect("database should be re-encrypted");

		unlock_database(&database_path, &Zeroizing::new("new password".to_string()), Some(&keyfile_path)).expect("new password and keyfile should unlock");
		assert!(unlock_database(&database_path, &Zeroizing::new("new password".to_string()), None).is_err());
		assert!(unlock_database(&database_path, &Zeroizing::new("old password".to_string()), Some(&keyfile_path)).is_err());
	}

	#[test]
	fn missing_and_empty_keyfiles_have_clear_errors() {
		let dir = TestDir::new();
		let database_path = dir.join("placeholder.kdbx");
		let missing_keyfile = dir.join("missing.keyx");
		let empty_keyfile = dir.join("empty.keyx");
		fs::write(&database_path, []).expect("placeholder database should be written");
		fs::write(&empty_keyfile, []).expect("empty keyfile should be written");

		let missing_error = unlock_database(&database_path, &Zeroizing::new("secret".to_string()), Some(&missing_keyfile))
			.err()
			.expect("missing keyfile should fail")
			.to_string();
		assert!(missing_error.contains("couldn't open keyfile"));
		assert!(missing_error.contains(&missing_keyfile.display().to_string()));

		let empty_error = unlock_database(&database_path, &Zeroizing::new("secret".to_string()), Some(&empty_keyfile))
			.err()
			.expect("empty keyfile should fail")
			.to_string();
		assert!(empty_error.contains("keyfile"));
		assert!(empty_error.contains("is empty"));
	}

	#[test]
	fn wrong_keyfile_error_preserves_the_root_cause() {
		let dir = TestDir::new();
		let database_path = dir.join("composite.kdbx");
		let correct_keyfile = dir.join("correct.keyx");
		let wrong_keyfile = dir.join("wrong.keyx");
		fs::write(&correct_keyfile, [7_u8; 32]).expect("correct keyfile should be written");
		fs::write(&wrong_keyfile, [9_u8; 32]).expect("wrong keyfile should be written");

		create_database(&database_path, 1, &Zeroizing::new("secret".to_string()), Some(&correct_keyfile), crate::config::MIB)
			.expect("composite-key database should be created");

		let error = unlock_database(&database_path, &Zeroizing::new("secret".to_string()), Some(&wrong_keyfile))
			.err()
			.expect("wrong keyfile should fail")
			.to_string();
		assert!(error.contains("password + keyfile"));
		assert!(error.contains("Incorrect key"));
	}

	#[test]
	fn changing_kdf_iterations_persists_across_multiple_changes() {
		let dir = TestDir::new();
		let database_path = dir.join("kdf-iterations.kdbx");
		let password = Zeroizing::new("correct horse".to_string());

		let (_database, key, mut entries) = create_database(&database_path, 1, &password, None, crate::config::MIB).expect("database should be created");

		for expected_iterations in [2, 3] {
			let (mut database, _, _) = unlock_database(&database_path, &password, None).expect("database should unlock");

			reconcile_kdf_iterations(&database_path, &key, &mut database, &mut entries, expected_iterations).expect("KDF iterations should be reconciled");

			let (reopened, _, _) = unlock_database(&database_path, &password, None).expect("database should unlock after KDF change");

			match reopened.config.kdf_config {
				keepass::config::KdfConfig::Argon2 { iterations, .. } => {
					assert_eq!(iterations, expected_iterations, "saved database should contain the configured KDF iteration count");
				}
				_ => panic!("expected Argon2 KDF after reopening"),
			}
		}
	}

	#[test]
	fn reconcile_kdf_iterations_updates_database_to_configured_value() {
		let dir = TestDir::new();
		let database_path = dir.join("kdf-reconcile.kdbx");
		let password = Zeroizing::new("correct horse".to_string());

		let (mut db, key, mut entries) = create_database(&database_path, 1, &password, None, crate::config::MIB).expect("database should be created");

		let changed = super::reconcile_kdf_iterations(&database_path, &key, &mut db, &mut entries, 3).expect("KDF iterations should be reconciled");

		assert!(changed);

		let (reopened, _, _) = unlock_database(&database_path, &password, None).expect("database should unlock after reconciliation");

		match reopened.config.kdf_config {
			keepass::config::KdfConfig::Argon2 { iterations, .. } => {
				assert_eq!(iterations, 3);
			}
			_ => panic!("expected Argon2 KDF"),
		}
	}

	#[test]
	fn ordinary_saves_and_deletion_preserve_kdbx4_version() {
		for minor in [0, 1] {
			let dir = TestDir::new();
			let path = dir.join("format.kdbx");
			let password = Zeroizing::new("format-test".to_string());
			let (mut db, key, mut entries) = create_database(&path, 1, &password, None, crate::config::MIB).unwrap();
			super::save_database_as(&path, &key, &mut db, &mut entries, keepass::config::DatabaseVersion::KDB4(minor)).unwrap();
			let mut entry = super::Entry::default();
			entry.name = "New entry".to_string();
			entries.push(entry);
			save_database(&path, &key, &mut db, &mut entries).unwrap();
			let (reopened, _, saved) = unlock_database(&path, &password, None).unwrap();
			assert_eq!(reopened.config.version, keepass::config::DatabaseVersion::KDB4(minor));
			assert_eq!(saved.len(), 1);
			super::delete_entry(&path, &key, &mut db, entries[0].id.unwrap()).unwrap();
			let (reopened, _, saved) = unlock_database(&path, &password, None).unwrap();
			assert_eq!(reopened.config.version, keepass::config::DatabaseVersion::KDB4(minor));
			assert!(saved.is_empty());
		}
	}
}

#[cfg(test)]
mod totp_display_tests {
	use super::*;
	use std::time::Duration;

	const OTP: &str = "otpauth://totp/test?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&digits=8&period=30";

	#[test]
	fn current_and_next_codes_roll_over_at_the_period_boundary() {
		let before = totp_code_at(OTP, Duration::from_millis(59_500)).unwrap();
		assert_eq!(before.code.as_str(), "94287082");
		assert_eq!(before.next.as_str(), "37359152");
		assert_eq!(before.valid_for, Duration::from_millis(500));
		assert_eq!(before.valid_for.as_secs(), 0);
		let after = totp_code_at(OTP, Duration::from_secs(60)).unwrap();
		assert_eq!(after.code.as_str(), before.next.as_str());
		assert_eq!(after.valid_for, Duration::from_secs(30));
	}

	#[test]
	fn next_code_uses_the_configured_period() {
		let otp = OTP.replace("period=30", "period=7");
		let before = totp_code_at(&otp, Duration::from_millis(13_750)).unwrap();
		let after = totp_code_at(&otp, Duration::from_secs(14)).unwrap();
		assert_eq!(before.valid_for, Duration::from_millis(250));
		assert_eq!(before.next.as_str(), after.code.as_str());
	}
}
