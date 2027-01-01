# FIN-T5: command exposure gate (auth, idempotency, audit, rollback)

Status: **design only. PROPOSED, NOT ACCEPTED.** Nothing in this document is
implemented. It adds no route, store, token check or dependency, and it does
not approve hosting a command. `finance.reconciliation.preview` stays a local,
preview-only pilot.

## Gate

Slice 3 gate, verbatim from `bookchaowalit/architecture-docs`
`systems/architecture/finance-platform-migration-plan.md` (front matter
`updated: 2026-09-08`, section "Subsequent slices"):

> Command-scoped auth, durable idempotency, audit, rollback, and owner approval before hosted exposure

The same plan, section "Third migration slice", adds the detail:

> Promotion to an API route remains blocked until a command-scoped auth policy, durable unique idempotency record, redacted audit event, rollback procedure, and accountable owner approval are explicitly implemented and reviewed.

| Gate item | Design | Evidence to pass |
|---|---|---|
| Command-scoped auth | [Section 1](#1-command-scoped-auth) | A1-A6 |
| Durable idempotency | [Section 2](#2-durable-idempotency) | I1-I7 |
| Audit | [Section 3](#3-audit) | U1-U5 |
| Rollback | [Section 4](#4-rollback) | R1-R5 |
| Owner approval | [Section 5](#5-owner-approval) | O1-O2 |

## What exists today

| Control | In this repository | Not enough for hosting because |
|---|---|---|
| Opt-in flag | `feature_flag_enabled` (`src/command.rs`), default off | it identifies no caller |
| Command allowlist | `CommandEnvelope::from_json` accepts one command id and no unknown fields | it checks the request, not who sent it |
| Idempotency | `CommandExecutor` keeps a `HashMap` in memory | it is lost on exit, not shared between workers and not separated by caller |
| Preview only | `write_effects: false`, `ledger_mutation: false` | nothing missing: this must stay true |
| Auth, audit, durable store | none | the kernel must not own them (`tests/kernel_purity_test.rs`) |

The migration plan also describes a local harness in the former root repository
(`finance:command` scope, hashed key and fingerprint, redacted audit in an
isolated SQLite file). The plan itself says that evidence does not satisfy this
gate. The harness is not in this repository and was not run for this document.

## Where the controls live

All controls below belong to a future **command adapter**, a separate service
that calls the kernel. The kernel keeps its current role: parse the envelope,
validate the summary and compute the preview. The adapter's repository is not
decided. The `book-finance-api` facade proposed in
[BOO-140](BOO-140-finance-api-boundary.md) is `GET` only, so it cannot host a
command unless the owner changes that proposal.

The adapter handles each request in this order. Every step fails closed:

1. The command enable switch is on (it defaults to off).
2. Request size is within the limit, checked before parsing.
3. Caller is authenticated, then authorized for this one command.
4. Kernel parses the envelope and the summary.
5. One store transaction: claim the idempotency key, compute the preview, save
   the response, append the audit event, commit.
6. Response is returned only after the commit.

Authorization runs before the idempotency lookup, so a caller whose grant was
revoked cannot read a stored response by replaying its key.

## 1. Command-scoped auth

- **Two checks, both required.** The token carries the exact scope
  `finance:command`, and the caller holds a grant for the exact command id
  (`finance.reconciliation.preview`). No wildcard, prefix or role-name match.
  A new command starts with no grants.
- **Read is not command.** `finance:read` never permits a command, and
  `finance:command` never permits a read endpoint.
- **Token checks.** Signature with a pinned algorithm, issuer, an audience
  specific to the command adapter, and expiry. A shared static bearer such as
  `CRM_API_TOKEN` is not accepted, because it cannot name the caller.
- **Identity comes from the token.** Tenant and principal are never read from
  the envelope, which already rejects unknown fields.
- **The adapter fixes the command.** It authorizes one known command id and
  rejects an envelope that names another one.
- **No decision means no.** If the grant service is unreachable, the command is
  denied. A cached grant may not outlive the revocation time the owner accepts
  (section 5).
- **The summary is caller input.** Being authorized does not make the numbers
  true. A preview proves the input is consistent, not that it matches the
  ledger. Any later command with an effect must load its own data server-side.

Evidence required:

| ID | Test on the adapter | Expected result |
|---|---|---|
| A1 | No token, bad signature, other algorithm, wrong issuer, wrong audience, expired | denied; kernel not called |
| A2 | Valid token with only `finance:read` | denied |
| A3 | `finance:command` without the grant for this command id | denied |
| A4 | Grant revoked, then a replay of a key that succeeded before | denied; stored response not returned |
| A5 | Grant service down | denied |
| A6 | Tenant or principal placed in the envelope | `InvalidEnvelope` |

## 2. Durable idempotency

One record per claimed key, in a store that all workers share:

| Field | Rule |
|---|---|
| `tenant_id`, `principal_id`, `command`, `key_hash` | unique together, enforced by the store and not by a read-then-write check |
| `key_hash` | SHA-256 of the key after `IdempotencyKey::new` accepts it; the raw key is not stored |
| `fingerprint`, `fingerprint_version`, `hmac_key_id` | HMAC-SHA-256 of the validated request; keyed because finance totals are guessable from a plain hash |
| `response` | the exact preview JSON that was returned |
| `created_at`, `expires_at` | time set by the store |

- **Fingerprint input.** A versioned encoding of the command id and every
  `FinanceV1Summary` field, with amounts as currency plus minor units and lists
  in received order. This matches the equality `CommandExecutor` uses today:
  `1000` and `1000.00` THB are the same request, and reordered groups are not.
- **Same key, same fingerprint:** return the stored response. Do not compute it
  again, even after a kernel upgrade.
- **Same key, different fingerprint:** `IdempotencyConflict`. The stored
  response and the earlier input are not revealed.
- **Two requests at once:** the unique constraint lets one claim win. The other
  waits for that commit and then follows one of the two rules above.
- **Crash before commit:** nothing was saved, so a retry runs normally. No
  "in progress" state is needed while the command has no external effect.
- **Rejected input** does not claim a key. The caller may correct it and retry.
- **Expiry.** When `expires_at` passes, the response is deleted but the unique
  fields stay as a tombstone. Reusing that key is refused, never run again.
- **HMAC key rotation.** An old key stays available for comparison until every
  unexpired record that names it has expired.
- **Store down:** refuse. Never fall back to the in-memory map.
  `CommandExecutor` is created per request, so its `HashMap` decides nothing.

Evidence required:

| ID | Test on the adapter | Expected result |
|---|---|---|
| I1 | Same request again after every worker restarts | same response bytes; one record |
| I2 | Same key and input sent in parallel to at least two workers | one record; all responses equal |
| I3 | Same key, one amount changed | `IdempotencyConflict`; first record unchanged |
| I4 | Same key from another principal and another tenant | independent records; nothing leaks |
| I5 | Process killed between claim and commit, then retried | no partial record; the retry succeeds |
| I6 | Store unavailable | refused; no response without a record |
| I7 | Expired key reused; record compared after HMAC rotation | expired key refused; unexpired replay still works |

## 3. Audit

One event for every attempt, including denied ones. The event is an allowlist:
a field not listed here is not written.

| Field | Content |
|---|---|
| `event_id`, `occurred_at`, `request_id` | generated by the adapter, not copied from the caller |
| `tenant_id`, `principal_id` | from the verified token; empty when authentication failed |
| `command` | the known command id, otherwise `unsupported` |
| `outcome` | `previewed`, `replayed`, `conflict`, `rejected`, `denied`, `disabled` or `error` |
| `reason_code` | fixed code, for example one per `CommandError` variant |
| `key_hash` | same value as section 2, when the key was valid |
| `adapter_version`, `kernel_version` | released versions |
| `write_effects`, `ledger_mutation` | copied from the preview |

Never written: tokens, the raw key, the envelope, the summary, amounts,
`period`, invoice status, or error text. Three details in today's code make
this rule necessary:

- `ShadowError` messages contain amounts for net and total mismatches, and JSON
  errors can repeat caller field names. `CommandError` hides them in its own
  message but exposes them through `source()` and `{:?}`. Log the reason code,
  never the error chain.
- `CommandEnvelope` derives `Debug` and prints the whole summary.
- `period` and invoice status are free text from the caller. The kernel does
  not check that `period` is `YYYY-MM`.

Writing rules:

- `previewed`, `replayed` and `conflict` events commit in the same transaction
  as the idempotency step. If the event cannot be written, no preview is
  returned.
- Other outcomes are appended separately. If that write fails, the request is
  still refused and an alert is raised.
- The adapter's store role may insert audit events but not update or delete
  them. Retention deletion uses a separate role.
- `principal_id` is personal data: it needs a retention period, a named person
  who may read it and a deletion process (section 5).

Evidence required:

| ID | Test on the adapter | Expected result |
|---|---|---|
| U1 | One request per outcome | exactly one event each, with the right `reason_code` |
| U2 | Marker values in the token, key, amounts, `period`, invoice status and an unknown field name, on success and failure paths | no marker in audit, logs, traces or error reports |
| U3 | Audit write fails during a preview | no preview returned; no idempotency record left |
| U4 | Adapter role tries to update and delete an event | the store refuses both |
| U5 | Rebuild one request's history from `request_id` | caller, command, outcome and versions are all known |

## 4. Rollback

While the command is preview-only, rollback never repairs finance data, because
none was changed. Steps, in order:

1. **Stop.** Turn the enable switch off. This works without a deploy and refuses commands before authentication. `finance.v1` reads are
   separate and keep working.
2. **Revoke.** Remove the command grants, and the signing or HMAC key if one
   leaked.
3. **Revert.** Deploy the previous adapter version. Store changes are
   additive, so the previous version still runs on the current schema.
4. **Keep the evidence.** Do not delete audit events or idempotency records.
   This differs from the local harness, whose state file is disposable.
5. **Check.** Commands are refused, reads work, and no finance record changed.
   Record the time, the person and the versions.

A restored backup can miss the newest idempotency records, so an old key could
run again. That is harmless for a preview. After any restore, commands stay off
until the lost time range is known and recorded.

Evidence required:

| ID | Drill, run in a non-production environment | Expected result |
|---|---|---|
| R1 | Enable switch turned off under load | all new commands refused within the agreed time; reads unaffected |
| R2 | Previous version deployed on the current schema | starts; replays of existing keys still work |
| R3 | Store restored from backup | measured recovery time and lost range; commands off until signed |
| R4 | Finance data compared before and after R1-R3 | identical |
| R5 | Someone other than the author follows the written runbook | completed, with dated output attached |

## 5. Owner approval

| ID | Evidence |
|---|---|
| O1 | A dated decision record, signed by the accountable owner, that links the passing result of every item A1-R5 for one named adapter version and one command id |
| O2 | The decisions below, recorded with their values |

Decisions only the owner can make. None has been made:

1. Which repository and runtime host the adapter, and which token issuer it
   trusts (depends on BOO-140, items 1 and 5).
2. Who may hold the grant for `finance.reconciliation.preview`.
3. Longest acceptable time for a grant revocation and for the enable switch to
   take effect.
4. Retention for stored responses, key tombstones and audit events, including
   how they answer a personal data deletion request.
5. Who is on call, who reads the audit, and who reports an incident.

Approval covers that version and command only. A new command, or any change that
makes `write_effects` or `ledger_mutation` true, is outside this design. The
migration plan requires a new decision record for it, covering authorization,
idempotency, audit, backup and restore, and human approval.

## Gate result today

**Not passed.** No item from A1 to O2 has evidence, because no adapter exists.
Hosted exposure stays blocked. A design review of this document does not change
that result.
