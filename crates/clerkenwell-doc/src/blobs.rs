//! The blobs a materialised document names.
use crate::substrate::invalid_field;
use crate::CollaborationReplicaError;
use clerkenwell_schema::{
    BlobRef, GeneratedCollaborationEntitySpec, GeneratedCollaborationValueCodec,
};
use serde_json::Value;
use std::collections::BTreeSet;

/// Each blob `document`, a materialisation of `plan`'s entity, names in a
/// field of the `blobRef` codec, at any depth, by kind then digest. A value
/// in such a field that names no blob is refused.
pub fn named_blobs(
    plan: &GeneratedCollaborationEntitySpec,
    document: &Value,
) -> Result<BTreeSet<BlobRef>, CollaborationReplicaError> {
    let mut blobs = BTreeSet::new();
    for field in plan
        .fields
        .iter()
        .filter(|field| field.codec == GeneratedCollaborationValueCodec::BlobRef)
    {
        let segments: Vec<&str> = field.path.split('.').collect();
        for value in values_at(document, &segments) {
            let blob = value
                .as_str()
                .and_then(|text| text.parse().ok())
                .ok_or_else(|| invalid_field(field.path, "a blob reference"))?;
            blobs.insert(blob);
        }
    }
    Ok(blobs)
}

/// Every value at `segments` under `node`, where `*` stands for each item of
/// an array.
fn values_at<'a>(node: &'a Value, segments: &[&str]) -> Vec<&'a Value> {
    let Some((head, rest)) = segments.split_first() else {
        return vec![node];
    };
    match (*head, node) {
        ("*", Value::Array(items)) => items
            .iter()
            .flat_map(|item| values_at(item, rest))
            .collect(),
        (member, Value::Object(object)) => object
            .get(member)
            .map(|value| values_at(value, rest))
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}
