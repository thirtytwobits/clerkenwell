//! The reference to a blob: bytes kept beside a document and named by their
//! digest.

use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;

use schemars::{json_schema, JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Serialize};

/// The pattern every blob reference matches: a kind, a `/` and the lowercase
/// hex SHA-256 of the blob's bytes.
pub const BLOB_REF_PATTERN: &str = "^[a-z0-9_-]+/[0-9a-f]{64}$";

/// A blob a document names: its kind, and the lowercase hex SHA-256 of its
/// bytes. It is written as `<kind>/<sha256>`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct BlobRef {
    kind: String,
    sha256: String,
}

/// Text that names no blob, with why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidBlobRef(String);

impl fmt::Display for InvalidBlobRef {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for InvalidBlobRef {}

impl BlobRef {
    /// The blob of `kind` named by `sha256`. A kind is one or more lowercase
    /// ASCII letters, digits, `-` or `_`; a digest is 64 lowercase hex digits.
    pub fn new(kind: impl Into<String>, sha256: impl Into<String>) -> Result<Self, InvalidBlobRef> {
        let kind = kind.into();
        let sha256 = sha256.into();
        if kind.is_empty()
            || !kind
                .bytes()
                .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_'))
        {
            return Err(InvalidBlobRef(format!("{kind:?} is not a blob kind.")));
        }
        if sha256.len() != 64
            || !sha256
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(InvalidBlobRef(format!(
                "{sha256:?} is not a lowercase hex SHA-256 digest."
            )));
        }
        Ok(Self { kind, sha256 })
    }

    /// The name of the blob's kind.
    pub fn kind(&self) -> &str {
        &self.kind
    }

    /// The lowercase hex SHA-256 of the blob's bytes.
    pub fn sha256(&self) -> &str {
        &self.sha256
    }
}

impl FromStr for BlobRef {
    type Err = InvalidBlobRef;

    fn from_str(text: &str) -> Result<Self, InvalidBlobRef> {
        let (kind, sha256) = text
            .split_once('/')
            .ok_or_else(|| InvalidBlobRef(format!("{text:?} is not a blob reference.")))?;
        Self::new(kind, sha256)
    }
}

impl TryFrom<String> for BlobRef {
    type Error = InvalidBlobRef;

    fn try_from(text: String) -> Result<Self, InvalidBlobRef> {
        text.parse()
    }
}

impl From<BlobRef> for String {
    fn from(blob: BlobRef) -> Self {
        blob.to_string()
    }
}

impl fmt::Display for BlobRef {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}/{}", self.kind, self.sha256)
    }
}

impl JsonSchema for BlobRef {
    fn schema_name() -> Cow<'static, str> {
        "BlobRef".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "pattern": BLOB_REF_PATTERN,
            "description": "A blob: its kind, a `/` and the lowercase hex SHA-256 of its bytes."
        })
    }
}
