//! The property test: random sequences of operations, run against an adapter
//! and against the reference model, comparing how every write ends and what
//! every read returns. The sequences include swaps and removals over stale,
//! removed and unknown versions, writes of several envelopes that keep and
//! remove them, swaps that log no change, one or several,
//! history blocks offered under the digest of other bytes, and evidence
//! preserved again under a label already used.
//!
//! Each run is seeded, so a failure names the seed and the steps that led to
//! it, and repeats.

use super::model::Model;
use super::{digest, position, recovery, refusal, Fixture, Harness, NOTE, NO_VERSION, TASK};
use crate::{
    CollaborationAuditQuery, CollaborationDocumentId, EnvelopeWrite, JournalPosition, StoreResult,
};
use rand::rngs::SmallRng;
use rand::{Rng, SeedableRng};
use std::collections::HashMap;

/// How many seeded runs the test makes.
const SEEDS: u64 = 48;

/// How many operations each run makes.
const STEPS: usize = 160;

/// How many of the last steps a failure reports.
const REPORTED: usize = 24;

/// The documents a run writes: three of one entity, and one of another whose
/// resource id is also one of the first entity's.
const DOCUMENTS: [(&str, &str); 4] = [(NOTE, "a"), (NOTE, "b"), (NOTE, "c"), (TASK, "a")];

/// Envelope bytes a run writes often, so that a document is given the bytes
/// it or another document held before.
const ENVELOPES: [&[u8]; 4] = [b"", b"one", b"two", b"three"];

/// The history blocks a run stages, few enough that documents share them.
const BLOCKS: [&[u8]; 5] = [
    b"block one",
    b"block two",
    b"block three",
    b"block four",
    b"block five",
];

/// The incarnations a run's logged changes name.
const INCARNATIONS: [&str; 2] = ["first", "second"];

/// The labels a run preserves evidence under.
const LABELS: [&str; 3] = ["quarantine", "repair", "../outside"];

/// The principals a run's audit records name.
const ACTORS: [&str; 2] = ["ada", "bob"];

/// Runs random sequences of operations against the adapter and the reference
/// model, comparing every outcome and every read.
pub fn the_port_agrees_with_the_reference_model(harness: &dyn Harness) {
    for seed in 0..SEEDS {
        Run::new(harness, seed).run();
    }
}

fn name(document: &CollaborationDocumentId) -> String {
    format!("{}/{}", document.entity, document.resource_id)
}

/// One document's part of a write of several: the document, the version the
/// part expects, the bytes it keeps (`None`: it removes the envelope) and the
/// changes it logs.
type Part = (
    CollaborationDocumentId,
    Option<String>,
    Option<Vec<u8>>,
    Vec<JournalPosition>,
);

struct Run<'a> {
    fixture: Fixture<'a>,
    seed: u64,
    rng: SmallRng,
    model: Model,
    /// Every version a swap was given.
    versions: Vec<String>,
    /// The bytes each version of each document names.
    named: HashMap<(CollaborationDocumentId, String), Vec<u8>>,
    /// The bytes each stamp of each source was taken over, `None` where the
    /// source kept none.
    stamped: HashMap<(String, String), Option<Vec<u8>>>,
    /// The moment the last audit record was recorded at.
    now: u64,
    /// The step the run is at, counted from 1.
    step: usize,
    trace: Vec<String>,
}

impl<'a> Run<'a> {
    fn new(harness: &'a dyn Harness, seed: u64) -> Self {
        Self {
            fixture: Fixture::new(harness),
            seed,
            rng: SmallRng::seed_from_u64(seed),
            model: Model::default(),
            versions: Vec::new(),
            named: HashMap::new(),
            stamped: HashMap::new(),
            now: 0,
            step: 0,
            trace: Vec::new(),
        }
    }

    fn run(mut self) {
        for step in 1..=STEPS {
            self.step = step;
            self.step();
        }
        self.compare_everything();
    }

    /// Records what the run does at this step, for a failure to report.
    fn note(&mut self, entry: impl Into<String>) {
        self.trace
            .push(format!("{:>4} {}", self.step, entry.into()));
    }

    fn fail(&self, message: impl std::fmt::Display) -> ! {
        let start = self.trace.len().saturating_sub(REPORTED);
        panic!(
            "seed {}, step {}: {message}\nthe last steps:\n{}",
            self.seed,
            self.step,
            self.trace[start..].join("\n")
        );
    }

    /// What `result` holds, or the run's failure when the port failed.
    fn ok<T>(&self, result: StoreResult<T>) -> T {
        result.unwrap_or_else(|error| self.fail(format!("the port failed: {error}")))
    }

    fn step(&mut self) {
        let document = self.document();
        match self.rng.random_range(0..48) {
            44..=47 => self.write_several(),
            40..=43 => self.read_log(),
            0..=11 => self.swap(&document),
            12..=13 => self.remove(&document),
            14..=17 => {
                self.note(format!("read {}", name(&document)));
                self.compare_envelope(&document);
            }
            18..=19 => {
                let entity = [NOTE, TASK][self.rng.random_range(0..2)];
                self.note(format!("sources {entity}"));
                self.compare_sources(entity);
            }
            20..=21 => self.stamp(&document),
            22..=25 => self.stage(&document),
            26..=27 => self.block(&document),
            28..=29 => self.preserve(&document),
            30..=34 => self.append(&document),
            35..=38 => self.query(),
            _ => self.discard(),
        }
    }

    fn document(&mut self) -> CollaborationDocumentId {
        let (entity, resource) = DOCUMENTS[self.rng.random_range(0..DOCUMENTS.len())];
        CollaborationDocumentId::new(entity, resource)
    }

    /// Envelope bytes: mostly some a run writes often, sometimes any.
    fn bytes(&mut self) -> Vec<u8> {
        if self.rng.random_bool(0.6) {
            return ENVELOPES[self.rng.random_range(0..ENVELOPES.len())].to_vec();
        }
        (0..self.rng.random_range(1..24))
            .map(|_| self.rng.random())
            .collect()
    }

    /// The version a write expects: mostly the one stored, sometimes none,
    /// one no swap gave, or one a swap of any document gave.
    fn expected(&mut self, document: &CollaborationDocumentId) -> Option<String> {
        match self.rng.random_range(0..10) {
            0 => None,
            1 => Some(NO_VERSION.to_owned()),
            2 if !self.versions.is_empty() => {
                Some(self.versions[self.rng.random_range(0..self.versions.len())].clone())
            }
            _ => self
                .model
                .envelope(document)
                .map(|kept| kept.version.clone()),
        }
    }

    /// The changes a swap logs: mostly one, sometimes none or several.
    fn changes(&mut self) -> Vec<JournalPosition> {
        let count = match self.rng.random_range(0..10) {
            0..=1 => 0,
            2..=7 => 1,
            _ => self.rng.random_range(2..4),
        };
        (0..count)
            .map(|_| {
                position(
                    INCARNATIONS[self.rng.random_range(0..INCARNATIONS.len())],
                    self.rng.random_range(0..6),
                )
            })
            .collect()
    }

    /// A moment at or before the one after the last audit record's.
    fn moment(&mut self) -> u128 {
        u128::from(self.rng.random_range(0..=self.now + 1))
    }

    fn swap(&mut self, document: &CollaborationDocumentId) {
        let expected = self.expected(document);
        let bytes = self.bytes();
        let changes = self.changes();
        self.note(format!(
            "swap {} over {expected:?} to {bytes:?}, logging {changes:?}",
            name(document)
        ));
        let stands = self.model.stands(document, expected.as_deref());
        let given = self.ok(self.fixture.port.compare_and_swap(
            document,
            expected.as_deref(),
            &bytes,
            &changes,
        ));
        match (stands, given) {
            (true, Some(version)) => self.kept(document, version, bytes, &changes),
            (false, None) => {}
            (true, None) => self.fail("the swap over the stored version was refused"),
            (false, Some(version)) => self.fail(format!(
                "the swap over a version that is not stored was kept as {version:?}"
            )),
        }
        self.compare_envelope(document);
        self.compare_log(0, usize::MAX);
    }

    /// Takes `bytes` as kept for `document` under `version`, logging
    /// `changes`, once no other bytes of the document were given `version`.
    fn kept(
        &mut self,
        document: &CollaborationDocumentId,
        version: String,
        bytes: Vec<u8>,
        changes: &[JournalPosition],
    ) {
        let named = self
            .named
            .entry((document.clone(), version.clone()))
            .or_insert_with(|| bytes.clone());
        if *named != bytes {
            self.fail(format!("version {version:?} names two envelopes"));
        }
        self.versions.push(version.clone());
        self.model.keep(document, version, bytes);
        self.model.log(document, changes);
    }

    /// Writes two or three documents at once, each kept or removed over the
    /// version a write expects.
    fn write_several(&mut self) {
        let count = self.rng.random_range(2..=3);
        let mut documents: Vec<CollaborationDocumentId> = Vec::new();
        while documents.len() < count {
            let document = self.document();
            if !documents.contains(&document) {
                documents.push(document);
            }
        }
        let parts: Vec<Part> = documents
            .into_iter()
            .map(|document| {
                let expected = self.expected(&document);
                if self.rng.random_bool(0.25) {
                    let expected = expected.unwrap_or_else(|| NO_VERSION.to_owned());
                    (document, Some(expected), None, Vec::new())
                } else {
                    let bytes = self.bytes();
                    (document, expected, Some(bytes), self.changes())
                }
            })
            .collect();
        self.note(format!(
            "write {}",
            parts
                .iter()
                .map(|(document, expected, bytes, changes)| match bytes {
                    Some(bytes) => format!(
                        "{} over {expected:?} to {bytes:?}, logging {changes:?}",
                        name(document)
                    ),
                    None => format!("removal of {} at {expected:?}", name(document)),
                })
                .collect::<Vec<_>>()
                .join("; ")
        ));
        let writes: Vec<EnvelopeWrite<'_>> = parts
            .iter()
            .map(|(document, expected, bytes, changes)| match bytes {
                Some(bytes) => EnvelopeWrite::Keep {
                    history: &[],
                    document,
                    expected: expected.as_deref(),
                    bytes,
                    changes,
                },
                None => EnvelopeWrite::Remove {
                    document,
                    expected: expected.as_deref().unwrap_or(NO_VERSION),
                },
            })
            .collect();
        let stands = parts
            .iter()
            .all(|(document, expected, _, _)| self.model.stands(document, expected.as_deref()));
        let given = self.ok(self.fixture.port.compare_and_write(&writes));
        drop(writes);
        match (stands, given) {
            (true, Some(versions)) if versions.len() == parts.len() => {
                for ((document, _, bytes, changes), version) in parts.iter().zip(versions) {
                    match (bytes, version) {
                        (Some(bytes), Some(version)) => {
                            self.kept(document, version, bytes.clone(), changes);
                        }
                        (None, None) => self.model.remove(document),
                        (Some(_), None) => self.fail("a kept envelope was given no version"),
                        (None, Some(_)) => self.fail("a removed envelope was given a version"),
                    }
                }
            }
            (true, Some(_)) => {
                self.fail("the write answered a version for each of fewer or more writes")
            }
            (false, None) => {}
            (true, None) => self.fail("the write over the stored versions was refused"),
            (false, Some(_)) => self.fail("a write over a version that is not stored was kept"),
        }
        for (document, _, _, _) in &parts {
            self.compare_envelope(document);
        }
        self.compare_log(0, usize::MAX);
    }

    fn remove(&mut self, document: &CollaborationDocumentId) {
        let expected = self
            .expected(document)
            .unwrap_or_else(|| NO_VERSION.to_owned());
        self.note(format!("remove {} at {expected:?}", name(document)));
        let stands = self.model.stands(document, Some(&expected));
        let removed = self.ok(self.fixture.port.compare_and_remove(document, &expected));
        if removed != stands {
            self.fail(format!(
                "the removal answered {removed} where the contract answers {stands}"
            ));
        }
        if removed {
            self.model.remove(document);
        }
        self.compare_envelope(document);
        self.compare_log(0, usize::MAX);
    }

    /// Reads the change log after a sequence at, before or past its end, up
    /// to a limit that falls short of, meets or passes what is there.
    fn read_log(&mut self) {
        let after = self.rng.random_range(0..=self.model.logged() + 2);
        let limit = self.rng.random_range(0..=self.model.logged() as usize + 2);
        self.note(format!("change log after {after}, up to {limit}"));
        self.compare_log(after, limit);
    }

    fn stamp(&mut self, document: &CollaborationDocumentId) {
        self.note(format!("stamp {}", name(document)));
        let source = self.fixture.port.source(document);
        let Some(stamp) = self.ok(self.fixture.port.stamp(&source)) else {
            return;
        };
        let kept = self.model.envelope(document).map(|kept| kept.bytes.clone());
        let vouched = self
            .stamped
            .entry((source, stamp.clone()))
            .or_insert_with(|| kept.clone());
        if *vouched != kept {
            self.fail(format!("stamp {stamp:?} vouches for two envelopes"));
        }
    }

    fn stage(&mut self, document: &CollaborationDocumentId) {
        let block = BLOCKS[self.rng.random_range(0..BLOCKS.len())];
        if self.rng.random_bool(0.15) {
            self.note(format!(
                "stage {block:?} for {} under the digest of other bytes",
                name(document)
            ));
            let other = digest(&[block, b" and more"].concat());
            if self
                .fixture
                .port
                .stage_history(document, other, block)
                .is_ok()
            {
                self.fail("a block was staged under a digest that is not its bytes'");
            }
            return;
        }
        self.note(format!("stage {block:?} for {}", name(document)));
        self.ok(self
            .fixture
            .port
            .stage_history(document, digest(block), block));
        self.model.stage(document, digest(block), block.to_vec());
    }

    fn block(&mut self, document: &CollaborationDocumentId) {
        let block = BLOCKS[self.rng.random_range(0..BLOCKS.len())];
        let staged = self.model.block(document, digest(block)).is_some();
        // The contract leaves open the read of a block another document
        // alone staged.
        if !staged && self.model.staged(digest(block)) {
            return;
        }
        self.note(format!("block {block:?} of {}", name(document)));
        let read = self.fixture.port.history_block(document, digest(block));
        match (staged, self.ok(read)) {
            (true, read) => {
                if read.as_deref() != Some(block) {
                    self.fail("the block read is not the block staged");
                }
            }
            (false, Some(_)) => self.fail("a block that was never staged was read"),
            (false, None) => {}
        }
    }

    fn preserve(&mut self, document: &CollaborationDocumentId) {
        let label = LABELS[self.rng.random_range(0..LABELS.len())];
        let bytes = self.bytes();
        self.note(format!(
            "preserve {bytes:?} of {} under {label:?}",
            name(document)
        ));
        let place = self.ok(self.fixture.port.preserve(document, label, &bytes));
        if !self.model.preserve(place.clone(), bytes.clone()) {
            self.fail(format!("{place:?} names two pieces of evidence"));
        }
        if self.fixture.evidence(&place) != Some(bytes) {
            self.fail(format!(
                "the evidence at {place:?} is not what was preserved"
            ));
        }
        self.compare_envelope(document);
    }

    fn append(&mut self, document: &CollaborationDocumentId) {
        self.now += self.rng.random_range(0..3);
        let actor = ACTORS[self.rng.random_range(0..ACTORS.len())];
        let record = if self.rng.random_bool(0.5) {
            recovery(actor, document, u128::from(self.now))
        } else {
            refusal(actor, document, u128::from(self.now))
        };
        self.note(format!(
            "append a record of {} by {actor} at {}",
            name(document),
            self.now
        ));
        self.ok(self.fixture.port.append_audit(&record));
        self.model.append(record);
    }

    fn query(&mut self) {
        let mut query = CollaborationAuditQuery::default();
        if self.rng.random_bool(0.4) {
            query.document = Some(self.document());
        }
        if self.rng.random_bool(0.4) {
            query.actor_id = Some(ACTORS[self.rng.random_range(0..ACTORS.len())].to_owned());
        }
        if self.rng.random_bool(0.4) {
            query.from_unix_ms = Some(self.moment());
        }
        if self.rng.random_bool(0.4) {
            query.until_unix_ms = Some(self.moment());
        }
        self.note(format!("audit {query:?}"));
        self.compare_audit(&query);
    }

    fn discard(&mut self) {
        let cutoff = self.moment();
        self.note(format!("discard the audit before {cutoff}"));
        let discarded = self.ok(self.fixture.port.discard_audit_before(cutoff));
        let expected = self.model.discard_before(cutoff);
        if discarded != expected {
            self.fail(format!(
                "the discard dropped {discarded} records where the contract drops {expected}"
            ));
        }
        self.compare_audit(&CollaborationAuditQuery::default());
    }

    fn compare_envelope(&self, document: &CollaborationDocumentId) {
        let source = self.fixture.port.source(document);
        let kept = self.ok(self.fixture.port.read(&source));
        let expected = self.model.envelope(document);
        if kept.as_ref() != expected {
            self.fail(format!(
                "{} reads as {kept:?} where the contract keeps {expected:?}",
                name(document)
            ));
        }
    }

    fn compare_sources(&self, entity: &str) {
        let mut sources = self.ok(self.fixture.port.sources(entity));
        sources.sort();
        let mut expected: Vec<String> = self
            .model
            .documents(entity)
            .map(|document| self.fixture.port.source(document))
            .collect();
        expected.sort();
        if sources != expected {
            self.fail(format!(
                "the sources of {entity} are {sources:?} where the contract names {expected:?}"
            ));
        }
    }

    fn compare_log(&self, after: u64, limit: usize) {
        let read = self.ok(self.fixture.port.change_log(after, limit));
        let expected = self.model.change_log(after, limit);
        if read != expected {
            self.fail(format!(
                "the change log after {after}, up to {limit}, reads as {read:?} where the \
                 contract holds {expected:?}"
            ));
        }
    }

    fn compare_audit(&self, query: &CollaborationAuditQuery) {
        let answered = self.ok(self.fixture.port.audit(query));
        let expected = self.model.audit(query);
        if answered != expected {
            self.fail(format!(
                "the audit answers {answered:?} where the contract answers {expected:?}"
            ));
        }
    }

    /// Compares all the port keeps with all the model keeps.
    fn compare_everything(&mut self) {
        self.step = STEPS + 1;
        self.note("compare everything");
        for (entity, resource) in DOCUMENTS {
            self.compare_envelope(&CollaborationDocumentId::new(entity, resource));
        }
        for entity in [NOTE, TASK] {
            self.compare_sources(entity);
        }
        self.compare_audit(&CollaborationAuditQuery::default());
        self.compare_log(0, usize::MAX);
        for (document, digest, block) in self.model.blocks() {
            let read = self.ok(self.fixture.port.history_block(document, digest));
            if read.as_deref() != Some(block) {
                self.fail(format!(
                    "a block of {} reads as other than it was staged",
                    name(document)
                ));
            }
        }
        for (place, bytes) in self.model.evidence() {
            if self.fixture.evidence(place).as_ref() != Some(bytes) {
                self.fail(format!(
                    "the evidence at {place:?} is not what was preserved"
                ));
            }
        }
    }
}
