//! Anchors in a text field: values that name a place in one text and resolve
//! to the offset the place has now, after edits before it.
//!
//! An anchor holds to a character: the character after its place, or the
//! character before it. Text inserted at the place goes on the other side of
//! the anchor. An anchor is base64 of one byte naming its form and the encoded
//! position of the character it holds to; the start of a text holds to no
//! character, and its position names only the text.
//!
//! Offsets count UTF-16 code units, as an editor's do.

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use loro::cursor::{CannotFindRelativePosition, Cursor, PosType, Side};
use loro::{ContainerTrait, LoroDoc, LoroText};

use crate::CollaborationReplicaError;

/// The form of an anchor that resolves through the position it holds.
const HELD: u8 = 0;
/// The form of an anchor at the start of its text.
const START: u8 = 1;

/// The character an anchor holds to: the character before its place, or the
/// character after it. Text inserted at the place goes on the other side of
/// the anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAffinity {
    /// The anchor holds to the character before its place, and stays before
    /// text inserted at the place. At the start of a text, the anchor stays at
    /// the start.
    Before,
    /// The anchor holds to the character after its place, and stays after
    /// text inserted at the place. At the end of a text, the anchor stays at
    /// the end.
    After,
}

/// The place an anchor names in its text now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextPlace {
    /// The place's offset, in UTF-16 code units.
    pub offset: usize,
    /// Whether the character the anchor holds to is deleted. The place is
    /// then where the character was.
    pub deleted: bool,
}

/// An anchor at `offset` in `text`, holding to the character `affinity` names.
pub(crate) fn anchor(
    text: &LoroText,
    offset: usize,
    affinity: TextAffinity,
) -> Result<String, CollaborationReplicaError> {
    let length = text.len_utf16();
    let unicode = (offset <= length)
        .then(|| text.convert_pos(offset, PosType::Utf16, PosType::Unicode))
        .flatten()
        .filter(|unicode| {
            text.convert_pos(*unicode, PosType::Unicode, PosType::Utf16) == Some(offset)
        })
        .ok_or(CollaborationReplicaError::InvalidOffset { offset, length })?;
    let (form, cursor) = match affinity {
        TextAffinity::After if unicode == text.len_unicode() => {
            (HELD, text.get_cursor(unicode, Side::Right))
        }
        TextAffinity::After => (HELD, text.get_cursor(unicode, Side::Left)),
        TextAffinity::Before if unicode == 0 => (START, text.get_cursor(0, Side::Left)),
        TextAffinity::Before => (HELD, text.get_cursor(unicode - 1, Side::Right)),
    };
    let cursor = cursor.ok_or_else(|| {
        CollaborationReplicaError::Update("the text belongs to no document".to_owned())
    })?;
    let mut encoded = vec![form];
    encoded.extend(cursor.encode());
    Ok(BASE64.encode(encoded))
}

/// The place `encoded`, an anchor in `text`, names in `doc` now, or `None`
/// when `doc`'s history holds no character the anchor holds to: an anchor
/// made in another incarnation of the document.
pub(crate) fn resolve(
    doc: &LoroDoc,
    text: &LoroText,
    encoded: &str,
) -> Result<Option<TextPlace>, CollaborationReplicaError> {
    let invalid = |reason: &str| CollaborationReplicaError::InvalidAnchor(reason.to_owned());
    let bytes = BASE64
        .decode(encoded)
        .map_err(|_| invalid("an anchor is base64"))?;
    let (form, position) = bytes
        .split_first()
        .ok_or_else(|| invalid("an anchor names its form"))?;
    let cursor = Cursor::decode(position).map_err(|_| invalid("an anchor holds a position"))?;
    if cursor.container != text.id() {
        return Err(invalid("the anchor names a place in another text"));
    }
    match *form {
        START => Ok(Some(TextPlace {
            offset: 0,
            deleted: false,
        })),
        HELD => {
            let found = match doc.get_cursor_pos(&cursor) {
                Ok(found) => found,
                Err(
                    CannotFindRelativePosition::IdNotFound
                    | CannotFindRelativePosition::HistoryCleared
                    | CannotFindRelativePosition::ContainerDeleted,
                ) => return Ok(None),
                Err(error) => return Err(CollaborationReplicaError::Update(error.to_string())),
            };
            let deleted = found.update.is_some();
            let after = cursor.id.is_some() && !deleted && found.current.side == Side::Right;
            let unicode = found.current.pos + usize::from(after);
            let offset = text
                .convert_pos(unicode, PosType::Unicode, PosType::Utf16)
                .ok_or_else(|| {
                    CollaborationReplicaError::Update(format!(
                        "the anchor resolves to {unicode}, which is not a place in the text"
                    ))
                })?;
            Ok(Some(TextPlace { offset, deleted }))
        }
        _ => Err(invalid("an anchor's form is one this release reads")),
    }
}
