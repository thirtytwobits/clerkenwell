//! A rich text field: a text, the ranges over it, the values of its lines and
//! the values embedded in it.
//!
//! The text's container holds all of them. A range is a mark of its
//! characters under a key naming the range's name and value, so ranges of one
//! name and different values overlap, and ranges of one name and one value
//! that overlap or touch are one range. A line's value is a mark of the
//! newline that begins the line; the first line's value is an entry of a map
//! the document reserves, under the text's container and the value's name. An
//! embedded value is a mark of the U+FFFC at its place.
//!
//! Offsets count UTF-16 code units, as an editor's do.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use clerkenwell_schema::{GeneratedRangeExpand, GeneratedRichTextSpec};
use loro::{
    ExpandType, LoroDoc, LoroText, LoroValue, StyleConfig, StyleConfigMap, TextDelta, ToJson,
};
use serde_json::{json, Map, Value};

use crate::substrate::{invalid_field, json_to_loro, write_text};
use crate::{update_error, CollaborationReplicaError};

/// The character at the place of an embedded value.
pub(crate) const EMBED: char = '\u{FFFC}';

/// The prefix of a range's key: `range/{name}/{value}`, the value with `%25`
/// and `%3A` in place of `%` and `:`, which no key holds.
const RANGE: &str = "range/";
/// The prefix of a line value's key: `line/{name}`.
const LINE: &str = "line/";
/// The key of an embedded value, whose mark holds `{"name", "value"}`.
const EMBED_KEY: &str = "embed";
/// The map of each rich text's first line values, keyed by the text's
/// container and the value's name, joined by a NUL.
const FIRST_LINE_VALUES: &str = "collaboration.first_line_values";

/// A rich text as its field's JSON value gives it.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct RichText {
    text: String,
    /// The characters each range covers, by the range's name and value:
    /// ordered runs that neither overlap nor touch.
    ranges: BTreeMap<(String, String), Vec<Range<usize>>>,
    /// Each line's values, by the line's index and the value's name.
    lines: BTreeMap<(usize, String), Value>,
    /// Each embedded value's name and value, by its offset.
    embeds: BTreeMap<usize, (String, Value)>,
}

impl RichText {
    /// The rich text `value` gives, refused unless `spec` declares every name
    /// it holds and every place it names is in its text.
    pub(crate) fn parse(
        value: &Value,
        spec: &GeneratedRichTextSpec,
        path: &str,
    ) -> Result<Self, CollaborationReplicaError> {
        let object = value
            .as_object()
            .ok_or_else(|| invalid_field(path, "a rich text object"))?;
        if object
            .keys()
            .any(|key| !matches!(key.as_str(), "text" | "ranges" | "lines" | "embeds"))
        {
            return Err(invalid_field(
                path,
                "a rich text of text, ranges, lines and embeds",
            ));
        }
        let text = object
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid_field(path, "a rich text whose text is a string"))?
            .to_owned();
        let layout = Layout::of(&text);
        let mut rich = RichText {
            text,
            ..RichText::default()
        };
        for range in entries(object, "ranges", path)? {
            let name = declared(range, spec.ranges.iter().map(|range| range.name), path)?;
            let value = range
                .get("value")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid_field(path, "a rich text whose range values are strings"))?;
            let (from, to) = (offset(range, "from", path)?, offset(range, "to", path)?);
            if from >= to || !layout.boundary(from) || !layout.boundary(to) {
                return Err(invalid_field(
                    path,
                    "a rich text whose ranges cover characters of its text",
                ));
            }
            rich.ranges
                .entry((name.to_owned(), value.to_owned()))
                .or_default()
                .push(from..to);
        }
        for runs in rich.ranges.values_mut() {
            *runs = merged(std::mem::take(runs));
        }
        for line in entries(object, "lines", path)? {
            let name = declared(line, spec.lines.iter().copied(), path)?;
            let index = offset(line, "line", path)?;
            let value = line.get("value").cloned().unwrap_or(Value::Null);
            if index > layout.newlines.len()
                || rich.lines.insert((index, name.to_owned()), value).is_some()
            {
                return Err(invalid_field(
                    path,
                    "a rich text with at most one value of a name for each of its lines",
                ));
            }
        }
        for embed in entries(object, "embeds", path)? {
            let name = declared(embed, spec.embeds.iter().copied(), path)?;
            let at = offset(embed, "at", path)?;
            let value = embed.get("value").cloned().unwrap_or(Value::Null);
            if !layout.embeds.contains(&at)
                || rich.embeds.insert(at, (name.to_owned(), value)).is_some()
            {
                return Err(invalid_field(
                    path,
                    "a rich text with one embedded value at each U+FFFC",
                ));
            }
        }
        if !spec.embeds.is_empty() && rich.embeds.len() != layout.embeds.len() {
            return Err(invalid_field(
                path,
                "a rich text with one embedded value at each U+FFFC",
            ));
        }
        Ok(rich)
    }

    /// Whether the text holds no character and no line value.
    pub(crate) fn is_empty(&self) -> bool {
        self.text.is_empty() && self.lines.is_empty()
    }

    /// The field's JSON value: the text, and each of its ranges, line values
    /// and embedded values in the order of their places.
    pub(crate) fn to_json(&self) -> Value {
        let mut object = Map::new();
        object.insert("text".to_owned(), Value::String(self.text.clone()));
        let mut ranges: Vec<(usize, usize, &str, &str)> = self
            .ranges
            .iter()
            .flat_map(|((name, value), runs)| {
                runs.iter()
                    .map(move |run| (run.start, run.end, name.as_str(), value.as_str()))
            })
            .collect();
        ranges.sort_unstable();
        if !ranges.is_empty() {
            let ranges = ranges
                .into_iter()
                .map(|(from, to, name, value)| {
                    json!({ "name": name, "value": value, "from": from, "to": to })
                })
                .collect();
            object.insert("ranges".to_owned(), Value::Array(ranges));
        }
        if !self.lines.is_empty() {
            let lines = self
                .lines
                .iter()
                .map(|((line, name), value)| json!({ "name": name, "line": line, "value": value }))
                .collect();
            object.insert("lines".to_owned(), Value::Array(lines));
        }
        if !self.embeds.is_empty() {
            let embeds = self
                .embeds
                .iter()
                .map(|(at, (name, value))| json!({ "name": name, "at": at, "value": value }))
                .collect();
            object.insert("embeds".to_owned(), Value::Array(embeds));
        }
        Value::Object(object)
    }

    /// The rich text the document holds in `text`, whose container is named
    /// `container`. A mark whose key `spec` does not declare, a line value on
    /// a character that is no newline, and an embedded value on a character
    /// that is no U+FFFC are corruption.
    pub(crate) fn read(
        doc: &LoroDoc,
        text: &LoroText,
        container: &str,
        spec: &GeneratedRichTextSpec,
        path: &str,
    ) -> Result<Self, CollaborationReplicaError> {
        Self::held(doc, text, container, spec, path, true)
    }

    /// The rich text the document holds, as [`RichText::read`] reads it.
    /// Unless `whole`, a U+FFFC may stand where no value is embedded: a write
    /// has inserted the character and not yet embedded its value.
    fn held(
        doc: &LoroDoc,
        text: &LoroText,
        container: &str,
        spec: &GeneratedRichTextSpec,
        path: &str,
        whole: bool,
    ) -> Result<Self, CollaborationReplicaError> {
        let corrupt = || invalid_field(path, "a stored rich text of the marks its field declares");
        let mut rich = RichText::default();
        let mut at = 0;
        let mut line = 0;
        for delta in text.to_delta() {
            // A text's state is insertions alone.
            let TextDelta::Insert { insert, attributes } = delta else {
                return Err(corrupt());
            };
            let mut attributes = attributes.unwrap_or_default();
            attributes.retain(|_, value| !matches!(value, LoroValue::Null));
            for character in insert.chars() {
                let width = character.len_utf16();
                if character == '\n' {
                    line += 1;
                }
                if whole
                    && character == EMBED
                    && !spec.embeds.is_empty()
                    && !attributes.contains_key(EMBED_KEY)
                {
                    return Err(corrupt());
                }
                for (key, value) in &attributes {
                    if let Some(range) = key.strip_prefix(RANGE) {
                        let (name, value) = range.split_once('/').ok_or_else(corrupt)?;
                        if spec.range(name).is_none() {
                            return Err(corrupt());
                        }
                        let runs = rich
                            .ranges
                            .entry((name.to_owned(), unescape(value).ok_or_else(corrupt)?))
                            .or_default();
                        match runs.last_mut() {
                            Some(run) if run.end == at => run.end = at + width,
                            _ => runs.push(at..at + width),
                        }
                    } else if let Some(name) = key.strip_prefix(LINE) {
                        if character != '\n' || !spec.lines.contains(&name) {
                            return Err(corrupt());
                        }
                        rich.lines
                            .insert((line, name.to_owned()), value.to_json_value());
                    } else if key == EMBED_KEY {
                        let embed = value.to_json_value();
                        let name = embed
                            .get("name")
                            .and_then(Value::as_str)
                            .filter(|name| spec.embeds.contains(name))
                            .ok_or_else(corrupt)?;
                        if character != EMBED {
                            return Err(corrupt());
                        }
                        let value = embed.get("value").cloned().unwrap_or(Value::Null);
                        rich.embeds.insert(at, (name.to_owned(), value));
                    } else {
                        return Err(corrupt());
                    }
                }
                at += width;
            }
        }
        let first = doc.get_map(FIRST_LINE_VALUES);
        for name in spec.lines {
            if let Some(value) = first.get(&first_line_key(container, name)) {
                let value = value.get_deep_value().to_json_value();
                rich.lines.insert((0, (*name).to_owned()), value);
            }
        }
        rich.text = text.to_string();
        Ok(rich)
    }

    /// Writes `self` to `text`, whose container is named `container`, as the
    /// edits between the rich text the document holds and `self`: an
    /// unchanged character keeps its marks, and a concurrent edit to an
    /// unchanged run merges.
    pub(crate) fn write(
        &self,
        doc: &LoroDoc,
        text: &LoroText,
        container: &str,
        spec: &GeneratedRichTextSpec,
        path: &str,
    ) -> Result<(), CollaborationReplicaError> {
        write_text(text, path, &self.text)?;
        let held = Self::held(doc, text, container, spec, path, false)?;
        let layout = Layout::of(&self.text);
        configure(doc, spec, self.ranges.keys().chain(held.ranges.keys()));
        let keys: BTreeSet<&(String, String)> =
            self.ranges.keys().chain(held.ranges.keys()).collect();
        for key in keys {
            let wanted = self.ranges.get(key).map_or(&[][..], Vec::as_slice);
            let had = held.ranges.get(key).map_or(&[][..], Vec::as_slice);
            let mark = range_key(&key.0, &key.1);
            for run in subtract(had, wanted) {
                text.unmark_utf16(run, &mark).map_err(update_error)?;
            }
            for run in subtract(wanted, had) {
                text.mark_utf16(run, &mark, true).map_err(update_error)?;
            }
        }
        let first = doc.get_map(FIRST_LINE_VALUES);
        let lines: BTreeSet<&(usize, String)> =
            self.lines.keys().chain(held.lines.keys()).collect();
        for key in lines {
            let wanted = self.lines.get(key);
            if wanted == held.lines.get(key) {
                continue;
            }
            let (line, name) = key;
            if *line == 0 {
                let entry = first_line_key(container, name);
                match wanted {
                    Some(value) => first.insert(&entry, json_to_loro(value)?),
                    None => first.delete(&entry),
                }
                .map_err(update_error)?;
                continue;
            }
            let newline = layout.newlines[line - 1];
            let mark = format!("{LINE}{name}");
            match wanted {
                Some(value) => text.mark_utf16(newline..newline + 1, &mark, json_to_loro(value)?),
                None => text.unmark_utf16(newline..newline + 1, &mark),
            }
            .map_err(update_error)?;
        }
        for (at, embed) in &self.embeds {
            if held.embeds.get(at) != Some(embed) {
                let (name, value) = embed;
                let mark = json_to_loro(&json!({ "name": name, "value": value }))?;
                text.mark_utf16(*at..*at + 1, EMBED_KEY, mark)
                    .map_err(update_error)?;
            }
        }
        Ok(())
    }
}

/// The places in a text an offset may name.
struct Layout {
    /// The offset of each newline.
    newlines: Vec<usize>,
    /// The offset of each U+FFFC.
    embeds: BTreeSet<usize>,
    /// The offset of each second half of a surrogate pair, where no place is.
    inside: BTreeSet<usize>,
    length: usize,
}

impl Layout {
    fn of(text: &str) -> Self {
        let mut layout = Layout {
            newlines: Vec::new(),
            embeds: BTreeSet::new(),
            inside: BTreeSet::new(),
            length: 0,
        };
        for character in text.chars() {
            match character {
                '\n' => layout.newlines.push(layout.length),
                EMBED => {
                    layout.embeds.insert(layout.length);
                }
                _ => {}
            }
            if character.len_utf16() == 2 {
                layout.inside.insert(layout.length + 1);
            }
            layout.length += character.len_utf16();
        }
        layout
    }

    /// Whether `offset` is a place between two characters of the text.
    fn boundary(&self, offset: usize) -> bool {
        offset <= self.length && !self.inside.contains(&offset)
    }
}

/// The entries of the array `member` of a rich text, as objects.
fn entries<'a>(
    object: &'a Map<String, Value>,
    member: &str,
    path: &str,
) -> Result<Vec<&'a Map<String, Value>>, CollaborationReplicaError> {
    match object.get(member) {
        None => Ok(Vec::new()),
        Some(Value::Array(entries)) => entries
            .iter()
            .map(|entry| {
                entry
                    .as_object()
                    .ok_or_else(|| invalid_field(path, "a rich text whose entries are objects"))
            })
            .collect(),
        Some(_) => Err(invalid_field(path, "a rich text whose entries are arrays")),
    }
}

/// The name of `entry`, refused unless `names` holds it.
fn declared<'a>(
    entry: &'a Map<String, Value>,
    mut names: impl Iterator<Item = &'static str>,
    path: &str,
) -> Result<&'a str, CollaborationReplicaError> {
    entry
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| names.any(|declared| declared == *name))
        .ok_or_else(|| invalid_field(path, "a rich text of the names its field declares"))
}

fn offset(
    entry: &Map<String, Value>,
    member: &str,
    path: &str,
) -> Result<usize, CollaborationReplicaError> {
    entry
        .get(member)
        .and_then(Value::as_u64)
        .and_then(|offset| usize::try_from(offset).ok())
        .ok_or_else(|| invalid_field(path, "a rich text whose places are offsets"))
}

/// `runs` ordered, with runs that overlap or touch joined.
fn merged(mut runs: Vec<Range<usize>>) -> Vec<Range<usize>> {
    runs.sort_unstable_by_key(|run| (run.start, run.end));
    let mut joined: Vec<Range<usize>> = Vec::with_capacity(runs.len());
    for run in runs {
        match joined.last_mut() {
            Some(last) if run.start <= last.end => last.end = last.end.max(run.end),
            _ => joined.push(run),
        }
    }
    joined
}

/// The parts of the ordered runs `from` that no run of `without` covers.
fn subtract(from: &[Range<usize>], without: &[Range<usize>]) -> Vec<Range<usize>> {
    let mut parts = Vec::new();
    for run in from {
        let mut start = run.start;
        for cut in without {
            if cut.end <= start || cut.start >= run.end {
                continue;
            }
            if cut.start > start {
                parts.push(start..cut.start);
            }
            start = start.max(cut.end);
        }
        if start < run.end {
            parts.push(start..run.end);
        }
    }
    parts
}

fn range_key(name: &str, value: &str) -> String {
    format!(
        "{RANGE}{name}/{}",
        value.replace('%', "%25").replace(':', "%3A")
    )
}

/// The value a range's key holds escaped, or `None` where no value escapes to
/// it.
fn unescape(escaped: &str) -> Option<String> {
    let mut value = String::with_capacity(escaped.len());
    let mut rest = escaped;
    while let Some(at) = rest.find('%') {
        value.push_str(&rest[..at]);
        match rest.get(at..at + 3) {
            Some("%25") => value.push('%'),
            Some("%3A") => value.push(':'),
            _ => return None,
        }
        rest = &rest[at + 3..];
    }
    value.push_str(rest);
    Some(value)
}

fn first_line_key(container: &str, name: &str) -> String {
    format!("{container}\0{name}")
}

/// Gives `doc` the expansion of each key a write marks or unmarks: a range's
/// as its name declares, and a line value's and an embedded value's none.
fn configure<'a>(
    doc: &LoroDoc,
    spec: &GeneratedRichTextSpec,
    ranges: impl Iterator<Item = &'a (String, String)>,
) {
    let mut styles = StyleConfigMap::new();
    for (name, value) in ranges {
        let expand = spec
            .range(name)
            .map_or(ExpandType::None, |range| match range.expand {
                GeneratedRangeExpand::None => ExpandType::None,
                GeneratedRangeExpand::Start => ExpandType::Before,
                GeneratedRangeExpand::End => ExpandType::After,
                GeneratedRangeExpand::Both => ExpandType::Both,
            });
        styles.insert(range_key(name, value).into(), StyleConfig { expand });
    }
    for name in spec.lines {
        styles.insert(
            format!("{LINE}{name}").into(),
            StyleConfig {
                expand: ExpandType::None,
            },
        );
    }
    styles.insert(
        EMBED_KEY.into(),
        StyleConfig {
            expand: ExpandType::None,
        },
    );
    doc.config_text_style(styles);
}
