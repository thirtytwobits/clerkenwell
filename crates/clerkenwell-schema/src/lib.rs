//! The plan types generated bindings instantiate, the authoring-state wire
//! types they name, and the import types they convert to and from.
//!
//! `clerkenwell-codegen` turns a definition into `static` values of the plan
//! types. Projections and mutations are named by their wire names. Every
//! collaborative entity's authoring state delivers the same snapshot and
//! patch, so generated bindings name [`AuthoringState`] and
//! [`AuthoringStatePatch`] rather than declaring their own. A generated
//! import mutation's parameters convert to a [`CollaborationImportUpdate`],
//! and its result is made from a [`CollaborationImportAcknowledgement`]. A
//! generated open object holds its undeclared members in an [`OtherMembers`],
//! a generated record its members in a [`RecordMembers`], and a generated
//! optional nullable member reads through [`present`]. A generated member of
//! the `blobRef` type holds a [`BlobRef`].

mod authoring;
mod blob;
mod constraints;
mod import;
mod members;
mod nullable;
mod records;

pub use authoring::{
    AuthoringPeerBlock, AuthoringState, AuthoringStatePatch, AuthoringStatePatchKind,
    CollaborationExchangeMode,
};
pub use blob::{BlobRef, InvalidBlobRef, BLOB_REF_PATTERN};
pub use clerkenwell_events::{ActorKind, ChangeCursor};
pub use constraints::{SchemaConstraint, SchemaConstraintValue};
pub use import::{CollaborationImportAcknowledgement, CollaborationImportUpdate};
pub use members::{DeclaredMemberError, DeclaredMembers, OtherMembers};
pub use nullable::present;
pub use records::{RecordConstraints, RecordMembers};

/// How an entity's content is authored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeneratedAuthoringPolicyKind {
    OptimisticDocument,
    Collaborative,
    CommandOwned,
    ReadOnly,
}

/// An entity's authoring policy: its kind, the mutations that touch it, and
/// those that only plan a change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GeneratedEntityAuthoringSpec {
    pub entity: &'static str,
    pub kind: GeneratedAuthoringPolicyKind,
    pub mutations: &'static [&'static str],
    pub planning_mutations: &'static [&'static str],
}

/// How a client applies a projection's snapshots and patches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeneratedMaterializationPlan {
    KeyedCollection {
        collection_field: &'static str,
        item_field: &'static str,
        item_identity_field: &'static str,
        patch_identity_field: &'static str,
    },
    SequencedText {
        collection_field: &'static str,
        item_identity_field: &'static str,
        patch_identity_field: &'static str,
        snapshot_output_field: &'static str,
        sequence_field: &'static str,
        text_field: &'static str,
        patch_output_field: &'static str,
        delta_text_field: &'static str,
    },
    ReplaceOrRemove {
        snapshot_mode: GeneratedSnapshotMode,
        snapshot_omit_fields: &'static [&'static str],
        remove_mode: GeneratedRemoveMode,
        update_fields: Option<(&'static str, &'static str)>,
    },
    Replace {
        snapshot_mode: GeneratedSnapshotMode,
        snapshot_omit_fields: &'static [&'static str],
    },
    Reset,
}

/// Where a replacing plan finds its value: the whole patch, or one field of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeneratedSnapshotMode {
    Patch,
    Field(&'static str),
}

/// How a removal is signalled: a null snapshot, or a null field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeneratedRemoveMode {
    NullSnapshot,
    NullField(&'static str),
}

/// A projection, what it holds, the entities it reads, how clients
/// materialise it, and the schemas of its parameters and snapshot.
///
/// Each schema is a JSON Schema document as JSON text: the definition's
/// schema, with the `$defs` entries it reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GeneratedProjectionSpec {
    pub name: &'static str,
    /// What the projection holds, as the definition describes it.
    pub description: &'static str,
    pub depends_on: &'static [&'static str],
    pub materialization: GeneratedMaterializationPlan,
    pub params_schema: &'static str,
    pub snapshot_schema: &'static str,
}

/// A mutation, what it does, the entities it writes, and the schemas of its
/// parameters and result.
///
/// Each schema is a JSON Schema document as JSON text: the definition's
/// schema, with the `$defs` entries it reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GeneratedMutationSpec {
    pub name: &'static str,
    /// What the mutation does, as the definition describes it.
    pub description: &'static str,
    pub touches: &'static [&'static str],
    pub params_schema: &'static str,
    pub result_schema: &'static str,
}

/// A command, what it does, the entities it may change, whether it changes
/// state, and the schemas of its parameters and result.
///
/// Each schema is a JSON Schema document as JSON text: the definition's
/// schema, with the `$defs` entries it reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GeneratedCommandSpec {
    pub name: &'static str,
    /// What the command does, as the definition describes it.
    pub description: &'static str,
    pub touches: &'static [&'static str],
    /// Whether the command changes state: an entity it touches, or state
    /// the definition declares no entity for.
    pub changes_state: bool,
    pub params_schema: &'static str,
    pub result_schema: &'static str,
}

/// A projection's snapshot, or a mutation's or command's result, as a
/// generated transport type holds it: tagged with the entry it is of.
pub trait GeneratedTransportValue {
    /// The value without its tag, as its entry's schema describes it.
    fn value(&self) -> serde_json::Result<serde_json::Value>;
}

/// How a collaborative field is held in the document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeneratedCollaborationStorageKind {
    Scalar,
    Text,
    OrderedList,
    StructuredList,
    StructuredMap,
    StructuredDocument,
    DerivedIdentity,
    DerivedRevision,
    KeyedSequence,
    /// A keyed sequence whose items form a tree: each item names its parent,
    /// and a move takes an item's descendants with it.
    Tree,
    /// The identity of a tree item's parent, which the tree holds.
    TreeParent,
}

impl GeneratedCollaborationStorageKind {
    /// Whether a field of this kind holds items under their identities: a
    /// keyed sequence or a tree.
    pub const fn holds_keyed_items(self) -> bool {
        matches!(self, Self::KeyedSequence | Self::Tree)
    }
}

/// How a collaborative field's value is encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeneratedCollaborationValueCodec {
    Integer,
    Number,
    OptionalNumber,
    Boolean,
    String,
    OptionalString,
    PropertyText,
    /// A [`BlobRef`], written as its text.
    BlobRef,
    /// Text with the ranges, line values and embedded values its field's
    /// [`GeneratedRichTextSpec`] declares.
    RichText,
    StringList,
    StructuredJson,
    Identity,
    KeyedSequence,
}

/// How a concurrent change to a collaborative field is judged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeneratedCollaborationConflict {
    Immutable,
    Explicit,
    Merge,
    LastWriterWins,
}

/// The policy a field declares for a particular kind of writer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeneratedWriterPolicy {
    /// Judge the change under this conflict policy.
    Conflict(GeneratedCollaborationConflict),
    /// Require approval and judge the change under the field's own conflict policy.
    Propose,
}

/// How a change one kind of writer makes to a field is judged, in place of
/// the field's own conflict policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GeneratedWriterConflict {
    pub kind: ActorKind,
    pub conflict: GeneratedWriterPolicy,
}

/// One declared field of a collaborative document and where it lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GeneratedCollaborationFieldSpec {
    pub path: &'static str,
    pub storage_kind: GeneratedCollaborationStorageKind,
    pub container: Option<&'static str>,
    pub container_template: Option<&'static str>,
    pub key: Option<&'static str>,
    pub identity_path: Option<&'static str>,
    pub identity_variable: Option<&'static str>,
    pub order_container: Option<&'static str>,
    pub item_container_template: Option<&'static str>,
    pub metadata_container: Option<&'static str>,
    pub metadata_container_template: Option<&'static str>,
    pub metadata_key: Option<&'static str>,
    pub codec: GeneratedCollaborationValueCodec,
    pub value_schema: Option<&'static str>,
    /// The names a `RichText` field's ranges, line values and embedded values
    /// take.
    pub rich_text: Option<&'static GeneratedRichTextSpec>,
    /// Every segment of the path is required, so the field is in every
    /// document.
    pub required: bool,
    /// The object holding the field requires it, so the field is present
    /// whenever that object is.
    pub required_in_parent: bool,
    pub conflict: GeneratedCollaborationConflict,
    /// The kinds of writer whose changes are judged by another policy.
    pub writers: &'static [GeneratedWriterConflict],
}

impl GeneratedCollaborationFieldSpec {
    /// The policy a change `kind` makes to the field is judged by.
    pub fn conflict_for(&self, kind: ActorKind) -> GeneratedCollaborationConflict {
        match self.writer_conflict(kind) {
            Some(GeneratedWriterPolicy::Conflict(conflict)) => conflict,
            Some(GeneratedWriterPolicy::Propose) | None => self.conflict,
        }
    }

    /// The override declared for `kind`, including any approval requirement.
    pub fn writer_conflict(&self, kind: ActorKind) -> Option<GeneratedWriterPolicy> {
        self.writers
            .iter()
            .find(|writer| writer.kind == kind)
            .map(|writer| writer.conflict)
    }
}

/// The names a rich text field's ranges, line values and embedded values
/// take. A text holds nothing under a name its field does not declare.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GeneratedRichTextSpec {
    pub ranges: &'static [GeneratedRangeSpec],
    pub lines: &'static [&'static str],
    pub embeds: &'static [&'static str],
}

impl GeneratedRichTextSpec {
    /// The declaration of the range `name`.
    pub fn range(&self, name: &str) -> Option<&GeneratedRangeSpec> {
        self.ranges.iter().find(|range| range.name == name)
    }
}

/// A range name a rich text field declares, and the ends of a range of that
/// name at which typed text joins the range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GeneratedRangeSpec {
    pub name: &'static str,
    pub expand: GeneratedRangeExpand,
}

/// The ends of a range at which text typed there joins the range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeneratedRangeExpand {
    None,
    Start,
    End,
    Both,
}

/// A collaborative entity's document layout and the wire names that carry it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GeneratedCollaborationEntitySpec {
    pub name: &'static str,
    pub id_field: &'static str,
    pub schema_version: u32,
    pub authoring_projection: &'static str,
    /// The resource id of the one document every subscription to the
    /// authoring state follows, when the entity has exactly one.
    pub authoring_document: Option<&'static str>,
    /// The authoring state's parameters that choose the store a document
    /// lives in, beside the one that names it.
    pub authoring_store_params: &'static [&'static str],
    pub import_mutation: &'static str,
    pub root_container: &'static str,
    pub fields: &'static [GeneratedCollaborationFieldSpec],
}
