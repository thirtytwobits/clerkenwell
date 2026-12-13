/**
 * Copyright (c) 2026 Scott A Dixon
 *
 * Plans generated from a Clerkenwell definition: the TypeScript counterpart of
 * `clerkenwell-schema`. Name parameters default to `string`; an application
 * instantiates them with its generated name unions.
 */

/**
 * A blob a document names: its kind, a `/` and the lowercase hex SHA-256 of
 * its bytes.
 */
export type BlobRef = `${string}/${string}`;

const BLOB_REF = /^[a-z0-9_-]+\/[0-9a-f]{64}$/;

/**
 * Whether `text` names a blob: a kind of lowercase ASCII letters, digits, `-`
 * or `_`, a `/` and 64 lowercase hex digits.
 */
export function isBlobRef(text: string): text is BlobRef {
  return BLOB_REF.test(text);
}

export type CollaborationStorageKind =
  | "scalar"
  | "text"
  | "orderedList"
  | "structuredList"
  | "structuredMap"
  | "structuredDocument"
  | "derivedIdentity"
  | "derivedRevision"
  | "keyedSequence"
  | "tree"
  | "treeParent";

export type CollaborationValueCodec =
  | "integer"
  | "number"
  | "optionalNumber"
  | "boolean"
  | "string"
  | "optionalString"
  | "propertyText"
  | "blobRef"
  | "richText"
  | "stringList"
  | "structuredJson"
  | "identity"
  | "keyedSequence";

/**
 * Whether a field of `kind` holds items under their identities: a keyed
 * sequence or a tree.
 */
export function holdsKeyedItems(kind: CollaborationStorageKind): boolean {
  return kind === "keyedSequence" || kind === "tree";
}

export type CollaborationConflictPolicy =
  | "immutable"
  | "explicit"
  | "merge"
  | "lastWriterWins";

/** A writer override can require approval under the field's own conflict policy. */
export type CollaborationWriterPolicy = CollaborationConflictPolicy | "propose";

/** The kind of principal a change is made by. */
export type CollaborationWriterKind = "human" | "agent" | "service" | "system";

/**
 * Where a field lives in the document. `container` names one container;
 * `containerTemplate` names one per keyed item through `{identity}`
 * placeholders that {@link resolveCollaborationContainer} fills. An item's
 * identity is any string that is not empty.
 */
export interface CollaborationFieldStorage {
  readonly kind: CollaborationStorageKind;
  readonly container?: string;
  readonly containerTemplate?: string;
  readonly key?: string;
  readonly identityPath?: string;
  readonly identityVariable?: string;
  readonly orderContainer?: string;
  readonly itemContainerTemplate?: string;
  readonly metadataContainer?: string;
  readonly metadataContainerTemplate?: string;
  readonly metadataKey?: string;
}

/** How a range of a rich text grows when text is inserted at its start or its end. */
export type RichTextRangeExpand = "none" | "start" | "end" | "both";

/** A value a rich text field declares: the schema of what it carries. */
export interface RichTextValueDeclaration {
  readonly value: unknown;
  readonly description?: string;
}

/** A range a rich text field declares. */
export interface RichTextRangeDeclaration extends RichTextValueDeclaration {
  readonly expand: RichTextRangeExpand;
}

export interface CollaborationFieldPlan {
  /** Dotted wire path; `*` stands for one item of the enclosing keyed sequence or tree. */
  readonly path: string;
  readonly storage: CollaborationFieldStorage;
  readonly value: {
    readonly codec: CollaborationValueCodec;
    readonly schema?: { readonly $ref: string };
    /** A rich text's ranges, by name. */
    readonly ranges?: Readonly<Record<string, RichTextRangeDeclaration>>;
    /** A rich text's line values, by name. */
    readonly lines?: Readonly<Record<string, RichTextValueDeclaration>>;
    /** A rich text's embedded values, by name. */
    readonly embeds?: Readonly<Record<string, RichTextValueDeclaration>>;
  };
  /** Every segment of the path is required, so the field is in every document. */
  readonly required: boolean;
  /** The object holding the field requires it, so the field is present whenever that object is. */
  readonly requiredInParent: boolean;
  readonly conflict: CollaborationConflictPolicy;
  /** The kinds of writer whose changes are judged by another policy than `conflict`. */
  readonly writers?: Readonly<Partial<Record<CollaborationWriterKind, CollaborationWriterPolicy>>>;
}

export interface CollaborationEntityPlan<
  TProjection extends string = string,
  TMutation extends string = string
> {
  readonly schemaVersion: number;
  readonly authoringState: {
    readonly projection: TProjection;
    readonly importMutation: TMutation;
    /** The resource id of the entity's one document; a subscription then names none. */
    readonly document?: string;
    /** The subscription parameters that choose the store keeping the document. */
    readonly storeParams?: readonly string[];
  };
  readonly rootContainer: string;
  /** Keyed by path. */
  readonly fields: Readonly<Record<string, CollaborationFieldPlan>>;
}

/**
 * A collaborative document as a replica holds it: `TDocument`, the entity's
 * generated document type, with the member at each dotted path of `TPath`
 * optional. A `*` segment stands for every item of an array. Generated
 * bindings name, for each entity, the paths at which a replica may leave out
 * a member its schema requires.
 */
export type CollaborationReplicaDocument<TDocument, TPath extends string = never> =
  [TPath] extends [never]
    ? TDocument
    : TDocument extends readonly (infer TItem)[]
      ? CollaborationReplicaDocument<TItem, PathTail<TPath, "*">>[]
      : TDocument extends object
        ? MembersOptionalAt<TDocument, TPath>
        : TDocument;

/** The rest of each path of `TPath` whose first segment is `THead`. */
type PathTail<TPath extends string, THead extends string> =
  TPath extends `${THead}.${infer TTail}` ? TTail : never;

/** `TDocument` with each member `TPath` names optional, and each member's own paths applied to it. */
type MembersOptionalAt<TDocument, TPath extends string> = Flattened<{
  [TKey in keyof TDocument as TKey extends TPath ? never : TKey]:
    CollaborationReplicaDocument<TDocument[TKey], PathTail<TPath, TKey & string>>;
} & {
  [TKey in keyof TDocument as TKey extends TPath ? TKey : never]?:
    CollaborationReplicaDocument<TDocument[TKey], PathTail<TPath, TKey & string>>;
}>;

/** An intersection of object types as one object type. */
type Flattened<T> = { [TKey in keyof T]: T[TKey] };

/** The paths of a plan's declared text fields. */
export type CollaborationPlanTextFieldPath<TPlan extends CollaborationEntityPlan> = {
  [TPath in keyof TPlan["fields"] & string]: TPlan["fields"][TPath] extends {
    readonly storage: { readonly kind: "text" };
  }
    ? TPath
    : never;
}[keyof TPlan["fields"] & string];

/** What stands for each character of an identity that is not the identity's own in a container's name. */
const IDENTITY_ESCAPES: Readonly<Record<string, string>> = {
  "%": "%25",
  ".": "%2E",
  "/": "%2F",
  "\u0000": "%00"
};

/**
 * The container `template` names for `identities`. A template is segments joined by `.`, and a
 * segment written `{variable}` stands for the identity `identities` holds for that variable. An
 * identity is written escaped, so the container of one item is the container of no other item,
 * whatever the two identities hold: `%` and two hexadecimal digits stand for the `.` that
 * separates segments, the `/` and the NUL that no container's name holds, and `%`.
 */
export function resolveCollaborationContainer(
  template: string,
  identities: Readonly<Record<string, string>>
): string {
  return template
    .split(".")
    .map((segment) => {
      if (!/[{}]/.test(segment)) {
        return segment;
      }
      const variable = /^\{([^{}]*)\}$/.exec(segment)?.[1];
      if (variable === undefined) {
        throw new Error(
          `A placeholder fills a whole segment of collaboration container ${JSON.stringify(template)}.`
        );
      }
      const value = identities[variable];
      if (value === undefined || value.length === 0) {
        throw new Error(
          `Missing collaboration identity ${JSON.stringify(variable)} for ${JSON.stringify(template)}.`
        );
      }
      return value.replace(/[%./\u0000]/g, (character) => IDENTITY_ESCAPES[character]!);
    })
    .join(".");
}

/** How a client folds one projection's patches into its last snapshot. */
export type ProjectionCompositionPlan<TEntity extends string = string> =
  | {
    readonly strategy: "keyedCollection";
    readonly collectionField: string;
    readonly itemField: string;
    readonly itemIdentityField: string;
    readonly patchIdentityField: string;
    readonly dependsOn: readonly TEntity[];
  }
  | {
    readonly strategy: "sequencedText";
    readonly collectionField: string;
    readonly itemIdentityField: string;
    readonly patchIdentityField: string;
    readonly snapshotOutputField: string;
    readonly sequenceField: string;
    readonly textField: string;
    readonly patchOutputField: string;
    readonly deltaTextField: string;
    readonly dependsOn: readonly TEntity[];
  }
  | {
    readonly strategy: "replaceOrRemove";
    readonly updateField?: string;
    readonly updatesField?: string;
    readonly snapshotMode: "patch" | "field";
    readonly snapshotField?: string;
    readonly snapshotOmitFields?: readonly string[];
    readonly removeMode: "nullSnapshot" | "nullField";
    readonly removeField?: string;
    readonly dependsOn: readonly TEntity[];
  }
  | {
    readonly strategy: "replace";
    readonly snapshotMode: "patch" | "field";
    readonly snapshotField?: string;
    readonly snapshotOmitFields?: readonly string[];
    readonly dependsOn: readonly TEntity[];
  }
  | {
    readonly strategy: "reset";
    readonly dependsOn: readonly TEntity[];
  };

export type ProjectionCompositionPlans<
  TProjection extends string = string,
  TEntity extends string = string
> = { readonly [K in TProjection]: ProjectionCompositionPlan<TEntity> };

export type AuthoringPolicyKind =
  | "optimisticDocument"
  | "collaborative"
  | "commandOwned"
  | "readOnly";

export interface AuthoringPlan<TMutation extends string = string> {
  readonly kind: AuthoringPolicyKind;
  readonly schemaVersion: number;
  readonly revision:
    | { readonly kind: "contentHash"; readonly field: string }
    | { readonly kind: "replica" };
  readonly mutations: readonly TMutation[];
  readonly planningMutations: readonly TMutation[];
}
