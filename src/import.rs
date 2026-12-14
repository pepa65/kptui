use std::collections::HashSet;
use std::fs;
use std::path::Path;

use anyhow::Context;
use serde::Deserialize;
use zeroize::Zeroizing;

use crate::db::{Attribute, Entry, is_standard_field, sort_attributes, unlock_database};

pub enum ImportFormat {
	Kdbx,
	Csv,
	Json,
}

pub fn detect_format(path: &Path) -> anyhow::Result<ImportFormat> {
	let ext = path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase());

	match ext.as_deref() {
		Some("kdbx") => Ok(ImportFormat::Kdbx),
		Some("csv") => Ok(ImportFormat::Csv),
		Some("json") => Ok(ImportFormat::Json),
		_ => anyhow::bail!("unrecognized file extension, expected .kdbx, .csv, or .json"),
	}
}

pub fn import_kdbx(path: &Path, password: &Zeroizing<String>) -> anyhow::Result<Vec<Entry>> {
	let (_, _, entries) = unlock_database(path, password, None)?;
	Ok(entries)
}

pub fn import_csv(path: &Path) -> anyhow::Result<Vec<Entry>> {
	let mut reader = csv::ReaderBuilder::new().flexible(true).from_path(path).with_context(|| format!("couldn't open {}", path.display()))?;

	let headers = reader.headers()?.clone();

	let find_col = |names: &[&str]| -> Option<usize> {
		headers.iter().position(|h| {
			let h = h.trim().to_ascii_lowercase();
			names.contains(&h.as_str())
		})
	};

	let name_col = find_col(&["name", "title"]);
	let user_col = find_col(&["username", "user", "login", "login_username", "email"]);
	let password_col = find_col(&["password", "login_password"]);
	let url_col = find_col(&["url", "uri", "website", "login_uri"]);
	let totp_col = find_col(&["totp", "otp", "otpauth", "login_totp"]);
	let attributes_col = find_col(&["attributes"]);
	let notes_col = find_col(&["notes", "note", "comments", "extra", "login_notes"]);

	let get = |record: &csv::StringRecord, idx: Option<usize>| -> String { idx.and_then(|i| record.get(i)).unwrap_or("").trim().to_string() };

	let mut entries = Vec::new();

	for record in reader.records() {
		let record = record.context("couldn't read a row")?;

		let mut attributes = match attributes_col.and_then(|index| record.get(index)).filter(|value| !value.trim().is_empty()) {
			Some(value) => serde_json::from_str(value).context("couldn't parse CSV attributes")?,
			None => Vec::new(),
		};
		validate_attributes(&mut attributes)?;

		let entry = Entry {
			id: None,
			group: None,
			name: get(&record, name_col),
			user: get(&record, user_col),
			password: get(&record, password_col),
			url: get(&record, url_col),
			totp: get(&record, totp_col),
			notes: get(&record, notes_col),
			attributes,
			date_last_modify: String::new(),
		};

		if entry.name.is_empty() && entry.user.is_empty() && entry.password.is_empty() && entry.attributes.is_empty() {
			continue;
		}

		entries.push(entry);
	}

	if name_col.is_none() && user_col.is_none() && password_col.is_none() && attributes_col.is_none() {
		anyhow::bail!("couldn't find name/username/password columns in the CSV header");
	}

	Ok(entries)
}

pub fn import_json(path: &Path) -> anyhow::Result<Vec<Entry>> {
	let text = Zeroizing::new(fs::read_to_string(path).with_context(|| format!("couldn't read {}", path.display()))?);

	// Bitwarden-style export: { "items": [ { "name", "login": { ... } }, ... ] }
	if let Ok(export) = serde_json::from_str::<BitwardenExport>(&text)
		&& !export.items.is_empty()
	{
		return import_json_entries(export.items.into_iter().map(Entry::from));
	}

	// Fall back to a flat array of entries.
	let flat: Vec<FlatEntry> = serde_json::from_str(&text).context("couldn't parse JSON: expected a Bitwarden-style export or a flat array of entries")?;

	import_json_entries(flat.into_iter().map(Entry::from))
}

fn import_json_entries(entries: impl Iterator<Item = Entry>) -> anyhow::Result<Vec<Entry>> {
	entries
		.map(|mut entry| {
			validate_attributes(&mut entry.attributes)?;
			Ok(entry)
		})
		.collect()
}

fn validate_attributes(attributes: &mut [Attribute]) -> anyhow::Result<()> {
	let mut seen = HashSet::with_capacity(attributes.len());
	for attribute in attributes.iter() {
		let name = attribute.name.as_str();
		anyhow::ensure!(!name.trim().is_empty() && !name.chars().any(char::is_control), "invalid attribute name");
		anyhow::ensure!(!is_standard_field(name), "attribute name conflicts with a standard entry field");
		anyhow::ensure!(seen.insert(name), "duplicate attribute name");
	}
	sort_attributes(attributes);
	Ok(())
}

#[derive(Deserialize)]
struct BitwardenExport {
	#[serde(default)]
	items: Vec<BitwardenItem>,
}

#[derive(Deserialize)]
struct BitwardenItem {
	#[serde(default)]
	name: String,
	#[serde(default)]
	notes: Option<String>,
	#[serde(default)]
	login: Option<BitwardenLogin>,
	#[serde(default)]
	fields: Vec<BitwardenField>,
}

#[derive(Deserialize)]
struct BitwardenField {
	name: Option<String>,
	value: Option<String>,
	#[serde(rename = "type")]
	kind: u8,
}

#[derive(Deserialize, Default)]
struct BitwardenLogin {
	#[serde(default)]
	username: Option<String>,
	#[serde(default)]
	password: Option<String>,
	#[serde(default)]
	totp: Option<String>,
	#[serde(default)]
	uris: Vec<BitwardenUri>,
}

#[derive(Deserialize)]
struct BitwardenUri {
	#[serde(default)]
	uri: Option<String>,
}

impl From<BitwardenItem> for Entry {
	fn from(item: BitwardenItem) -> Self {
		let login = item.login.unwrap_or_default();

		Entry {
			id: None,
			group: None,
			name: item.name,
			user: login.username.unwrap_or_default(),
			password: login.password.unwrap_or_default(),
			url: login.uris.into_iter().find_map(|u| u.uri).unwrap_or_default(),
			totp: login.totp.unwrap_or_default(),
			notes: item.notes.unwrap_or_default(),
			attributes: item
				.fields
				.into_iter()
				.filter_map(|field| {
					// Bitwarden types 0–2 are text, hidden and boolean. Linked fields refer to other fields.
					(field.kind <= 2).then_some(())?;
					Some(Attribute { name: field.name?, value: field.value.unwrap_or_default(), protected: field.kind == 1 })
				})
				.collect(),
			date_last_modify: String::new(),
		}
	}
}

#[derive(Deserialize)]
struct FlatEntry {
	#[serde(alias = "title", default)]
	name: String,
	#[serde(alias = "user", alias = "login", alias = "email", default)]
	username: String,
	#[serde(default)]
	password: String,
	#[serde(alias = "uri", alias = "website", default)]
	url: String,
	#[serde(alias = "otp", default)]
	totp: String,
	#[serde(alias = "note", alias = "comments", alias = "extra", default)]
	notes: String,
	#[serde(default)]
	attributes: Vec<Attribute>,
}

impl From<FlatEntry> for Entry {
	fn from(f: FlatEntry) -> Self {
		Entry {
			id: None,
			group: None,
			name: f.name,
			user: f.username,
			password: f.password,
			url: f.url,
			totp: f.totp,
			notes: f.notes,
			attributes: f.attributes,
			date_last_modify: String::new(),
		}
	}
}
