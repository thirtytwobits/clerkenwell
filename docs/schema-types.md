# Schema types

A definition's `$defs` entries are JSON Schema in a subset each binding renders exactly. A
schema outside it is refused at validation or generation, never widened to `unknown`.
`clerkenwell-codegen` imports JSON Schema written by other tools into the same subset.
`Definition::json_schema` gives an entry as JSON Schema, with each entry it reaches, as the
generated schema constants write a reference to the entry.

## The subset

| Schema | Rust | TypeScript |
|---|---|---|
| `{"type": "string"}` | `String` | `string` |
| `{"type": "boolean"}` | `bool` | `boolean` |
| `{"type": "integer"}` | `i64` | `number` |
| `{"type": "number"}` | `f64` | `number` |
| `{"type": "null"}` | `()` | `null` |
| `{"type": "json"}`, any JSON value | `JsonValue` | `unknown` |
| `{"type": "blobRef"}`, a blob's kind and digest | `BlobRef` | `BlobRef` |
| `{"type": "string", "enum": [...]}` | an enum | a union of the values |
| `{"type": ["string", "integer"]}`, a scalar union | an untagged enum; a `$defs` entry only | a union |
| `{"type": [T, "null"]}`, `{"anyOf": [S, {"type": "null"}]}` | `Option<T>` | `T \| null` |
| `{"type": "array", "items": S}` | `Vec<S>` | `S[]` |
| an object with `"additionalProperties": false` | a struct refusing other members | an object type |
| an object with `properties` and an `additionalProperties` schema | a struct with `OtherMembers` | an object type with an index signature |
| an object with an `additionalProperties` schema only, a record | `RecordMembers` | `Record<string, S>` |
| an internally tagged union | an enum tagged by its `discriminator` | a union of objects carrying the tag |
| an externally tagged union | an enum in serde's default representation | a union of one-member objects and tags |
| `{"$ref": "#/$defs/Name"}` | `Name` | `Name` |

A `$defs` entry that is a scalar, a nullable schema or an array is an alias of its value's type.
Each use of the alias carries the entry's validation keywords.

### Members

A required member has its value's type. An optional member is `Option<T>` in Rust and `?:` in
TypeScript. An optional member whose values include `null` reads absent as `None`, `null` as
`Some` of its null value and any other value as `Some`, through `clerkenwell_schema::present`, and
writes each back as it was read.

An open object's declared members are values of its `additionalProperties` schema, as a
TypeScript index signature requires.

### Unions

A union is a `$defs` entry. `oneOf` maps each tag to its variant.

- **Internally tagged**: `"type": "object"`, `discriminator` naming the member that carries the
  tag, and each variant an object schema without that member. A variant with an
  `additionalProperties` schema is open: Rust generates it as a struct named after the union and
  the tag, which declares the tag among its members.
- **Externally tagged**: no `type` and no `discriminator`. Each data variant is written as an
  object of one member named by its tag, whose value is the variant's schema; `enum` lists the
  unit variants, each written as its tag. A data variant whose value is an open object is
  generated as a struct named after the union and the tag.

### Validation keywords and annotations

`minLength`, `minimum`, `maximum`, `const` and `default` constrain values; the generated Rust
types carry them into the schema `schemars` derives. `description` and `title` annotate any
schema. `enumDescriptions` maps a string enum's values to descriptions; Rust documents each
variant with its description, and the generated JSON Schema writes the enum as described
constants.

A `description` documents what its schema generates. In Rust that is the type, the field or
the union variant, and the schema `schemars` derives carries the description. In TypeScript
that is the type or the member, as a JSDoc comment. A string enum declared in a property is
documented with the description of the schema that lists its values. Rust reads a description
as Markdown.

The generator documents every item it writes of its own accord. A Rust model whose definition
describes every type, property, union variant and enum value compiles with `missing_docs`
denied.

## Collaborative fields and imports

Set a collaboration entity’s `fields` to `"schema"` to derive its field table from the
document schema’s top-level properties. String, boolean, integer, number and `blobRef` properties
use their corresponding codecs, including through local schema references. The schema’s
`required` array determines field presence. Use the explicit field table for nested paths,
nullable codecs and collection layouts.

A scalar uses the root container, its property name as the key, and `lastWriterWins`.
The entity ID defaults to `derivedIdentity`. Set `x-clerkenwell.storage` on a string property
to `text` to merge edits in a text container named for the property, or to `derivedRevision`
to materialise the accepted revision. Derived fields default to `immutable`. The annotation
also accepts `conflict` and per-actor `writers` policies.

A keyed sequence keeps each item under the item's identity, the string at the sequence's
`identityPath`. An identity is any string that is not empty, and the items of one sequence have
different identities. A container name is segments joined by `.`, and a placeholder such as
`{column_id}` in `column.{column_id}.card.{card_id}` is a whole segment. A replica writes an
identity into its segment with `%25`, `%2E`, `%2F` and `%00` in place of `%`, `.`, `/` and NUL.

A tree is a keyed sequence whose items each name a parent. Its storage `kind` is `tree`, with a
keyed sequence's settings. One member of its item has the storage kind `treeParent` and the
`identity` codec: an optional string that holds the identity of the item's parent, which a root
item leaves out. A document lists a tree's items in one array. A replica reads the array with
each item before the items beneath it, and the items of one parent in their order. A writer lists
the items in any order: the items of one parent take the order the array gives them. A replica
refuses a tree in which an item names a parent the tree does not hold or is its own ancestor.

A writer moves an item by writing its parent member, and the items beneath the item move with it.
An item's other members are kept under its identity, as a keyed sequence's are, so a move changes
none of them. Concurrent moves of one item beneath different parents converge on one of the
parents. Concurrent moves that together would make an item its own ancestor converge on a tree in
which one of them took effect. Removing an item removes the items beneath it, except an item
another writer concurrently moved out from beneath it. The parent member's `conflict` and
`writers` policies judge a move, item by item.

A rich text is a text field whose value has the `richText` codec. Its `value.schema` references
a `$defs` name the generator declares: an object of the field's `text` and its `ranges`, `lines`
and `embeds`, whose entries are tagged unions by `name`. For a field whose schema is `NoteBody`,
the entries' types are `NoteBodyRange`, `NoteBodyLine` and `NoteBodyEmbed`. The field's `value`
declares each name an entry may hold: in `ranges`, with the schema of the range's value, a
string, and its `expand` of `none`, `start`, `end` or `both`, the ends at which inserted text
joins the range; in `lines` and `embeds`, with the schema of the value. A name is letters and
digits and starts with a letter.

A range covers the characters from `from` to `to`. Ranges of one name and different values
overlap, and a replica reads ranges of one name and one value that overlap or touch as one. A line
value names its line, the first line 0. An embedded value is `at` a U+FFFC of the text, and in a
field that declares embedded values each U+FFFC holds one. Offsets count UTF-16 code units. A
range's ends stay with the characters they were set on, a line value with the newline that begins
its line, and an embedded value with its U+FFFC. Splitting a line gives the new line no values,
joining two lines keeps the first line's values, and deleting a U+FFFC removes its value. The
field's `conflict` and `writers` policies judge a change to its ranges, line values or embedded
values as a change to the field. The application's validation checks each value against its
schema.

A blob reference field names a blob by its kind and the SHA-256 of its bytes, written as
`<kind>/<sha256>`. Its storage kind is `scalar`, its codec `blobRef` and its schema the
`blobRef` type, directly or through a `$defs` reference. A field holds a blob reference exactly
when its codec and its schema say so. A replica refuses a value that names no blob, as it writes and as it reads. A
structured JSON field's schema reaches no `blobRef` type. The generated JSON Schema writes the
type as a string of the pattern `^[a-z0-9_-]+/[0-9a-f]{64}$`.

A string-valued `authoringState.importMutation` names a declared mutation. An object such as
`{"name":"board.importUpdate"}` generates the mutation and its parameter and result schemas.
The input uses the same document ID and store parameters as the authoring projection. The
result identifies the document by its ID. The generated types are named `BoardImportParams`
and `BoardImportResult` for a `Board` entity. Set `paramsType`, `resultType` or `description`
on the import declaration to choose their public names or the mutation’s description.

The writer sends the `schema_version` it used to produce the update in
`collaboration_schema_version`. The required `fence` is either `{"kind":"frontier"}` or
`{"kind":"etag","expected_etag":"…"}`. An incremental import supplies `base_frontier_base64`
under either fence. A bootstrap uses the frontier fence and can omit the base frontier.
The result includes the accepted `operation_id`, `duplicate` and `collaboration_schema_version`.

A Rust host hands a generated import’s parameters to `CollaborationService::import_update`, or
to a workspace’s `CollaborativeDocuments::import`, and builds the mutation’s result from what
the store returns with the result type’s `acknowledging`. The store refuses, and audits, an
incremental import without a base frontier and a schema version out of range.

## Importing JSON Schema

The generator's `schemaImports` lists JSON Schema bundles with `$defs`. Each definition name has
one owner among the definition and its bundles. A definition imports the definitions it reaches:
those its sections and `$defs` reference, and those they reference in turn. A definition it does
not reach is not converted.

| JSON Schema | Imported as |
|---|---|
| `true`, a schema of annotations only | any JSON value |
| `$comment`, `deprecated`, `examples`, `readOnly`, `writeOnly`, `contentEncoding`, `contentMediaType`, `contentSchema` | dropped: annotations only |
| no `type` beside `const`, `enum`, `properties`, `additionalProperties` or `items` | the type it implies |
| `format` on a string | dropped: an annotation |
| `format` `int8`, `int16`, `int32`, `uint8`, `uint16`, `uint32` | an integer within that range |
| `format` `int64`, `int` | an integer |
| `format` `uint64`, `uint` | an integer of at least 0, held as an `i64` |
| `format` `float` | a number within the finite `f32` range |
| `format` `double` | a number |
| `exclusiveMinimum`, `exclusiveMaximum` on an integer | the inclusive bound one integer inside it |
| `{"type": [T, "null"]}`, `anyOf` or `oneOf` pairing one schema with `{"type": "null"}` | that schema, nullable |
| `oneOf` of string constants and string enums | a string enum, each constant's description in `enumDescriptions` |
| `oneOf` of objects that each require one member holding a string constant, under one name | an internally tagged union |
| `oneOf` of closed objects of one required member, and string constants | an externally tagged union |
| an object without `additionalProperties`, or with `true` | an open object whose other members are any JSON value; a record when it declares no member |

These are the forms serde and `schemars` write for structs, `Option`, enums in each
representation serde offers but untagged, newtypes and Rust's integer and float types.

### Refused

A definition a definition reaches is refused, naming its path, when it uses any of:

- `pattern`, `maxLength`, `multipleOf`, `minItems`, `maxItems`, `uniqueItems`, `contains`,
  `prefixItems`, `minProperties`, `maxProperties`, `propertyNames`, `patternProperties`,
  `dependentRequired`, `dependentSchemas`, `if`, `then`, `else`, `not`, `allOf` or the
  `unevaluated` keywords;
- an `anyOf` other than one schema paired with `null`;
- a `oneOf` the subset holds no union form of, such as serde's untagged representation;
- an `enum` of values other than strings;
- a 128-bit integer format, or `exclusiveMinimum` or `exclusiveMaximum` on a number.
