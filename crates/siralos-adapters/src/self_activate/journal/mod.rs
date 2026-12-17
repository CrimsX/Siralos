//! The bounded installation journal for launcher-owned installations.
//!
//! A launcher-owned installation keeps its state under
//! `<state>/self/installations/<key>/`: content-addressed images in `images/`
//! and one `journal.json`. The journal names the current image and the one
//! rollback image by digest, byte length, version, and build run id; it never
//! stores a path. The document is at most [MAX_JOURNAL_BYTES] bytes, schema 1,
//! kind `self-installation-journal`, and is decoded strictly: unknown fields,
//! duplicate members (including duplicate `current` or `rollback` slots), bad
//! digests, a mismatched installation key, a bad version or run id, and
//! oversized documents are all refused rather than interpreted.
//!
//! The key is the SHA-256 of the canonical entry path: the parent directory is
//! canonicalized and the entry file name is kept, matching the legacy
//! installation record key.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::de::{self, Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::json;
use siralos_core::identity::Sha256;
use siralos_core::version::Version;

use super::record::{is_safe_run_id, is_sha256_hex};
/// Maximum byte length of one launcher-managed image.
///
/// Build candidates stay bounded by the self-build artifact bound; an
/// installed current or rollback executable (for example a debug build being
/// migrated) may be larger, so launcher-managed images allow up to 1 GiB.
pub(crate) const MAX_IMAGE_BYTES: usize = 1024 * 1024 * 1024;

/// Maximum total serialized size of the installation journal.
pub(crate) const MAX_JOURNAL_BYTES: usize = 4096;
/// The state directory name beneath the trusted state directory.
const SELF_STATE_DIR: &str = "self";
/// The installation root directory name.
const INSTALLATIONS_DIR: &str = "installations";
/// The content-addressed image directory name.
const IMAGES_DIR: &str = "images";
/// The journal file name.
const JOURNAL_FILE: &str = "journal.json";
/// Schema version of the journal document.
const JOURNAL_SCHEMA: u64 = 1;
/// Document kind of the journal.
const JOURNAL_KIND: &str = "self-installation-journal";

/// The installation root under the trusted state directory.
pub(crate) fn installation_root(state_dir: &Path, key: &str) -> PathBuf {
    state_dir.join(SELF_STATE_DIR).join(INSTALLATIONS_DIR).join(key)
}

/// The journal path for one installation key.
pub(crate) fn journal_path(state_dir: &Path, key: &str) -> PathBuf {
    installation_root(state_dir, key).join(JOURNAL_FILE)
}

/// The content-addressed image directory for one installation key.
pub(crate) fn images_dir(state_dir: &Path, key: &str) -> PathBuf {
    installation_root(state_dir, key).join(IMAGES_DIR)
}

/// The file name of one content-addressed image.
pub(crate) fn image_file_name(digest: &str) -> String {
    format!("{digest}{}", std::env::consts::EXE_SUFFIX)
}

/// The content-addressed image path for one digest.
pub(crate) fn image_path(
    state_dir: &Path,
    key: &str,
    digest: &str,
) -> PathBuf {
    images_dir(state_dir, key).join(image_file_name(digest))
}

/// The SHA-256 key of one canonical entry path.
///
/// The parent directory is canonicalized without following the entry, the
/// entry file name is kept, and the platform path bytes are hashed. Two
/// entries with the same file name in different directories get different
/// keys, and the same entry gets the same key whether its file is present or
/// temporarily absent.
#[must_use]
pub fn entry_key(entry: &Path) -> Option<String> {
    let parent = entry.parent()?;
    let name = entry.file_name()?;
    let canonical_parent = std::fs::canonicalize(parent).ok()?;
    let full = canonical_parent.join(name);
    let mut hasher = Sha256::new();
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        for unit in full.as_os_str().encode_wide() {
            hasher.update(&unit.to_le_bytes());
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        hasher.update(full.as_os_str().as_bytes());
    }
    #[cfg(not(any(windows, unix)))]
    {
        hasher.update(full.as_os_str().to_string_lossy().as_bytes());
    }
    Some(hasher.finish())
}

/// One image slot named by the journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct JournalSlot {
    /// The lowercase hexadecimal SHA-256 of the image bytes.
    pub(crate) digest: String,
    /// The exact image byte length.
    pub(crate) bytes: u64,
    /// The strict three-part version the image reported.
    pub(crate) version: String,
    /// The build run that produced the image.
    pub(crate) run_id: String,
}

/// One validated installation journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Journal {
    /// The SHA-256 key of the canonical installation entry.
    pub(crate) installation_key: String,
    /// The monotonic write generation; every write increments it by one.
    pub(crate) generation: u64,
    /// The image ordinary launches select first.
    pub(crate) current: JournalSlot,
    /// The image selected when the current image fails validation.
    pub(crate) rollback: Option<JournalSlot>,
}

impl JournalSlot {
    fn is_valid(&self) -> bool {
        is_sha256_hex(&self.digest)
            && self.bytes > 0
            && self.bytes <= MAX_IMAGE_BYTES as u64
            && Version::parse(&self.version).is_ok()
            && is_safe_run_id(&self.run_id)
    }

    fn to_json(&self) -> serde_json::Value {
        json!({
            "digest": self.digest,
            "bytes": self.bytes,
            "version": self.version,
            "run_id": self.run_id,
        })
    }
}

impl Journal {
    /// Serialize the journal compactly, returning None when it is invalid or
    /// exceeds [MAX_JOURNAL_BYTES].
    pub(crate) fn encode(&self) -> Option<Vec<u8>> {
        if !is_sha256_hex(&self.installation_key)
            || self.generation == 0
            || !self.current.is_valid()
            || self.rollback.as_ref().is_some_and(|slot| !slot.is_valid())
        {
            return None;
        }
        let rollback = match &self.rollback {
            Some(slot) => slot.to_json(),
            None => serde_json::Value::Null,
        };
        let value = json!({
            "schema": JOURNAL_SCHEMA,
            "kind": JOURNAL_KIND,
            "installation_key": self.installation_key,
            "generation": self.generation,
            "current": self.current.to_json(),
            "rollback": rollback,
        });
        let bytes = serde_json::to_vec(&value).ok()?;
        (bytes.len() <= MAX_JOURNAL_BYTES).then_some(bytes)
    }

    /// Parse and validate one journal from its bounded bytes for one key.
    ///
    /// The key must match the recorded installation key; a journal for
    /// another installation (or a missing expected key) is refused.
    pub(crate) fn decode(bytes: &[u8], expected_key: &str) -> Option<Self> {
        if bytes.len() > MAX_JOURNAL_BYTES {
            return None;
        }
        let raw: RawJournal = serde_json::from_slice(bytes).ok()?;
        if raw.schema != JOURNAL_SCHEMA
            || raw.kind != JOURNAL_KIND
            || raw.installation_key != expected_key
            || !is_sha256_hex(&raw.installation_key)
            || raw.generation == 0
        {
            return None;
        }
        let current = raw.current.into_slot()?;
        let rollback = match raw.rollback {
            Some(slot) => Some(slot.into_slot()?),
            None => None,
        };
        Some(Self {
            installation_key: raw.installation_key,
            generation: raw.generation,
            current,
            rollback,
        })
    }
}

impl RawSlot {
    fn into_slot(self) -> Option<JournalSlot> {
        let slot = JournalSlot {
            digest: self.digest,
            bytes: self.bytes,
            version: self.version,
            run_id: self.run_id,
        };
        slot.is_valid().then_some(slot)
    }
}

struct RawJournal {
    schema: u64,
    kind: String,
    installation_key: String,
    generation: u64,
    current: RawSlot,
    rollback: Option<RawSlot>,
}

struct RawSlot {
    digest: String,
    bytes: u64,
    version: String,
    run_id: String,
}

const JOURNAL_FIELDS: [&str; 6] = [
    "schema",
    "kind",
    "installation_key",
    "generation",
    "current",
    "rollback",
];
const SLOT_FIELDS: [&str; 4] = ["digest", "bytes", "version", "run_id"];

impl<'de> Deserialize<'de> for RawJournal {
    fn deserialize<D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Self, D::Error> {
        struct JournalVisitor;

        impl<'de> Visitor<'de> for JournalVisitor {
            type Value = RawJournal;

            fn expecting(
                &self,
                formatter: &mut fmt::Formatter<'_>,
            ) -> fmt::Result {
                formatter.write_str("an installation journal object")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut schema: Option<u64> = None;
                let mut kind: Option<String> = None;
                let mut key: Option<String> = None;
                let mut generation: Option<u64> = None;
                let mut current: Option<RawSlot> = None;
                let mut rollback: Option<Option<RawSlot>> = None;
                while let Some(field) = map.next_key::<String>()? {
                    match field.as_str() {
                        "schema" => {
                            if schema.is_some() {
                                return Err(de::Error::duplicate_field(
                                    "schema",
                                ));
                            }
                            schema = Some(map.next_value()?);
                        }
                        "kind" => {
                            if kind.is_some() {
                                return Err(de::Error::duplicate_field(
                                    "kind",
                                ));
                            }
                            kind = Some(map.next_value()?);
                        }
                        "installation_key" => {
                            if key.is_some() {
                                return Err(de::Error::duplicate_field(
                                    "installation_key",
                                ));
                            }
                            key = Some(map.next_value()?);
                        }
                        "generation" => {
                            if generation.is_some() {
                                return Err(de::Error::duplicate_field(
                                    "generation",
                                ));
                            }
                            generation = Some(map.next_value()?);
                        }
                        "current" => {
                            if current.is_some() {
                                return Err(de::Error::duplicate_field(
                                    "current",
                                ));
                            }
                            current = Some(map.next_value::<RawSlot>()?);
                        }
                        "rollback" => {
                            if rollback.is_some() {
                                return Err(de::Error::duplicate_field(
                                    "rollback",
                                ));
                            }
                            rollback =
                                Some(map.next_value::<Option<RawSlot>>()?);
                        }
                        _ => {
                            return Err(de::Error::unknown_field(
                                &field,
                                &JOURNAL_FIELDS,
                            ));
                        }
                    }
                }
                Ok(RawJournal {
                    schema: schema
                        .ok_or_else(|| de::Error::missing_field("schema"))?,
                    kind: kind
                        .ok_or_else(|| de::Error::missing_field("kind"))?,
                    installation_key: key.ok_or_else(|| {
                        de::Error::missing_field("installation_key")
                    })?,
                    generation: generation.ok_or_else(|| {
                        de::Error::missing_field("generation")
                    })?,
                    current: current
                        .ok_or_else(|| de::Error::missing_field("current"))?,
                    rollback: rollback
                        .ok_or_else(|| de::Error::missing_field("rollback"))?,
                })
            }
        }

        deserializer.deserialize_map(JournalVisitor)
    }
}

impl<'de> Deserialize<'de> for RawSlot {
    fn deserialize<D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Self, D::Error> {
        struct SlotVisitor;

        impl<'de> Visitor<'de> for SlotVisitor {
            type Value = RawSlot;

            fn expecting(
                &self,
                formatter: &mut fmt::Formatter<'_>,
            ) -> fmt::Result {
                formatter.write_str("an image slot object")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut digest: Option<String> = None;
                let mut bytes: Option<u64> = None;
                let mut version: Option<String> = None;
                let mut run_id: Option<String> = None;
                while let Some(field) = map.next_key::<String>()? {
                    match field.as_str() {
                        "digest" => {
                            if digest.is_some() {
                                return Err(de::Error::duplicate_field(
                                    "digest",
                                ));
                            }
                            digest = Some(map.next_value()?);
                        }
                        "bytes" => {
                            if bytes.is_some() {
                                return Err(de::Error::duplicate_field(
                                    "bytes",
                                ));
                            }
                            bytes = Some(map.next_value()?);
                        }
                        "version" => {
                            if version.is_some() {
                                return Err(de::Error::duplicate_field(
                                    "version",
                                ));
                            }
                            version = Some(map.next_value()?);
                        }
                        "run_id" => {
                            if run_id.is_some() {
                                return Err(de::Error::duplicate_field(
                                    "run_id",
                                ));
                            }
                            run_id = Some(map.next_value()?);
                        }
                        _ => {
                            return Err(de::Error::unknown_field(
                                &field,
                                &SLOT_FIELDS,
                            ));
                        }
                    }
                }
                Ok(RawSlot {
                    digest: digest
                        .ok_or_else(|| de::Error::missing_field("digest"))?,
                    bytes: bytes
                        .ok_or_else(|| de::Error::missing_field("bytes"))?,
                    version: version
                        .ok_or_else(|| de::Error::missing_field("version"))?,
                    run_id: run_id
                        .ok_or_else(|| de::Error::missing_field("run_id"))?,
                })
            }
        }

        deserializer.deserialize_map(SlotVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::{Journal, JournalSlot, MAX_JOURNAL_BYTES};
    use serde_json::{Value, json};

    const KEY: &str =
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const DIGEST: &str =
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const ROLLBACK: &str =
        "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

    fn slot(digest: &str) -> JournalSlot {
        JournalSlot {
            digest: digest.to_owned(),
            bytes: 123,
            version: "0.1.0".to_owned(),
            run_id: "run-1".to_owned(),
        }
    }

    fn journal() -> Journal {
        Journal {
            installation_key: KEY.to_owned(),
            generation: 2,
            current: slot(DIGEST),
            rollback: Some(slot(ROLLBACK)),
        }
    }

    fn encoded() -> Vec<u8> {
        journal().encode().expect("encodable")
    }

    #[test]
    fn journal_round_trips_and_has_no_path_fields() {
        let original = journal();
        let bytes = encoded();
        assert!(bytes.len() <= MAX_JOURNAL_BYTES);
        assert_eq!(Journal::decode(&bytes, KEY), Some(original.clone()));
        let value: Value = serde_json::from_slice(&bytes).expect("json");
        let object = value.as_object().expect("object");
        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec![
                "current",
                "generation",
                "installation_key",
                "kind",
                "rollback",
                "schema",
            ]
        );
        for name in ["current", "rollback"] {
            let slot = object[name].as_object().expect("slot");
            let mut fields: Vec<&str> =
                slot.keys().map(String::as_str).collect();
            fields.sort_unstable();
            assert_eq!(fields, vec!["bytes", "digest", "run_id", "version"]);
        }
        let text = String::from_utf8(bytes).expect("utf8");
        for forbidden in ["path", "file", "image", "entry"] {
            assert!(
                !text.contains(forbidden),
                "encoded journal names {forbidden}"
            );
        }
        let mut null_rollback = original;
        null_rollback.rollback = None;
        let bytes = null_rollback.encode().expect("encodable");
        assert_eq!(Journal::decode(&bytes, KEY), Some(null_rollback.clone()));
        assert_eq!(Journal::decode(&bytes, ROLLBACK), None);
    }

    #[test]
    fn journal_rejects_unknown_fields_and_duplicate_members() {
        let mut value: Value =
            serde_json::from_slice(&encoded()).expect("json");
        value
            .as_object_mut()
            .expect("object")
            .insert("path".to_owned(), json!("C:/secret"));
        let bytes = serde_json::to_vec(&value).expect("json");
        assert_eq!(Journal::decode(&bytes, KEY), None);
        let mut value: Value =
            serde_json::from_slice(&encoded()).expect("json");
        value["current"]
            .as_object_mut()
            .expect("slot")
            .insert("image_path".to_owned(), json!("C:/secret"));
        let bytes = serde_json::to_vec(&value).expect("json");
        assert_eq!(Journal::decode(&bytes, KEY), None);
        let slot_value = json!({
            "digest": DIGEST,
            "bytes": 123,
            "version": "0.1.0",
            "run_id": "run-1",
        });
        let duplicate_current = format!(
            "{{\"schema\":1,\"kind\":\"self-installation-journal\",\"installation_key\":\"{KEY}\",\"generation\":1,\"current\":{slot_value},\"current\":{slot_value},\"rollback\":null}}"
        );
        assert_eq!(Journal::decode(duplicate_current.as_bytes(), KEY), None);
        let duplicate_rollback = format!(
            "{{\"schema\":1,\"kind\":\"self-installation-journal\",\"installation_key\":\"{KEY}\",\"generation\":1,\"current\":{slot_value},\"rollback\":null,\"rollback\":null}}"
        );
        assert_eq!(Journal::decode(duplicate_rollback.as_bytes(), KEY), None);
        let duplicate_slot_member = format!(
            "{{\"schema\":1,\"kind\":\"self-installation-journal\",\"installation_key\":\"{KEY}\",\"generation\":1,\"current\":{{\"digest\":\"{DIGEST}\",\"digest\":\"{DIGEST}\",\"bytes\":123,\"version\":\"0.1.0\",\"run_id\":\"run-1\"}},\"rollback\":null}}"
        );
        assert_eq!(
            Journal::decode(duplicate_slot_member.as_bytes(), KEY),
            None
        );
    }

    #[test]
    fn journal_rejects_bad_keys_digests_versions_run_ids_and_generations() {
        let bytes = encoded();
        assert_eq!(Journal::decode(&bytes, KEY), Some(journal()));
        assert_eq!(Journal::decode(&bytes, &KEY.to_uppercase()), None);
        assert_eq!(Journal::decode(&bytes, DIGEST), None);
        for mutate in [
            "digest",
            "key",
            "version",
            "run_id",
            "bytes",
            "generation",
            "schema",
            "kind",
        ] {
            let mut value: Value =
                serde_json::from_slice(&bytes).expect("json");
            match mutate {
                "digest" => {
                    value["current"]["digest"] = json!("ABCD");
                }
                "key" => {
                    value["installation_key"] = json!("not-a-digest");
                }
                "version" => {
                    value["current"]["version"] = json!("1.2");
                }
                "run_id" => {
                    value["current"]["run_id"] = json!("../run");
                }
                "bytes" => {
                    value["current"]["bytes"] = json!(0);
                }
                "generation" => {
                    value["generation"] = json!(0);
                }
                "schema" => {
                    value["schema"] = json!(2);
                }
                "kind" => {
                    value["kind"] = json!("self-installation");
                }
                _ => unreachable!(),
            }
            let broken = serde_json::to_vec(&value).expect("json");
            assert_eq!(
                Journal::decode(&broken, KEY),
                None,
                "mutation {mutate} must be refused"
            );
        }
        let mut value: Value = serde_json::from_slice(&bytes).expect("json");
        value["current"]["bytes"] = json!(1.5);
        let broken = serde_json::to_vec(&value).expect("json");
        assert_eq!(Journal::decode(&broken, KEY), None);
        let mut value: Value = serde_json::from_slice(&bytes).expect("json");
        value["generation"] = json!(-1);
        let broken = serde_json::to_vec(&value).expect("json");
        assert_eq!(Journal::decode(&broken, KEY), None);
        let mut broken = journal();
        broken.current.digest = "short".to_owned();
        assert_eq!(broken.encode(), None);
        let mut broken = journal();
        broken.current.version = "v1".to_owned();
        assert_eq!(broken.encode(), None);
        let mut broken = journal();
        broken.generation = 0;
        assert_eq!(broken.encode(), None);
    }

    #[test]
    fn journal_bounds_the_document_and_refuses_oversize_bytes() {
        let bytes = encoded();
        let mut padded = bytes.clone();
        padded.resize(MAX_JOURNAL_BYTES, b' ');
        assert_eq!(Journal::decode(&padded, KEY), Some(journal()));
        padded.resize(MAX_JOURNAL_BYTES + 1, b' ');
        assert_eq!(Journal::decode(&padded, KEY), None);
        let huge = Journal {
            installation_key: KEY.to_owned(),
            generation: u64::MAX,
            current: slot(DIGEST),
            rollback: None,
        };
        assert!(huge.encode().is_some());
        assert_eq!(
            Journal::decode(&huge.encode().expect("encodable"), KEY),
            Some(huge)
        );
    }
}
