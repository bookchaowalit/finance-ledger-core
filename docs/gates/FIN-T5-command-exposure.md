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
| Durable idempotency | [Section 2](#2-durable-idempotency) | I1-I8 |
| Audit | [Section 3](#3-audit) | U1-U6 |
| Rollback | [Section 4](#4-rollback) | R1-R6 |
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
4. The idempotency key is hashed as received and looked up, before any format
   check. If a record exists, the request follows the replay rules in section 2
   and skips step 5.
5. Kernel parses the envelope, key and summary with the current rules. A claim
   entry is written to the audit journal (section 3). Then one store
   transaction: claim the key, compute the preview, save the response,
   append the audit event, commit. If another request claimed the key first,
   go back to step 4.
6. The audit event is also in the audit journal (section 3). Only then is the
   response returned.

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
| `key_hash` | SHA-256 of the key bytes as received; `IdempotencyKey::new` must accept a new key before it is claimed; the raw key is not stored |
| `fingerprint`, `fingerprint_version`, `hmac_key_id` | HMAC-SHA-256 of the validated request; keyed because finance totals are guessable from a plain hash |
| `response` | the exact preview JSON that was returned |
| `created_at`, `expires_at` | time set by the store |

- **Fingerprint input.** A versioned encoding of the command id and every
  `FinanceV1Summary` field, with amounts as currency plus minor units and lists
  in received order. This matches the equality `CommandExecutor` uses today:
  `1000` and `1000.00` THB are the same request, and reordered groups are not.
- **A record is compared under its own rules.** `fingerprint_version` names the
  validation rules (key format included) and the encoding together. For an existing record, the
  adapter validates the request and computes the fingerprint with that version,
  not the current one, so a stricter new kernel cannot reject a valid replay.
  Each version stays available until every unexpired record that names it has
  expired. If the version is unknown, for example after a revert, the request
  is refused and never run as new.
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
| I5 | Process killed between claim and commit, then retried | no partial record; the retry succeeds; after the claim time limit the killed attempt has one `error` event with its `request_id`. A request stalled past the limit while the recovery job runs ends with one outcome, the same in store and journal; journal retention keeps a claim entry that has no event, even with no backup left that needs it |
| I6 | Store unavailable | refused; no response without a record |
| I7 | Expired key reused; record compared after HMAC rotation | expired key refused; unexpired replay still works |
| I8 | Key claimed under rules version N; then version N+1, which rejects that input, is deployed and the same request is sent; repeated with an N+1 that rejects only the key format | stored response returned, same bytes; changed input still conflicts; a new claim with that input or key format is rejected |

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
| `key_hash` | same value as section 2, when a key was present |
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
- **Audit journal.** Every event is also written to a durable, append-only
  journal that does not share storage or backups with the main store. The
  journal numbers its entries without gaps, so a missing entry is visible. A
  preview is returned only after the journal confirms the write.
- **Claim entry.** Before the store transaction commits a claim, the journal
  confirms an entry with `tenant_id`, `principal_id`, `command`, `key_hash`,
  time, `request_id`, `event_id`, `adapter_version` and `kernel_version`. So no
  claim exists in the store without a journal entry. An entry whose transaction
  then failed does not block the key: in normal running the store decides, and
  the retry proceeds.
- **Claim time limit.** The store refuses to commit a claim later than a fixed
  limit after the time in its claim entry.
- **Interrupted attempts.** The one event of an attempt that wrote a claim entry
  uses that entry's `event_id`, whatever the outcome. The store alone decides
  which outcome that is: the request and the recovery job each insert the event
  in a store transaction, the first insert wins, and the journal gets a copy of
  the winner. A request that loses returns no preview. Such an attempt never
  writes its event to the journal first, even when the store is down.
- **Recovery job.** It runs once the limit has passed, while the store and the
  journal are both up and after journal events have been imported. A claim entry
  whose `event_id` has no event gets one built from the entry, with outcome
  `error`, reason code `interrupted`, and empty `write_effects` and
  `ledger_mutation`. The job also copies to the journal every store event that is
  missing there, unchanged and with the same `event_id`, for example after a
  process stopped between the commit and the copy. A process killed before
  it wrote any claim entry or event returned nothing and claimed no key, but its
  attempt has no event: this is a known audit gap.
- **Journal high-water mark.** The latest confirmed sequence number is stored
  apart from both the journal and the main store, and it is updated before the
  store commits a claim and before a preview is returned. It shows when the end
  of the journal is missing, which gap-free numbers alone cannot. If it cannot
  be updated, the journal counts as down.
- If the main store is down, the request is refused, and the event of a request
  with no claim entry is kept in the journal. When the store returns, journal events are imported. `event_id` is
  unique in both places, so a repeated import adds nothing.
- If the journal is down, no key is claimed and no preview is returned. Events already committed to
  the store are copied to the journal when it returns, and a retry then replays
  the stored response. Refusal events go to the store.
- If both are down, the adapter stops accepting requests and raises an alert.
  A request already in progress gets no preview. Its event may be lost, so the
  outage is recorded as a known audit gap.
- The adapter's store role may insert audit events but not update or delete
  them. Retention deletion uses a separate role.
- `principal_id` is personal data: it needs a retention period, a named person
  who may read it and a deletion process (section 5).

Evidence required:

| ID | Test on the adapter | Expected result |
|---|---|---|
| U1 | One request per outcome | exactly one event each, with the right `reason_code` |
| U2 | Marker values in the token, key, amounts, `period`, invoice status and an unknown field name, on success and failure paths | no marker in audit, logs, traces or error reports |
| U3 | Audit write to the main store fails during a preview | no preview returned; no idempotency record left |
| U4 | Adapter role tries to update and delete an event | the store refuses both |
| U5 | Rebuild one request's history from `request_id` | caller, command, outcome and versions are all known |
| U6 | Main store down while requests are denied and rejected, adapter restarted, store restored, import run twice; then repeat with the journal down, and with both down | one event per handled request and no duplicates; no preview without a journal event; with both down, new requests are not accepted and the gap is recorded |

## 4. Rollback

While the command is preview-only, rollback never repairs finance data, because
none was changed. Steps, in order:

1. **Stop.** Turn the enable switch off. This works without a deploy and refuses
   commands before authentication. `finance.v1` reads are separate and keep
   working.
2. **Revoke.** Remove the command grants, and the signing or HMAC key if one
   leaked.
3. **Revert.** Deploy the previous adapter version. Store changes are
   additive, so the previous version still runs on the current schema.
4. **Keep the evidence.** Do not delete audit events or idempotency records.
   This differs from the local harness, whose state file is disposable.
5. **Check.** Commands are refused, reads work, and no finance record changed.
   Record the time, the person and the versions.

A restored backup can miss the newest idempotency records, so an old key could
run again. Recording the lost time range does not prevent that. After any
restore, commands stay off until this is done:

1. Import the missing audit events from the journal.
2. For every claim entry that has no record, create a tombstone
   from `tenant_id`, `principal_id`, `command` and `key_hash`. The response
   cannot be rebuilt, so that key is refused and the caller must use a new one.
3. Expire restored records whose `expires_at` has passed, keeping their
   tombstones.
4. Check that the journal has no gap from one claim time limit before the
   backup started and reaches the
   high-water mark, and that every claim entry has a record or a tombstone. If
   any check fails, or the mark is missing, commands stay off.

This works because a claim is committed only after its journal entry and the
high-water mark are confirmed. A claim that never returned a result may also
become a tombstone; refusing it is the safe side.

**Journal retention** is counted from the backups, not from the age of the
entry alone. A claim can commit after a backup starts even though its entry is
older than that backup. So a claim entry is removed only when both are true: no
backup that started before the entry's time plus the claim time limit may still
be restored, and the event for its `event_id` is confirmed in both the store and
the journal. Age alone never removes it, for example after a long store outage.
No journal entry of any kind is removed if it was written later than one claim
time limit before the start of the oldest backup that may be restored, because
the gap check reads that whole range. This holds whatever the audit retention
period is.

Evidence required:

| ID | Drill, run in a non-production environment | Expected result |
|---|---|---|
| R1 | Enable switch turned off under load | all new commands refused within the agreed time; reads unaffected |
| R2 | Previous version deployed on the current schema | starts; replays under rules it knows still work; records with newer rules are refused, not run again |
| R3 | Store restored from backup | measured recovery time and lost range; every claimed key since the backup has a record or a tombstone before commands are enabled; they stay off in each of these cases: a middle journal entry removed, the last entry removed, the mark missing |
| R4 | Finance data compared before and after R1-R3 and R6 | identical |
| R5 | Someone other than the author follows the written runbook | completed, with dated output attached |
| R6 | After R3, replay a key claimed after the backup, one that had already expired, one whose claim was committed just before the store was lost and never returned a result, and one whose claim entry is older than the backup but committed after it started, with journal retention run while that backup is still restorable | all refused; kernel not called; no new preview |

## 5. Owner approval

| ID | Evidence |
|---|---|
| O1 | A dated decision record, signed by the accountable owner, that links the passing result of every item A1-R6 for one named adapter version and one command id |
| O2 | The decisions below, recorded with their values |

Decisions only the owner can make. None has been made:

1. Which repository and runtime host the adapter, and which token issuer it
   trusts (depends on BOO-140, items 1 and 5).
2. Who may hold the grant for `finance.reconciliation.preview`.
3. Longest acceptable time for a grant revocation and for the enable switch to
   take effect.
4. Retention for stored responses, key tombstones, audit events and the
   journal, including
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
