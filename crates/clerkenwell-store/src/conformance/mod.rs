//! The test suite every [`CollaborationStoragePort`] adapter runs: each rule
//! of the port's contract as a named test, and a property test that runs
//! random sequences of operations against the adapter and against a reference
//! model of the contract, comparing how every write ends and what every read
//! returns.
//!
//! An adapter's tests implement [`Harness`] and invoke
//! [`collaboration_storage_conformance!`](crate::collaboration_storage_conformance)`(harness = ...)`.
//! The suite reads no clock and never sleeps.
//!
//! [`collaboration_merge_conformance!`](crate::collaboration_merge_conformance)`(harness = ...)`
//! runs [`merge`]: the comparison of a store with a copy of it and the merge
//! of the copy into the store, each kept in a storage the harness builds. Its
//! stores stamp each change with the time it is made, and no rule's outcome
//! depends on the time.
//!
//! [`collaboration_soundness_conformance!`](crate::collaboration_soundness_conformance)`(harness = ...)`
//! runs [`soundness`]: the check that a storage holds each of its documents
//! whole, over storages the harness builds.
//!
//! [`working_storage_conformance!`](crate::working_storage_conformance)`(harness = ...)` and
//! [`portable_storage_conformance!`](crate::portable_storage_conformance)`(harness = ...)`
//! run [`portable`]: the rules of the two storages a
//! [`PortableStore`](crate::PortableStore) keeps a store in.

pub mod merge;
mod model;
pub mod portable;
pub mod property;
pub mod rules;
pub mod soundness;

use crate::{
    CollaborationAuditEvent, CollaborationAuditQuery, CollaborationAuditRecord,
    CollaborationDocumentId, CollaborationRecoveryAction, CollaborationStoragePort,
    JournalPosition, LoggedChange, StoredEnvelope,
};
use clerkenwell_events::{ActorKind, Principal};
use sha2::{Digest, Sha256};

/// Builds the adapter under test.
pub trait Harness {
    /// A port that keeps nothing.
    fn storage(&self) -> Box<dyn CollaborationStoragePort>;

    /// The bytes kept at `place`, a place `preserve` named on the port this
    /// harness built last, or `None` when nothing is kept there.
    fn evidence(&self, place: &str) -> Option<Vec<u8>>;
}

/// Runs the conformance suite as one test per rule.
///
/// `collaboration_storage_conformance!(harness = expr)` runs every rule and
/// the property test over the [`Harness`] `expr`. Each test evaluates `expr`
/// afresh.
#[macro_export]
macro_rules! collaboration_storage_conformance {
    (harness = $harness:expr) => {
        $crate::collaboration_storage_conformance!(@rules $harness;
            a_port_given_nothing_keeps_nothing,
            an_envelope_is_read_at_the_source_the_port_names_for_its_document,
            sources_names_each_stored_envelope_of_an_entity_once,
            sources_keep_their_order_as_envelopes_come_and_go,
            documents_are_kept_apart_whatever_their_resource_ids_hold,
            bytes_are_kept_as_given,
            a_swap_keeps_bytes_only_over_the_version_the_writer_read,
            a_removal_takes_only_the_version_the_writer_read,
            a_write_of_several_envelopes_makes_each_of_its_writes,
            a_write_of_several_envelopes_with_a_stale_part_changes_nothing,
            a_kept_write_of_several_envelopes_logs_its_parts_in_order,
            a_version_is_never_given_to_other_bytes_of_its_document,
            a_write_changes_only_its_document,
            of_swaps_racing_over_one_version_one_is_kept,
            a_stamp_is_never_given_again_for_other_bytes,
            a_staged_history_block_is_read_by_its_digest,
            a_batch_keeps_history_with_its_heads,
            a_refused_batch_stages_no_history,
            a_history_block_never_staged_reads_as_none,
            a_history_block_whose_bytes_are_not_its_digests_is_refused,
            preserved_evidence_is_kept_apart_from_the_envelopes,
            evidence_preserved_twice_is_kept_twice,
            audit_records_are_answered_as_appended_oldest_first,
            an_audit_query_answers_the_records_it_selects,
            audit_records_outlive_the_envelope_they_are_about,
            discarding_audit_records_keeps_those_from_the_cutoff_on,
            a_kept_swap_logs_each_change_it_names_in_order,
            a_swap_that_is_not_kept_logs_nothing,
            a_removal_logs_an_entry_that_names_its_document_and_no_position,
            the_change_log_is_read_after_a_sequence_up_to_a_limit,
            writers_at_once_log_an_entry_for_each_write_the_port_keeps,
            reads_change_nothing,
            entities_names_each_entity_the_port_keeps_an_envelope_of,
            settling_a_document_changes_nothing_the_port_holds,
        );
        #[test]
        fn the_port_agrees_with_the_reference_model() {
            $crate::conformance::property::the_port_agrees_with_the_reference_model(&$harness);
        }
    };
    (@rules $harness:expr; $($rule:ident),* $(,)?) => {
        $(
            #[test]
            fn $rule() {
                $crate::conformance::rules::$rule(&$harness);
            }
        )*
    };
}

/// Runs the comparison and merge rules as one test per rule.
///
/// `collaboration_merge_conformance!(harness = expr)` runs every rule of
/// [`merge`](crate::conformance::merge) over the [`Harness`] `expr`. Each
/// test evaluates `expr` afresh.
#[macro_export]
macro_rules! collaboration_merge_conformance {
    (harness = $harness:expr) => {
        $crate::collaboration_merge_conformance!(@rules $harness;
            a_store_and_an_unchanged_copy_differ_in_nothing,
            a_changed_document_is_reported_with_the_side_that_holds_changes_the_other_lacks,
            documents_created_deleted_or_made_again_on_one_side_are_reported_as_each_side_holds_them,
            a_copy_missing_a_journal_block_its_envelope_names_is_reported_unreadable,
            a_comparison_changes_neither_side,
            a_document_both_sides_changed_holds_both_changes_and_the_principal_of_each,
            a_member_a_person_and_an_agent_changed_apart_holds_what_concurrent_writers_leave,
            a_change_the_store_would_refuse_is_journalled_and_then_reversed_by_the_merger,
            a_document_the_copy_alone_holds_joins_the_store_with_its_history,
            a_document_the_store_deleted_and_the_copy_edited_is_held_with_the_edit,
            documents_the_merge_cannot_take_are_reported_and_left_as_the_store_holds_them,
            a_second_merge_writes_nothing_and_a_copy_brought_to_the_merged_store_reports_its_digest,
        );
    };
    (@rules $harness:expr; $($rule:ident),* $(,)?) => {
        $(
            #[test]
            fn $rule() {
                $crate::conformance::merge::$rule(&$harness);
            }
        )*
    };
}

/// Runs the rules of the check that a storage holds each document whole as
/// one test per rule.
///
/// `collaboration_soundness_conformance!(harness = expr)` runs every rule of
/// [`soundness`](crate::conformance::soundness) over the [`Harness`] `expr`.
/// Each test evaluates `expr` afresh.
#[macro_export]
macro_rules! collaboration_soundness_conformance {
    (harness = $harness:expr) => {
        $crate::collaboration_soundness_conformance!(@rules $harness;
            a_copy_is_whole_and_a_store_made_from_it_holds_every_change,
            a_block_withheld_restored_and_replaced_fails_passes_and_fails,
            a_deleted_document_that_lacks_a_block_of_its_journal_is_not_whole,
            a_block_no_journal_names_leaves_a_storage_whole,
            bytes_that_are_no_envelope_of_their_document_are_reported,
            an_inspection_reports_a_document_that_lacks_a_block_as_invalid,
            an_inspection_reports_a_deleted_document_that_lacks_a_block_as_invalid,
            a_skip_link_that_names_another_block_is_reported_by_the_digest_it_names,
            a_check_changes_nothing_the_storage_holds,
        );
    };
    (@rules $harness:expr; $($rule:ident),* $(,)?) => {
        $(
            #[test]
            fn $rule() {
                $crate::conformance::soundness::$rule(&$harness);
            }
        )*
    };
}

/// Runs the rules of [`WorkingStorage`](crate::WorkingStorage) as one test
/// per rule, over the [`portable::WorkingHarness`] `expr`. Each test
/// evaluates `expr` afresh.
#[macro_export]
macro_rules! working_storage_conformance {
    (harness = $harness:expr) => {
        $crate::working_storage_conformance!(@rules $harness;
            a_working_storage_given_nothing_keeps_no_record,
            each_working_storage_keeps_one_identity_of_its_own,
            a_record_is_kept_only_over_the_record_the_writer_read,
            the_record_is_kept_apart_from_the_envelopes,
            a_replacement_holds_nothing_and_is_kept_apart,
            adopting_replaces_the_documents_and_keeps_the_identity,
            adopting_over_another_record_changes_nothing,
            adopting_over_a_change_log_that_moved_changes_nothing,
            a_version_given_before_an_adoption_keeps_no_write_after_it,
        );
    };
    (@rules $harness:expr; $($rule:ident),* $(,)?) => {
        $(
            #[test]
            fn $rule() {
                $crate::conformance::portable::$rule(&$harness);
            }
        )*
    };
}

/// Runs the rules of [`PortableStorage`](crate::PortableStorage) as one test
/// per rule, over the [`portable::PortableHarness`] `expr`. Each test
/// evaluates `expr` afresh.
#[macro_export]
macro_rules! portable_storage_conformance {
    (harness = $harness:expr) => {
        $crate::portable_storage_conformance!(@rules $harness;
            a_portable_storage_given_nothing_keeps_no_seal_and_no_mark,
            a_seal_is_kept_only_over_the_seal_the_writer_read,
            a_mark_is_kept_only_over_the_mark_the_writer_read,
            a_mark_is_removed_only_when_it_is_the_mark_expected,
            the_seal_and_the_mark_are_kept_apart_from_each_other_and_the_envelopes,
        );
    };
    (@rules $harness:expr; $($rule:ident),* $(,)?) => {
        $(
            #[test]
            fn $rule() {
                $crate::conformance::portable::$rule(&$harness);
            }
        )*
    };
}

/// The entities the suite's documents belong to.
const NOTE: &str = "Note";
const TASK: &str = "Task";

/// A version no swap of the suite's is given.
const NO_VERSION: &str = "a version no swap gave";

/// A port under test and the harness that built it.
struct Fixture<'a> {
    harness: &'a dyn Harness,
    port: Box<dyn CollaborationStoragePort>,
}

impl<'a> Fixture<'a> {
    fn new(harness: &'a dyn Harness) -> Self {
        Self {
            harness,
            port: harness.storage(),
        }
    }

    /// The envelope the port keeps for `document`, or `None` when it keeps
    /// none.
    fn kept(&self, document: &CollaborationDocumentId) -> Option<StoredEnvelope> {
        self.port.read(&self.port.source(document)).unwrap()
    }

    /// Keeps `bytes` as `document`'s envelope over whatever the port keeps
    /// for it, naming no change, and returns their version.
    fn write(&self, document: &CollaborationDocumentId, bytes: &[u8]) -> String {
        self.write_logging(document, bytes, &[])
    }

    /// Keeps `bytes` as `document`'s envelope over whatever the port keeps
    /// for it, logging `changes`, and returns their version.
    fn write_logging(
        &self,
        document: &CollaborationDocumentId,
        bytes: &[u8],
        changes: &[JournalPosition],
    ) -> String {
        let expected = self.kept(document).map(|kept| kept.version);
        self.port
            .compare_and_swap(document, expected.as_deref(), bytes, changes)
            .unwrap()
            .expect("a swap over the version just read is kept")
    }

    /// Every entry of the port's change log.
    fn log(&self) -> Vec<LoggedChange> {
        self.port.change_log(0, usize::MAX).unwrap()
    }

    /// Removes the envelope the port keeps for `document`.
    fn remove(&self, document: &CollaborationDocumentId) {
        let kept = self.kept(document).expect("an envelope to remove");
        assert!(
            self.port
                .compare_and_remove(document, &kept.version)
                .unwrap(),
            "a removal of the version just read removes"
        );
    }

    fn sources(&self, entity: &str) -> Vec<String> {
        self.port.sources(entity).unwrap()
    }

    /// Every audit record the port keeps.
    fn audit(&self) -> Vec<CollaborationAuditRecord> {
        self.port
            .audit(&CollaborationAuditQuery::default())
            .unwrap()
    }

    /// The bytes kept at `place`, a place `preserve` named.
    fn evidence(&self, place: &str) -> Option<Vec<u8>> {
        self.harness.evidence(place)
    }
}

fn note(resource: &str) -> CollaborationDocumentId {
    CollaborationDocumentId::new(NOTE, resource)
}

fn task(resource: &str) -> CollaborationDocumentId {
    CollaborationDocumentId::new(TASK, resource)
}

/// The place of the change that accepted `generation` in `incarnation`.
fn position(incarnation: &str, generation: u64) -> JournalPosition {
    JournalPosition {
        incarnation: incarnation.to_owned(),
        generation,
    }
}

/// The entry at `sequence` of a change log, of `document` at `position`.
fn logged(
    sequence: u64,
    document: &CollaborationDocumentId,
    position: Option<JournalPosition>,
) -> LoggedChange {
    LoggedChange {
        sequence,
        document: document.clone(),
        position,
    }
}

/// The digest a history block of `bytes` is staged and read under.
fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// The record of a recovery `actor` asked for of `document` at `at`.
fn recovery(actor: &str, document: &CollaborationDocumentId, at: u128) -> CollaborationAuditRecord {
    CollaborationAuditRecord {
        timestamp_unix_ms: at,
        actor: Principal::new(actor, ActorKind::Human),
        entity: document.entity.clone(),
        resource_id: document.resource_id.clone(),
        event: CollaborationAuditEvent::Recovery {
            action: CollaborationRecoveryAction::Quarantine,
            reason_sha256: Some("9f".repeat(32)),
            destructive: true,
        },
    }
}

/// The record of an import of `actor`'s that `document` refused at `at`.
fn refusal(actor: &str, document: &CollaborationDocumentId, at: u128) -> CollaborationAuditRecord {
    CollaborationAuditRecord {
        timestamp_unix_ms: at,
        actor: Principal::new(actor, ActorKind::Agent),
        entity: document.entity.clone(),
        resource_id: document.resource_id.clone(),
        event: CollaborationAuditEvent::Refusal {
            operation_id: format!("operation-{at}"),
            code: "collaboration_conflict".into(),
            base_frontier_base64: "AAEC".into(),
            conflict_paths: vec!["/title".into(), "/body".into()],
            update_base64_sha256: "c4".repeat(32),
        },
    }
}
