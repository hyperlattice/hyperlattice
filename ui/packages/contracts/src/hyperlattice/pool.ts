/**
 * Skills and themes that people offer to those they are linked with. A skill can hold scripts that
 * an agent runs, so nothing is added or replaced before its reader has seen all of it.
 */
import * as Schema from "effect/Schema";

export const POOL_PATH = "/api/hyperlattice/pool";
export const POOL_MAX_FILES = 200;
export const POOL_MAX_BYTES = 2 * 1024 * 1024;

/** Also a folder's name, so it is strict. */
export const PoolName = Schema.String.check(Schema.isPattern(/^[a-z0-9][a-z0-9_-]{0,63}$/i)).pipe(
  Schema.brand("PoolName"),
);
export type PoolName = typeof PoolName.Type;

/** SHA-256 of the JSON array of {path, content} files, sorted by path in UTF-16 order. */
export const PoolDigest = Schema.String.check(Schema.isPattern(/^[0-9a-f]{64}$/)).pipe(
  Schema.brand("PoolDigest"),
);
export type PoolDigest = typeof PoolDigest.Type;

export const PoolFile = Schema.Struct({
  /** Relative to the skill's folder, with `/` between parts. */
  path: Schema.String.check(Schema.isMaxLength(240)),
  /** Base64. */
  content: Schema.String,
});
export type PoolFile = typeof PoolFile.Type;

export const PoolSkillSummary = Schema.Struct({
  name: PoolName,
  description: Schema.String,
  digest: PoolDigest,
  files: Schema.Int,
  bytes: Schema.Int,
});
export type PoolSkillSummary = typeof PoolSkillSummary.Type;

export const PoolSkill = Schema.Struct({
  name: PoolName,
  digest: PoolDigest,
  files: Schema.Array(PoolFile),
});
export type PoolSkill = typeof PoolSkill.Type;

/** A theme file without its CSS, which could hide or fake parts of the interface. */
export const PoolTheme = Schema.Struct({
  id: Schema.String.check(Schema.isMaxLength(48)),
  name: Schema.String.check(Schema.isMaxLength(48)),
  file: Schema.Json,
});
export type PoolTheme = typeof PoolTheme.Type;

/** `GET /`: what this device offers. Linked people can read it too. */
export const PoolOffer = Schema.Struct({
  skills: Schema.Array(PoolSkillSummary),
  themes: Schema.Array(PoolTheme),
});
export type PoolOffer = typeof PoolOffer.Type;

/** `GET /mine`, for the owner: every skill in their agents' own folders. */
export const PoolMine = Schema.Struct({
  skills: Schema.Array(
    Schema.Struct({
      ...PoolSkillSummary.fields,
      offered: Schema.Boolean,
      /** Set for a skill that was added from someone's pool: what it was then. */
      added: Schema.NullOr(Schema.Struct({ from: Schema.String, digest: PoolDigest })),
      /** Why it can't be offered, such as a file that looks like a secret. */
      problem: Schema.NullOr(Schema.String),
    }),
  ),
  themes: Schema.Array(PoolTheme),
});
export type PoolMine = typeof PoolMine.Type;

/** `POST /offer`, for the owner: replaces what is offered, pinning only reviewed versions. */
export const PoolOfferInput = Schema.Struct({
  skills: Schema.Array(Schema.Struct({ name: PoolName, digest: PoolDigest })),
  themes: Schema.Array(PoolTheme),
});
export type PoolOfferInput = typeof PoolOfferInput.Type;

/** `GET /skill?name=`: all of an offered skill, for the owner also one that is not offered. */

/** `POST /add`, for the owner: puts a skill that they have read in their agents' folders. */
export const PoolAddInput = Schema.Struct({
  skill: PoolSkill,
  from: Schema.String.check(Schema.isMaxLength(200)),
  /** The digest of the skill of that name to replace. Refused if it is another one by now. */
  replaces: Schema.NullOr(PoolDigest),
});
export type PoolAddInput = typeof PoolAddInput.Type;

export const PoolError = Schema.Struct({ message: Schema.String });
export type PoolError = typeof PoolError.Type;
