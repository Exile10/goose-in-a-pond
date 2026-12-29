# PAI-1 — Identity and hard profile boundaries

Requirement: *hard profile boundaries.* Part of the
[Personal Agentic Intelligence programme](../personal-agentic-intelligence.md).
Prerequisites: none — this is the substrate everything else personal stands on.

Verified against code 2026-08-03.

> Status (2026-11-02): P1-P10 are landed and the phase stamps below hold against the code. The
> `giap-memory` tools and the two session read routes now follow the speaker (section 4d). Open
> outside the phase list: `language` is collected at onboarding but never written to
> `profiles.preferences` (section 4b), and what sections 4f and 4g still list. The conversation list
> and the chat routes were closed 2026-11-05 (section 4f); what one member may change of another's,
> 2026-12-22 (sections 4g and 4h). **2026-12-23:** sections 4i to 4k and 4o are done here, 4l and 4m
> are on branches of their own, and what needs a decision is in one list, section 4n.
> **2026-12-24:** a guest is not shown the home (section 4p). **2026-12-27:** nor what the household wrote
> and set up.
> Programme summary: [checklist section 0](./00-checklist.md).

---

## 1. What is true today

### 1.1 The type exists and does almost nothing

`Profile` — `crates/pond-core/src/user_data/domain/profile.rs` — six fields (I miscounted this as
five originally; the quoted block below has always shown six):

```rust
pub struct Profile {
    pub id: String,
    pub display_name: String,
    pub avatar_emoji: String,
    pub preferences: HashMap<String, String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}
```

No role, no PIN, no auth binding. The doc comment calls it "a household member". Port at
`user_data/ports/profile.rs:9-19`, adapter `pond-infra/src/sqlite_profile.rs`, table from
`migrations/system/0003_profiles.sql`. REST at `routes.rs:102-103,165-166` — note `POST /profiles`
and `PATCH /profiles/{id}` are on the **public** allowlist (`middleware/mod.rs:193,199-200`) for
onboarding.

### 1.2 Memory is one global pool

`MemoryFragment.profile_id: Option<String>` exists (`user_data/domain/memory.rs:100-101`) and
`sqlite_memory.rs:45,109,192-198` genuinely branches on it. Every production caller passes `None`:

| Call site | Function |
|---|---|
| `pond-adapters-goose/src/goose_agent.rs:1643` | `search_similar(&query_vector, None, limit)` |
| `pond-adapters-goose/src/goose_agent.rs:1674` | `search_by_content(&keywords, None, limit)` |
| `pond-adapters-goose/src/goose_agent.rs:2109` | `search_recent(None, limit)` |
| `pond-mcp-server/src/memory.rs:100,133,372,443` | recall / list / forget paths |
| `pond-mcp-server/src/memory.rs:292` | writes fragments with `profile_id: None` |
| `pond-core/src/user_data/services/memory_extraction.rs:84,206` | dedup window and semantic neighbours |

So the column is a schema that has never been used. Every household member's memories are visible
to every other one, and extraction attributes nothing.

### 1.3 Sessions have no owner — but the column has been there all along

*(Corrected 2026-08-04, while implementing P2. The original claim below was "there is no
`profile_id`", which is wrong, and wrong in a way that matters.)*

`Session` — the domain struct — was `id`, `title`, two token counters, `model_name`, `created_at`,
`updated_at`. No `profile_id` **field**.

The **column**, however, has existed since `0003_profiles.sql`, which created the `profiles` table
and bolted `profile_id TEXT REFERENCES profiles(id)` onto `sessions` in the same file. The domain
type never mapped it and `sqlite_session_storage.rs` never selected or wrote it. It was a **dead
column** for thirty-four migrations.

That is the same shape as the two other findings in this document — `memory.profile_id` written as
`None` at every call site, and an identification endpoint whose output nothing reads. The schema
keeps anticipating identity and the code never arrives. It also means P2 is smaller than specified:
wiring, not a column addition.

**And it carried a live trap.** The column was declared with no `ON DELETE` action, which SQLite
reads as `NO ACTION`, while `Database::init` sets `PRAGMA foreign_keys = ON`. Harmless only while
the column stayed NULL — the moment anything writes it, `DELETE FROM profiles WHERE id = ?` starts
failing for any member who has ever spoken to the pond. Wiring the dead column without noticing this
would have broken member deletion. See 3.2 for the fix.

### 1.4 The identification endpoint writes to a map nobody reads

*(FIXED 2026-08-04 by P2. Kept, because the shape of the mistake is the point.)*

`POST /sessions/{id}/identify-user` and `GET|DELETE /sessions/{id}/user` wrote into
`AppState.session_user_bindings: Arc<RwLock<HashMap<String, String>>>`. Grep showed the map touched
at exactly three places outside test fixtures — the three handlers themselves. **No chat, prompt,
memory or tool path consulted it**, and it was process-local, so it died on restart.

The endpoint therefore answered "who is in this session" with whatever it had last been told, by
itself, since the last reboot. It had one caller: the same map's setter.

P2 deletes the map and points all three handlers at `sessions.profile_id`. The binding is durable,
carries its provenance, and is readable by anything that can reach session storage — which is what
makes P3 able to consult it on the chat path. No consumer exists yet; the map's replacement being
persistent is not the same as it being *used*, and this document does not claim otherwise until P3
lands.

### 1.5 No profile reaches the model at all

*(Corrected 2026-08-04. The original claim -- that the primary member's context reaches the prompt
and other members' does not -- was too generous by one step.)*

`chat_stream_inner` does build a `ProfileContext { preferred_name, birthday, language,
atypical_speech }` from `settings.primary_profile_id`. It then binds the resulting prompt as
`let mut _system_prompt` -- underscore-prefixed, deliberately unused -- and `AgentRequest` has no
system-prompt field, so the agent builds its own. On the adapter side,
`build_prompt_partition(&settings, None, ...)` passes `None` for the profile, with a TODO saying to
wire it "when profile port is available".

So **nothing profile-derived reaches the model on either engine path.** The renderers are real, the
guard test `profile_context_goes_to_dynamic_suffix` is real, and neither is reachable from a live
turn. `build_system_prompt_from_template_with_profile` has zero call sites anywhere.

That makes P6 "wire it at all", not "switch its source".

**The placement invariant does hold**, which is the good news: profile context and memories both
ride the user message's `<system-context>` block, never the system prefix, so switching speakers
mid-session costs no re-prefill. One latent risk -- `atypical_speech` is injected into the Tera
context used to render the *static prefix*, so a template that ever wrote `{% if atypical_speech %}`
would bake one profile bit into `prefix_hash`. No template does today.

### 1.6 Face recognition is real; speaker identification is not

`pond-adapters-face-onnx` is a complete implementation — ArcFace-512 / MobileFaceNet-128 via `ort`,
SCRFD and UltraFace detectors, Umeyama alignment, and a Silent-Face MiniFASNet anti-spoofing
ensemble (`antispoof.rs`, `antispoof_onnx.rs`). Raw images are never retained; only float vectors
(`user_data/domain/face_recognition.rs:1-5,21-22`). Twelve REST routes at `routes.rs:279-296`,
per-profile thresholds in migration `0014`.

Speaker identification is designed in [data_pipeline.md, Biometric User Differentiation](../data_pipeline.md#biometric-user-differentiation) — `speaker_id.rs`,
a `speaker_embeddings` table, `diarization_logs`, `biometric_audit_log`, a
`pond-adapters-speaker-embed` crate. **None of it exists.** `delete_user_biometrics` already carries
a comment saying `voice_prints_deleted` "will be populated once Phase 1 lands" (`routes.rs:11207`).

### 1.7 The enforcement hook is already designed

`security/ports/policy.rs:38-111` defines eight scope constants — `MEMORY`, `SETTINGS`, `SECRETS`,
`PROFILE`, `SESSION`, `SCHEDULE`, `SENSOR`, `CAMERA` — plus
`Principal` / `PrincipalKind { Loopback, Token, Internal }`. This is the right shape and it is
inert (see [PAI-2](./02-privacy-and-security-guardrails.md)).

---

## 2. The gap

GIAP can tell you who is in front of the camera and cannot use that fact for anything. It stores a
`profile_id` on every memory and always writes `None`. It has an identification endpoint whose
output is discarded. The product claim "your household assistant" is currently "your household's
shared assistant, and everyone reads everyone's mail".

---

## 3. Design

### 3.1 `ProfileScope` — the unit of ownership

New in `pond-core/src/user_data/domain/profile.rs`:

```rust
/// Who a piece of data belongs to.
pub enum ProfileScope {
    /// One member. Only that member (and an explicitly authorised principal) may read it.
    Owner(String),
    /// Deliberately shared with the whole household — the shopping list, the thermostat.
    Household,
    /// An unidentified speaker. Readable by nobody; discarded on session end unless promoted.
    Guest,
}
```

Carried by memory fragments, sessions, drafts, schedules, notifications and (in
[PAI-8](./08-personal-context-streaming.md)) context items. `Household` is not "no owner" — it is a
positive assertion, which is what makes `NULL` meaning "unclassified legacy row" safe to treat
conservatively during backfill.

### 3.2 Sessions get an owner and a provenance

Migration `0037_session_identification.sql`. As landed — the `profile_id` line the original design
called for is **not** in it, because 1.3 explains the column already exists:

```sql
ALTER TABLE sessions ADD COLUMN identification_source TEXT;      -- paired_device | explicit | face | unknown
ALTER TABLE sessions ADD COLUMN identification_confidence REAL;  -- face matches only

CREATE TRIGGER IF NOT EXISTS trg_profiles_delete_releases_sessions
BEFORE DELETE ON profiles
BEGIN
    UPDATE sessions SET profile_id = NULL, identification_source = NULL,
                        identification_confidence = NULL
     WHERE profile_id = OLD.id;
END;
```

`identification_source` matters as much as `profile_id`. A session bound because a paired phone
presented that member's token is a much stronger claim than one bound by a 0.62-confidence face
match, and the policy layer must be able to tell them apart. This replaces
`AppState.session_user_bindings` entirely — the in-memory map is deleted, not wrapped.

Confidence is stored **only** for `face`. A paired-device binding is not "confidence 1.0" — it is a
different kind of claim, and giving it a number invites somebody to average the two.

**The trigger is not decoration.** It stands in for the `ON DELETE SET NULL` the original design
assumed it could declare, which SQLite will not let us add to an existing column without rebuilding
`sessions` — the hottest table in the database. A `BEFORE DELETE` trigger runs before the row is
removed, so nothing references the profile by the time the delete is applied, and the semantics are
identical. The session survives, stripped of its attribution; erasing the member's *content* is the
separate, deliberate cascade in P7.

Strength ordering is domain logic, not adapter logic: `SessionIdentity::supersedes` refuses to let a
weaker source take over a session a stronger one bound. The case it exists for is concrete — a
member's phone opens a session, then the room camera sees whoever walks past, and without the check
a face match silently overwrites a cryptographic binding with a probabilistic one about a different
person. Equal strength *does* supersede, so re-identification still works.

Resolution order when a turn arrives:

1. **Paired device** — the bearer token maps to a device, the device maps to a profile. Strongest.
2. **Explicit** — the user said "this is Liz" or picked a profile in the UI.
3. **Face** — a `FaceIdentification` above the per-profile threshold, anti-spoof passed, within a
   freshness window.
4. **Unknown** → `Guest`.

Rung 1's second hop — *device maps to a profile* — is `devices.profile_id`, added by P9 on
2026-08-10 and read through the `DeviceAttribution` port. The first hop, bearer token → device, has
always existed (`session_tokens.device_id`, and `Handshake::client_id_for_token` names the client).
**Neither hop is wired into a turn yet**; see P9's stamp, and the test that fails when that changes.

### 3.3 `Principal` carries the profile

`security/ports/policy.rs` — `Principal` gains `profile_id: Option<String>` and
`identification_source`. This is the single value every enforcement decision in PAI-2 keys on.

### 3.4 The hard boundary

The rule, stated once so every implementation can be checked against it:

> A read returns rows whose scope is `Owner(current)` or `Household`. A write is stamped
> `Owner(current)`, or `Household` only when the caller says so explicitly. Any access to
> `Owner(other)` is a `SecurityPolicy` decision that is **denied by default**.

Concretely, `MemoryRepository::search_*` stop taking `Option<&str>` and start taking a
`&ProfileScope` — so passing "everything" becomes a deliberate, greppable act rather than the path
of least resistance that produced the current `None` everywhere.

Cross-profile access is the **first production call site** for `SecurityPolicy::allow` and
`::audit`. That is deliberate: it gives the inert policy port a real, testable job with a clear
failure mode.

### 3.5 Guest degradation

An unidentified speaker gets: no personal memory injection, no personal-data tool groups (and a
`giap-memory` call that reaches one anyway is refused), no draft approval rights, and no ingested
context items. It still gets weather, time, device control and knowledge tools — the assistant
stays useful to a visitor without becoming a disclosure channel.

This is the behaviour that makes voice safe before speaker identification exists.

### 3.6 The prompt carries the current member, not the primary one

`ProfileContext` is built from the session's resolved profile. `settings.primary_profile_id` becomes
the fallback for `Household`-scope and unattributed contexts only.

**KV-prefix constraint:** profile context already rides the user message's `<system-context>` block,
not the system prefix — that placement is correct and must not change (see the programme's
invariant 1). Switching speakers mid-session therefore costs nothing in prefill.

### 3.7 Deletion actually deletes

`DELETE /users/{profile_id}` today clears biometrics only (`delete_user_biometrics` in `routes.rs`).
It must cascade memories, sessions, drafts, schedules and context items owned by that profile, and
report counts per category. `Household`-scoped data survives — deleting a member does not delete the
shopping list.

Most of the cascade already exists, found while implementing P1 and P2 rather than during the design
pass. Every `profile_id` foreign key in the schema, and what it does on delete:

| Table | Migration | On delete |
|---|---|---|
| `memory_fragments` | `0005` | `CASCADE` |
| `face_embeddings` | `0013` | `CASCADE` |
| `face_profile_thresholds` | `0014` | `CASCADE` |
| `sessions` | `0003` | **nothing declared** -- so `NO ACTION`, until `0037`'s trigger |

`sessions` was the only one of the four written without an action, which is exactly why it was the
one that would have broken. A member's memories, faces and thresholds already vanish with them; P7
has to *count* those, not delete them. The session releases to NULL instead, deliberately: a
conversation is not solely the speaker's, and P7's job there is to decide what of its content goes,
not whether the row does.

So P7 is narrower than written — drafts, schedules, and the per-category counts. But the audit above
is the part to keep: three of the four behaviours were decided years ago by migrations nobody
remembered writing, and the fourth was decided by omission.

### 3.8 Speaker identification: Voice Match gives context, never authority (2026-11-02)

Voice is a shared surface. Voice Match ([voice-match.md](../../voice-match.md)) names the speaker
of a room turn when their voice matches an enrolled member's prints: the session is marked
`identification_source = 'voice'`, ranked below `face`, and the turn runs at `Owner` scope with
that member's particulars and notes. That is all a voice match buys:

- `is_draft_decision_permitted` refuses an actor known only by voice, so a proposal is never
  decided on a voice match (`a_session_known_only_by_voice_never_decides_a_proposal`).
- Rides are confirmed only from the member's paired phone (`rides::member` reads the device,
  never a session), so a voice session cannot approve a ride offer.
- `claim_session_identity` never moves a session to another member, so a different voice's wake
  starts a session of its own, and so does an unrecognised voice after a member's turns.
- After a recognised wake, a follow-up in another enrolled member's voice is dropped; one Voice
  Match does not recognise continues the conversation, since 2026-12-29 without changing a setting
  (4r), and an unrecognised wake keeps every follow-up.

Without an enrolled member nothing changes: a voice session resolves to `Household` on a pond of
one and `Guest` otherwise.

---

## 4. Phases

- **P1 — LANDED 2026-08-04.** `ProfileScope` domain type; `MemoryRepository` signature change from
  `Option<&str>` to `&ProfileScope`; all current call sites pass `ProfileScope::Household` so
  behaviour is **byte-identical** on landing. This is the refactor that makes every later phase
  small.
- **P2 — LANDED 2026-08-04.** Migration `0037_session_identification.sql` (provenance columns and
  the delete trigger — `profile_id` was already there, see 1.3); `Session.profile_id`,
  `SessionIdentity`, `IdentificationSource`, and the two `SessionStorage` methods that read and
  write them; `AppState.session_user_bindings` deleted and its three handlers repointed at the
  column.

  P2 deliberately does **not** add a `SessionIdentity -> ProfileScope` conversion. Every session in
  every existing pond is unattributed, so such a method would have to answer "what scope is an
  unidentified session" today — and the only behaviour-preserving answer, `Household`, is precisely
  the scope-widening default invariant 2 calls a bug. That question belongs to P3, which decides it
  with the paired-device, explicit and face inputs in hand rather than from the stored row alone.
- **P3 — LANDED 2026-08-04.** Resolver in `user_data/services/identity_resolution.rs`; resolved once
  per turn at the API edge by `resolve_turn_scope` and carried on `AgentRequest.profile_scope` into
  the adapter, which uses it for all three memory searches. `PUT /sessions/{id}/user` added, so
  `Explicit` finally has a producer.

  **Resolved at the edge, carried down, never recomputed.** Two resolutions of one turn could
  disagree, and the one nearer the data would silently win. `AgentRequest` was the right channel —
  `voice_mode` and `canvas_mode` are the same pattern — and the field is non-optional in Rust with
  no `Default` on the struct, so all **twelve** construction sites had to state a scope. The
  compiler found one the recon pass had missed (`shared/services/delegation.rs`). Every failure in
  `resolve_turn_scope` narrows: a storage error reads as unidentified, a profile-count error assumes
  more than one member.

  **Deliberately not used:** the process-global `set_current_session_id` / `current_session_id` pair
  (`shared/services/egress.rs`). It is a `RwLock<String>`, not a task-local, and the SSE semaphore
  permits more than one concurrent stream — so extending it for identity would attribute one
  speaker's turn to another under load. That is precisely the failure this workstream exists to
  prevent.

  Original phase text, for the record:

- **P3 (as designed) — resolver LANDED 2026-08-04, wiring outstanding.** `user_data/services/identity_resolution.rs`
  holds the chain as one pure function with `ResolutionInputs` / `ResolvedIdentity`. No call site
  consumes it yet; threading it through `AgentRequest` into `ChatService` is the remaining half.

  **The strongest rung of the chain cannot be built.** Nothing in the schema links a paired device
  to a household member: `session_tokens` stores `device_id` and `client_id` and no profile, and
  neither do `push_tokens`, `pairing_codes` or `handshake_challenges`. The pairing flow never asks
  who is pairing. So `paired_device_profile` is an input the resolver honours and every caller feeds
  `None`.

  Deliberately **not** worked around. Falling back to `settings.primary_profile_id` would attribute
  every phone in the house to one person — the wrong-attribution failure this whole workstream
  exists to prevent, and worse than admitting we do not know. Capturing a member at pairing time is
  its own change, and it is also what [PAI-7](./07-proactive-intelligence.md) needs before it can
  address a notification to "that profile's devices"; that document assumes the link exists.

  > **The schema half is no longer true, 2026-08-10.** P9 below adds
  > `devices.profile_id` and `pairing_codes.profile_id` (migration 0043) and the
  > `DeviceAttribution` port that reads them, so the link now exists in storage. The
  > *behavioural* half of the paragraph above still stands exactly as written: no production
  > caller supplies `paired_device_profile`, because the handler that would capture the member
  > lives in `routes.rs`. Read P9's stamp before citing either half.

  **What an unidentified speaker resolves to.** `Household` while the pond has one member, `Guest`
  once it has more than one. This looks like a fudge and is not: `Household` and `Guest` differ only
  when there is somebody to be excluded from, so in a one-member pond they describe the same rows.
  Resolving to `Guest` unconditionally would make a working single-user assistant refuse to remember
  anything about its only user, which is a regression rather than a boundary. It does mean **adding
  a second household member is the moment a pond's privacy posture changes**, which belongs in
  release notes.

  There is also no explicit-identification route yet — `POST /sessions/{id}/identify-user` is
  face-only — so `Explicit` has no producer either. That is a small addition and it lands with the
  wiring.
- **P4 — write side LANDED 2026-08-04; policy layer still designed.** Memory extraction now stamps
  `profile_id` from the turn's scope, and refuses to write anything at all for a `Guest`.

  **This was the phase the whole workstream turned on, and an audit found it missing.** Until it
  landed, every production write path set `profile_id: None`, so `scope_sql`'s `Owner(id)` predicate
  -- `profile_id = ? OR profile_id IS NULL` -- matched exactly the same rows as `Household`. The
  read-side scoping in P1 and P3 was real plumbing with nothing flowing through it, and no test
  caught it because the only fixtures producing an owned row set `profile_id` by hand, a state no
  production path could reach. Three tests now assert attribution end to end, including that a
  household turn stays unattributed so shared context survives a member's deletion.

  **P4 COMPLETE 2026-08-05.** `security_policy_mode` (`off | audit | enforce`, default `audit`),
  `PolicyMode` / `PolicyDecision` in the port, and a first production call site.

  **The deny matrix was not built as specified, deliberately.** Section 3.1 of PAI-2 asks for eight
  scopes x three `PrincipalKind`s. Worked through cell by cell, all twenty-four are `allow`: every
  kind legitimately needs every scope for something that exists in the code today, and denying
  `Internal` anything breaks background work silently rather than returning an error to anybody. A
  matrix of twenty-four allows is not a control, it is a table that looks like one. **The axis that
  discriminates is whether a caller has *proved* the identity it claims** — `PrincipalKind` cannot
  express that, which is why the matrix keyed on it comes out empty.

  So the rule is `is_identity_assertion_proven`, and its call site is `PUT /sessions/{id}/user`,
  which **took a `profile_id` from the request body and bound it at `Explicit` strength with no
  ownership check at all**. Any paired device could declare itself any household member; every
  subsequent turn then resolved to that member's scope and injected their memories. That is
  cross-profile access laundered through the session row rather than through a query parameter, and
  it is the honest first production call site 3.4 asks for. The memory reads were not: `Owner` is
  constructed in exactly one place, `identity_resolution::resolve`, always from the session's own
  binding — so a check there would have had nothing to deny.

  **`allowed` and `denied_reason` are separate, and that is the load-bearing detail.** In `audit` a
  refusal does not block, so `allowed` is `true` for exactly the requests `enforce` would have
  stopped. An audit entry recording only the effect would read "permitted" for all of them and could
  not answer the one question the mode exists to answer. `PolicyDecision::verdict()` reports
  `allow` / `would_deny` / `deny`.

  **Nothing can prove an identity yet**, so `enforce` currently refuses every remote explicit
  identification. That is the correct reading, and it is why the default is `audit`: the missing
  rung is the device-to-member link, which is its own phase.

  `Principal` gains `proven_profile_id` (3.3) and is constructed in production for the first time,
  in `auth_middleware`. That required `Handshake::client_id_for_token`, defaulted to `Ok(None)` so
  no existing implementor changes — `validate_token` answers only yes/no, so a handler could know a
  request was authenticated and still not know who sent it, which is why no `Principal` had ever
  been built.

  **The identity write is now race-free.** `set_session_identity_if_stronger` does the rank
  comparison inside the `UPDATE`, building the `CASE` from `IdentificationSource::ALL_RANKED` so the
  ordering stays domain policy and a test pins the two together. The read-compare-write it replaced
  could lose: two requests both read `Unknown`, both passed `supersedes`, and the later write won
  whatever its rank -- so a face match landing a millisecond after somebody tapped "this is Liz"
  took the session, for a different person, on weaker evidence. Reachable in production, and my
  original comment claimed the only loser was a competing face match on the same camera frame.

  **The `giap-memory` bypass is closed at the tool-group layer, not in the MCP server.**
  `recall_memories`, `keyword_search` and `forget_memory` still pass `ProfileScope::Household`
  directly, because `MemoryMcpServer` is process-global with no per-turn session. So the fix is one
  layer up: a `Guest` session is never given the group, and cannot call the tools at all. See P5.

  Threading a scope into the MCP server per turn remains worth doing -- it would also scope an
  *Owner*'s tool calls, which the group gate does not -- but the only mechanism available today is
  the process-global `set_current_session_id`, a `RwLock<String>` that the SSE semaphore already
  permits more than one turn to race on. Using it would trade a guest hole for a misattribution
  bug. Deferred until there is a per-turn cell to hang it on.

  > **The "only mechanism available" clause was wrong. Corrected 2026-08-05 by PAI-2 P1.** There is
  > a race-free per-call channel and it needs no Goose patch: Goose injects `agent-session-id` into
  > every `CallToolRequest`'s `Meta`, rmcp serialises extension-level `Meta` as the wire `_meta` and
  > swaps it into the `RequestContext.meta` handed to the tool handler. `giap-draft` reads it
  > (`crates/pond-mcp-server/src/session_meta.rs`) and resolves a speaker from it. The verdict on
  > `set_current_session_id` stands -- it is still a raced global and still must not be used for
  > identity -- but "deferred until there is a per-turn cell" is satisfied, and `giap-memory` can
  > adopt the same reader.
- **P5 — landed 2026-08-04, INERT until 2026-08-05.** A `Guest` turn gets no memory injection
  (read), deposits no memory (write), and is never given the personal-data tool groups.

  **The tool-group half did not work on any default install, for a day.** The subtraction sits
  inside `resolve_session_tool_groups`, which is only reached from the
  `settings.tool_selection_is_relevant()` branch in `goose_agent` — and `default_tool_selection_mode()`
  returns `"all"`. The `else` branch returns `allowed_tools` untouched, and *that* set is what gets
  published to the provider shim. So on a default pond a `Guest` kept `giap-memory`, `giap-draft`,
  `giap-audit`, `giap-vision` and `giap-sensors`, and could recall, keyword-search or
  `forget_memory` the entire household — the exact hole this phase was written to close, left open
  by the phase that closed it.

  Fixed by subtracting at the **tool** level after both branches converge
  (`tool_selection::subtract_guest_denied_tools`), which is the only point every mode passes
  through. Idempotent, so the group-level pass stays — it still keeps withheld groups out of the
  dormant-groups note.

  **Why it was missed, which is the part worth keeping:** the phase was verified against the code
  path it added, not against the default configuration. Every test exercised the `relevant` branch
  because that is the branch the feature lives in. A guard now asserts that every name on the
  denylist is a real catalog extension, because a typo there is invisible in exactly the same way —
  the filter would simply never match, and the denial would look present while protecting nothing.

  `groups_denied_to_guests()` in `mcp/domain/tool_group.rs` names them; read the list there rather
  than from here. `giap-draft`, `giap-audit` and `giap-vision` were on it until those groups were
  deleted on 2026-09-10. The adapter subtracts them **after** `select_groups`, because `giap-memory`
  is `core` and selection puts core groups back unconditionally -- filtering the candidates going in
  would not stick.

  This is the layer that actually closes the MCP hole. Suppressing memory injection stops a guest
  being *told* anything; removing the tools stops the model being *able* to look. `recall_memories`
  and `forget_memory` carry no session of their own, so there is nowhere lower to check.

  Deliberately a **denylist**, not an allowlist: a new group is far more likely to be neutral than
  personal, and a new *personal* group is exactly the change whose author should have to think about
  this list. An allowlist would silently deny every new group to guests and surface as a bug report.
  A guest keeps weather, knowledge, device control, the toolkit and system time -- useful to a
  visitor without being a disclosure channel.

  Separately, and belonging to [PAI-2](./02-privacy-and-security-guardrails.md) rather than here:
  **`approve_draft` performs no ownership check at all.** Any session can approve any draft id. The
  group gate keeps a *guest* away from it; it does nothing about one member approving another's.

  > **CLOSED 2026-08-05 by PAI-2 P1**, where Jerry decided it belonged. Drafts have an owner
  > (migration 0038), the caller is resolved from the engine session in the MCP request `_meta`, and
  > `is_draft_decision_permitted` refuses a foreign draft -- audited under `audit`, blocked under
  > `enforce`. `list_drafts` was scoping by a model-supplied `session_id` that defaulted to
  > `"default"`, which is what made a foreign draft id enumerable in the first place; that is fixed
  > in the same change.
- **P6 — LANDED 2026-08-04.** `profile_context_for` builds the context from the resolved scope:
  `Owner(id)` gives that member's preferences, `Household` falls back to
  `settings.primary_profile_id`, and **`Guest` gets `None`** -- falling back to the primary member
  there would greet a stranger by the owner's name. It rides `AgentRequest.profile_context` and the
  adapter passes it to `build_prompt_partition`, replacing the `None` and its TODO.

  KV-prefix safe: profile lines land in the dynamic suffix, which rides `<system-context>` in the
  user message. A speaker switch mid-session costs no re-prefill.
- **P7 — LANDED 2026-08-04, narrower than designed.** `DELETE /profiles/{id}` now checks existence
  (it returned 204 for an id that never existed, which made "did I delete the right person"
  unanswerable), counts before deleting, and reports per category. Sessions are reported under
  `released`, not `deleted` — a conversation is not solely the speaker's. **2026-12-28:** it also signs
  the member's phones and dashboards out, and names them under `signed_out` (4q).

  **The design's "cascade drafts and schedules" cannot be built.** `drafts` has no owner column at
  all — it is keyed by `session_id` with no foreign key — and **there is no `schedules` table**; the
  scheduler is `tokio-cron-scheduler`, in-process. Both would need an owner adding first.

  > **Half of that is no longer true, 2026-08-05.** PAI-2 P1's migration 0038 gives `drafts` a
  > `profile_id`, and a `BEFORE DELETE ON profiles` trigger expires a departed member's pending
  > drafts and then releases the column — so the drafts cascade exists, landed with the ownership
  > rule that needed the column anyway rather than as a separate pass. It is a trigger, not an
  > `ON DELETE` action, because 0018 declared no foreign key and adding one means rebuilding the
  > table; the delete was never going to fail, so the trigger is there for the semantics. The
  > schedules half stands: there is still no `schedules` table.

  **One real bug fixed on the way.** `settings.primary_profile_id` is a key-value row, not a foreign
  key, so no cascade can reach it. Deleting the primary member left an id pointing at nobody — and
  the single production reader silently got `None` from the lookup, so the dangling reference never
  surfaced. It is cleared before the delete now, with a test in each direction.
- **P8 — LANDED 2026-08-04 as a no-op, deliberately.** The semantics this phase asked for are
  already what `scope_sql` does: `Owner(id)` matches `profile_id = ? OR profile_id IS NULL`, so a
  legacy row reads as shared household context, and `count_for_profile` matches `profile_id = ?`
  exactly, so nobody *owns* one. A member's deletion therefore cannot take shared context with them.

  **No migration was written.** An `UPDATE` would only stamp a value into rows whose meaning is
  already correct without it, and it would convert "never attributed" into "positively assigned",
  destroying the distinction the next phase may need. The phase is closed by three tests pinning the
  behaviour rather than by SQL — which is the honest form of "already true".
- **P9 — the device-to-profile rung. STORAGE AND DOMAIN LANDED 2026-08-10; THE CAPTURE HALF REACHED
  PRODUCTION 2026-08-11; THE DELIVERY HALF IS STILL UNREACHED.** Read all three clauses before
  relying on this phase for anything.

  **Updated 2026-08-11, at the demand of the guard that was written to demand it.** The loopback
  issuance route now calls `issue_pairing_code_for`, so `devices.profile_id` is reachable in
  production for the first time and a paired device can be somebody's. `handshake_issue_pairing_code`
  keeps `if !peer.ip().is_loopback() { return FORBIDDEN }` as its FIRST statement, before the body is
  read — re-checked when this stamp changed, because the whole security argument for capturing the
  member at issuance rests on it. That argument, restated so nobody reopens it: a `profile_id` in the
  pairing REQUEST would be a client naming its own owner, and
  `IdentificationSource::PairedDevice` outranks both face and explicit identification, so the claim
  would outrank every proof the pond can actually make. At issuance the answer comes from somebody
  standing at the pond instead. An empty body still means an unattributed code, which is what the
  CLI and the dashboard have always sent; a body that is present and unreadable is REFUSED rather
  than defaulted, because defaulting would narrow correctly and still tell an operator who meant to
  bind the code to Liz that it worked.

  **The DELIVERY half reached production 2026-08-11 too.** `main.rs` builds a
  `SqliteDeviceAttribution` and hands it to `BroadcastNotificationSender::with_device_attribution`,
  so `send_to_profile` resolves a member's devices instead of answering `AttributionUnavailable`,
  which is what it did on every pond until that line. Be exact about what that buys: the path is
  FUNCTIONAL and still UNCALLED. Nothing outside a test calls `send_to_profile`; all four production
  notification producers still `broadcast()`, which is right for three of them — a schedule
  completing, a rule firing and a pairing notice are household facts — and the fourth, the one that
  makes this path matter, is PAI-7 P4's reviewer delivering a proposal to the member it is addressed
  to. P4's domain is landed; its background loop is not.

  **The IDENTITY half is what is left of P9, and it is not a wiring job.** `resolve_turn_scope`
  still passes `paired_device_profile: None`, and `no_turn_resolves_a_paired_device_to_a_member_yet`
  still passes because of it. The obstacle is that a turn does not know its device:
  `session_tokens.device_id` exists and is indexed, and `client_id_for_token` already reads that
  table, but the auth layer surfaces neither to a handler. Closing it means a `device_id_for_token`
  on the `Handshake` port, the middleware putting it where a handler can see it, and
  `resolve_turn_scope` taking it — at which point `IdentificationSource::PairedDevice` starts
  outranking face and explicit identification on every turn, which is why it is worth doing
  deliberately rather than opportunistically.

  This is the phase `00-checklist.md`'s 2026-08-05 entry called for — "capturing a household member
  at pairing time gets its own phase" — and it never ran. PAI-1's row saying `COMPLETE` is why:
  the ledger had nothing left to warn anybody with. Meanwhile `identity_resolution::resolve`'s
  strongest rung was decorative, and PAI-7 section 3.4's chain — profile → paired devices → push
  tokens — did not exist at all, so its P5 could only broadcast a targeted proposal or deliver
  nothing.

  **Landed.** Migration `0043_device_profile.sql` adds `devices.profile_id` and
  `pairing_codes.profile_id`; `user_data/ports/device_attribution.rs` (the `DeviceAttribution` port
  plus `checked_profile_id`); `pond-infra`'s `SqliteDeviceAttribution`; `PairingCode.profile_id` and
  `Handshake::issue_pairing_code_for`; and `SqliteHandshakeAdapter::verify_handshake` binding the
  device to whoever the consumed code named.

  **Not landed, and this is the part that matters.** No production code constructs
  `SqliteDeviceAttribution`, and no route passes a member to `issue_pairing_code_for`. The two call
  sites that will reach it are `handshake_issue_pairing_code` in `crates/pond-api/src/routes.rs`
  (the loopback issuance route, which has to offer the operator the choice of member) and PAI-7 P5's
  delivery path, which needs `push_tokens_for_profile`. Both live in files another session held when
  this landed. **A domain-only phase is legitimate — PAI-6 P1 was one — but only when it says so**,
  and this programme has three recorded cases of a phase stamping itself as working while inert. The
  usual defence does not apply here: `dead_code` cannot fire for `pub` items in a library crate, so
  its silence proves nothing.

  So the claim is executable instead. `crates/pond-infra/tests/device_profile_rung_is_not_wired_yet.rs`
  asserts that `routes.rs` still writes `paired_device_profile: None` at every occurrence, that
  neither `main.rs` nor `routes.rs` names `DeviceAttribution` or any of its methods, and that
  `routes.rs` does not call `issue_pairing_code_for` or read a profile off the pairing request. Each
  failure message names this stamp. The day the rung is wired, the build breaks and somebody has to
  rewrite this paragraph rather than remember to.

  **NULL means unattributed, and the two directions off that column are deliberately not mirror
  images.** For identity it means *I do not know*: the resolver falls through to the next rung, which
  is today's behaviour and a narrowing. For delivery it means the device is **nobody's**:
  `devices_for_profile` matches `profile_id = ?` and therefore returns no unattributed device, so a
  targeted proposal reaches nobody rather than every unclaimed screen in the house. Reaching the
  shared kitchen tablet stays the broadcast path's job, which is honest about being a broadcast.

  That is a different call from the one invariant 4 makes for memory, where an unattributed fragment
  is `Household` by positive classification — and the difference is worth stating because the two
  look like the same question. A memory is content; a device is a destination. Reading shared content
  discloses nothing new, while delivering a member's proposal to an unclaimed screen in a shared room
  is precisely the disclosure this workstream exists to prevent. "Deliver to nobody" and "deliver to
  everybody" are both failures and only one of them is a leak.

  **The member is captured at code ISSUANCE, not in the pairing request**, and this is the load-bearing
  design decision. A `profile_id` on `VerifyRequest` is the same shape as the live hole P4 closed on
  `PUT /sessions/{id}/user` — a `profile_id` taken from the request body with no ownership check —
  and it would be worse here, because `IdentificationSource::PairedDevice` outranks both face and
  explicit, so a client-asserted profile would not merely be unproven: it would outrank every proof
  this pond can actually make. A pairing code is minted on the host (`handshake_pairing_code` and
  `handshake_issue_pairing_code` both refuse a non-loopback peer inside the handler), so binding the
  member there means the answer comes from somebody standing at the pond. The code already has
  single-use, expiry and hash-only-at-rest semantics and the attribution inherits all three.
  `verify_handshake` writes `profile_id = excluded.profile_id` on conflict, so re-pairing with an
  ordinary code **releases** an attribution rather than letting whoever reuses a self-reported
  `device_id` inherit the previous owner.

  **The delete rule, declared inline rather than as a trigger.** P2 could not do that: 0003 had
  already declared `sessions.profile_id` with no action and SQLite cannot add one in place, so 0037
  needed a `BEFORE DELETE` trigger. A column added now carries `ON DELETE SET NULL` itself. Verified
  with the `sqlite3` CLI against a database with 0001–0042 applied **and rows in it**: existing
  devices and codes read NULL and keep working, and attributing a device then deleting the member
  leaves the phone present, its push token intact, `profile_id` NULL, and `pragma_foreign_key_check`
  empty. Deleting a household member must not fail because they owned a phone, and must not leave
  that phone pointing at a ghost; both halves hold, in SQLite and in
  `deleting_a_member_releases_their_devices_and_keeps_the_phone_working`.

  **No backfill.** Every existing device becomes unattributed, which is the truth — no pond has ever
  captured who was pairing. Stamping `settings.primary_profile_id` into them would attribute every
  phone in the house to one person, the failure P3 refused for the same reason.

  **Known wart, recorded rather than fixed.** The legacy single-shot `handshake()` path writes no
  `devices` row at all, so a legacy pair is always unattributed — narrowing, and left alone because
  registering a device there is a behaviour change outside this rung. The consequence is that a
  member-bound code consumed on that path is burned with its attribution discarded, and the operator
  re-issues.

---

## 4b. P10 — a member's particulars, and who may hear them (2026-08-12)

Two defects in one surface, found by asking why the assistant did not know the user's name.

### The capability did not exist

`particulars_for` reads `preferred_name`, `birthday`, `language` and
`accessibility_atypical_speech` out of `profiles.preferences`. The desktop onboarding collected a
preferred name and birthday and wrote them to **browser `localStorage`** under `giap-user-profile`.
`PATCH /api/v1/profiles/{id}` existed and had no client method. Every piece worked; nothing joined
them, and the model had never seen any of it.

This is the third instance of one shape in this programme — reader, writer, no wire, suite green.
The others were the 22 settings switches that rendered without an `onChange`, and the MCP extensions
registered but unreachable. The lesson that generalises: **a field with a reader and no writer is
indistinguishable from a working feature until somebody looks at the data**, and no unit test on
either side can see it. What catches it is checking the stored row.

### Fixing it would have opened a boundary

`profile_context_for` resolves `ProfileScope::Household` to `primary_profile_id`. So the moment a
writer existed, every unattributed turn would have stated the primary member's name and birthday —
"the user prefers to be called Jerry", "the user's birthday is …" — while somebody else was
speaking. The disclosure was latent for exactly as long as the bug was.

Personal particulars are now `Owner`-scoped. `atypical_speech` deliberately still crosses into
`Household`: it renders as "be patient, never correct speech patterns, interpret incomplete
sentences charitably", which discloses nothing about anybody, and a household that configured it
wants it applied precisely when the pond cannot tell who is speaking. **Being patient with the wrong
person costs nothing; announcing the wrong person's birthday does.**

The rule is extracted as `particulars_for(attributed, prefs)` so it is exhaustively testable without
an `AppState`, a database or a router — it was previously reachable only through all three, which is
why it went unexamined.

### What a later change must not undo

* **The key spelling is a cross-language contract.** The server reads snake_case; the desktop holds
  camelCase. A camelCase key returns 200 from the API, populates the row, and reaches the model as
  nothing — the original bug in a new disguise. Pinned on both sides
  (`camel_case_keys_are_not_read_and_that_is_the_point`, and `PROFILE_PREF_KEYS` in the wizard).
* **Booleans are the strings `"true"`/`"false"`.** `preferences` is `HashMap<String, String>` and the
  server compares against the literal.
* **An empty value is omitted, not written blank.** The prompt builder skips a missing key and would
  render "The user's birthday is ." for a present-but-empty one.
* **A fresh pond has no member.** Nothing ever created a profile or set `primary_profile_id` — this
  pond's was configured by hand — so the wizard now ensures one before writing preferences.
* **The migration must never win a tie.** `localStorage` is a stale copy from one browser on one
  machine; the server is the household's record. An old laptop must not revert a name corrected on
  a phone.

### Still missing

`language` has a collector and no writer. The onboarding locale step (`StepLocale.tsx`) is an explicit
picker that puts it in the onboarding draft, and `PROFILE_PREF_KEYS.language` names the key, but
`buildProfilePatch` (`useOnboardingPersist.ts`) writes only the about-you fields, so the value never
reaches `profiles.preferences` and `Always respond in {language}` is still unreachable in production.
Writing it is one entry in that patch; the UX decision this section used to record (an explicit picker,
not `navigator.language`) is already made by the locale step.

**2026-12-23:** still so here. The writer is on its own branch (section 4l).

---

## 4c. A device paired to nobody stays nobody's (2026-10-28)

Found from a household on the Orin whose phone greeted "Good night, there" while the pond listed two
people. P9 is intact; what was missing is every way into it after the pond has members.

### What the pond held

Read-only from `pond_system.db`, 2026-10-28:

* Two `profiles` rows, created 2026-10-27 17:20 and 20:54.
* The phone's `devices` row (paired 2026-10-20, a week before any member existed) with `profile_id`
  NULL. The desktop's row, paired by loopback at 20:14 while there was exactly one member, carried
  that member: the sole-member default worked the one time it could.
* `settings.primary_profile_id` = the owner's **display name**, written 21:36 from the dashboard's
  "Household profile" box, which was a free-text field over an id.
* Every pairing code issued after 20:54 logged `attributed=false`.

### Why nothing could fix it

A device's member is written in exactly three places: the pairing code it consumed (P9), the
setup-claim latch (sole member at claim time), and `attribute_claimant_to_owner` at onboarding
completion. This pond was onboarded on 2026-09-17, its phone was not the claimant, and with two
members a code issued with no body binds nobody. `POST /handshake/pairing-code` has always taken
`{profile_id}`, but both of its callers, the dashboard's Pairing page and `pond-server pairing`, sent
no body. So on any pond of two or more members, no shipped UI could attribute any device, and the
log line telling the operator to let "Devices" bind it named a route that takes no member.

The consequence, per turn on that phone: `resolve_turn_scope` gets `DeviceRung::Unattributed`, the
session row carries no identity, and with two members `identity_resolution::resolve` answers
`Guest`. A guest recalls nothing (`excludes_everything`), is not offered `giap-memory`,
`giap-sensors`, `giap-vision`, `giap-context`, delegation or travel (`groups_denied_to_guests`),
hears no unprompted speech, and cannot decide drafts or book rides. Its conversations are not
attributed, so the batch extractor files nothing for anyone. Member-addressed delivery
(`push_tokens_for_profile`) finds no device for the owner except the desktop.

### What changed

* `PUT /settings` refuses a `primary_profile_id` that is not a member's id (422 with `fields`), and
  the dashboard renders it as a picker of members. A stored value that names nobody is shown as
  "not a household member" rather than dropped.
* The Pairing page asks "Who will use this device?" and issues the code for that member, or for
  nobody explicitly (`{unattributed: true}`), and says whose a device pairing with the shown code
  becomes. `pond-server pairing --member <PROFILE_ID>` does the same from a shell.
* Pinned through the routes with no hand-set `profile_id`:
  `a_phone_paired_before_any_member_existed_is_claimed_by_pairing_again_for_its_member` pairs a
  phone before any member exists, creates two, shows the phone is nobody's and a bodyless code still
  binds nobody, then pairs the same install id again with a member's code and reads the member back
  from `GET /devices/self`.

### Still open, and why it is a decision rather than a bug

Linking an already-paired phone still means pairing it again. Three ways to remove that step, each a
choice about who may assert identity, since `PairedDevice` outranks face and explicit:

1. **Host-only re-attribution on Devices.** `PUT /devices/{id}` gains `profile_id`, accepted only with
   the host credential on loopback, the same trust as issuing a member-bound code. Smallest change;
   it moves an identity claim without the phone taking part.
2. **Attribute pre-member devices when the first member is created**, as
   `attribute_claimant_to_owner` does for the claimant. Fixes exactly this household, but on a pond
   whose devices include a guest's or a shared tablet it makes them the first member's, the failure
   section 4's "no backfill" refused.
3. **"This is me" from the phone**, confirmed at the pond (a code read out or shown on the pond's
   screen, as pairing is). Fits a second member's phone best and needs a new confirmation flow.

**2026-12-23:** still open. `UpdateDeviceBody` takes no member, and
`PUT /profiles/{id}/devices/{device_id}` lets a guest use a device; it does not link one.

---

## 4d. The memory tools and the session reads follow the speaker (2026-11-02)

Three paths were still open after P10, each letting one member, or any paired client, read another
member's data:

* the `giap-memory` tools searched at `Household`, so on a pond of two one member's turn recalled
  the other's memories; `save_memory` wrote `profile_id` NULL, so a member's own save became shared;
  and `forget_memory` and `supersedes` acted on any id;
* `GET /sessions/{id}/messages` and `GET /sessions/{id}/attachments/{attachment_id}` took no
  `Principal`, so any paired client read any conversation, pictures included, by id.

### How a tool call learns who is speaking

Builtin MCP servers are process-wide, so the only per-call channel is the engine session id Goose
stamps into `_meta`, which the model cannot write. Two registries are already keyed by it.
`TurnAuthorityRegistry` holds the live turn's `DelegationAuthority`, whose scope is the turn's own:
the one its injected memories were read at. `ChildSessionRegistry` holds a live helper's parent, and
now also the helper's scope, which the orchestrator binds from the `TaskSpec`: the clamped child
scope, not the parent's. The memory tools take the turn's scope, else the helper's; a call with
neither behind it, or a guest's, is refused with text the model reads.

`DraftAuthority`, which `giap-context` and the interview tools use, was not reused. It resolves
again from the session row, without the device rung, so it disagrees with the turn wherever the
turn's scope never reached that row: voice, schedules and the CLI declare `Household`, and a
member's phone sending a turn into another member's session gets the row's member. The tools would
have read less than the turn already injected, or the other member's memories.

### What changed

* Recall, recent, keyword and semantic alike, reads at the call's scope: an `Owner` sees their own
  rows and the shared ones.
* `save_memory` writes the member's id; a `Household` turn's save stays shared, as batch extraction
  files it.
* `forget_memory` and `supersedes` act only on a row the call could recall, through
  `MemoryRepository::get_in_scope`, which goes through `scope_sql` like every other scoped read.
  Out of scope reads as missing.
* Both session routes resolve the caller from their device alone (`read_only_caller_scope` with no
  session): resolving from the session asked for would make every unattributed caller that
  session's member. `SessionIdentity::readable_by` serves a member's conversation to that member, or
  to the household on a pond of one, and an unattributed conversation to anyone. A refusal is the
  same 404 a missing conversation gets. A session row naming a member without evidence still
  narrows the read.

### Still open

* `GET /sessions` lists every conversation's id, title and first answer to any paired client.
  Opening another member's from that list now returns 404. **2026-12-23:** no longer true. Closed in
  section 4f; since 4j the list goes by `SessionReader::reads`, as reading a conversation does.
* `POST /chat/stream` checks no ownership of the session it is given, so a member's phone naming
  another member's session id continues that conversation, history included. Read from the code,
  not reproduced. **2026-12-23:** no longer true. Closed in section 4f; since 4j every chat route
  goes through `turn_session`, which checks the conversation before the turn.
* The paths that call tools through `McpToolDispatcher` (the quarantined `pond-agent` and the
  `mistralrs-agent` feature) carry no `_meta`, so their memory calls are refused. Neither is the
  live path. **2026-12-23:** still true. The dispatcher now carries the caller's scope, but the
  memory tools' `scope_for` reads only `_meta`.

---

## 4e. A turn says who is speaking (2026-11-02)

Found from the owner's phone on the Orin: linked to their member (the session row carried
`profile_id` with source `paired_device`, and the log showed presence `arrived`), yet "Who am I?"
answered "I do not have any personal information stored about you" and "What is my name?" that no
name was saved, while the Daily Brief on the same pond greeted the owner by name.

### What reached the model

Nothing named the speaker. `particulars_for` stated a name only from `preferences.preferred_name`,
and this member's `preferences` were `{}`: only the onboarding flows (the desktop wizard and the
phone's owner setup) write that key, and only when a preferred name is typed. The only name in the prompt was `{{user_name}}` in the template's identity
sentence, "You are Goose, {user_name}'s personal agentic assistant", which says whose pond it is,
not who is talking. The model called `recall_memories`, found nothing, and said so.

Nothing regressed between `4b559ed7` and `ffe2ef23`: `profile_context_for` and `particulars_for`
are the same apart from member notes, and the templates are unchanged. Until 11:32 that day
`user_name` was a short nickname, and "Who am I" was answered "I am Goose, {nickname}'s personal
agentic assistant", the model describing itself with the identity sentence, never naming the user.
After `user_name` became the owner's full name, it stopped echoing even that.

The repeated `could not record which household member this turn's device belongs to ... Session not
found: context-setup` warning is unrelated. `context-setup` is the placeholder session id the
desktop's Context screen and Connections panel read with (`Collected.tsx`, `ConnectionsPanel.tsx`);
no such session exists, so `claim_session_identity` fails on those read routes. Chat sessions record
their member as before.

### What changed

* `ProfileContext.preferred_name` is now `speaker_name`: the member's preferred name, else their
  display name, set only when the turn is attributed (`Owner`). `Household` and `Guest` turns name
  nobody, as P10 requires.
* `profile_context_lines` renders it as one line in the dynamic suffix, so the KV prefix is
  untouched and a change of speaker re-prefills nothing: `You are talking with {name}; "I" means
  them.` It replaces "The user prefers to be called {name}.", and is stated even when the name
  equals `user_name`. About 15 tokens per turn with a three-word name, counted by hand; Voice
  Match's member turns get the same line through `ProfileContext::of_member`.
* Pinned by `a_linked_member_with_no_preferred_name_is_named_by_their_display_name` (the Orin's
  case), the prompt-assembly tests in `prompt_builder.rs` (a linked member, an unlinked device's
  `Household` context, a guest, a speaker change leaving `prefix_hash` alone), and
  `a_turn_names_the_member_whose_phone_it_came_from_and_nobody_else` through `/chat/stream` with
  two linked phones and one paired to nobody.

### Not verified

The model's answer on the Orin. The line reaches the request (pinned through the route); that E4B
then answers "who am I" from it, rather than calling `recall_memories` and reporting nothing, has
not been run on hardware.

---

## 4f. Consolidation, the memory routes and unidentified turns follow the owner (2026-11-05)

A survey of every store that holds what the pond knows, made before the context space's item store,
found four paths that 4d had not reached.

### What the pond did

- **Consolidation**, on by default and daily, read every member's memories as one `Household` batch
  and wrote each merge and split with no owner (`MemoryFragment::from_extraction`). A member's facts
  became the whole household's, and two members' facts could be merged into one row. On the nano,
  16 of the 17 rows it had written came from the one member's memories.
- **`/memories`.** `GET` read at `Household`, `POST` saved every memory as the household's, and
  `PUT` and `DELETE` changed any memory by id.
- **`GET /sessions`** listed every conversation's title and first answer, `DELETE /sessions/{id}`
  deleted any, and `POST /chat`, `/chat/stream` and `/agent/chat/stream` added a turn to any,
  replaying it to the model.
- **Unidentified turns.** Room voice and the desktop's voice child never set the loop's scope, so a
  voice Voice Match did not recognise ran at `Household`, which filters nothing. Scheduled tasks
  ran at `Household` too, and can answer aloud.

### What changed

- `select_owner_batches` gives each owner a batch of their own, the household's shared memories
  among them. `apply_actions` refuses a merge across owners and any action naming a memory outside
  its batch, and what it writes keeps its sources' owner.
- Migration `0081` traces every ownerless row consolidation wrote back to its original memories,
  through later merges and through split pieces, which link only their first piece. One member's
  facts, alone or with the household's, become that member's. A row holding two members' facts is
  archived, so neither reads the other's half. Nothing is deleted.
- The memory and session routes resolve the caller as 4d's session reads do. Another member's row
  or conversation reads as missing. A device paired to nobody on a pond of two members saves no
  memory, and a memory is saved as the caller's own unless the request sets `shared`.
- `identity_resolution::scope_without_evidence` is the rule for a turn nothing identifies, as 3.8
  states it: the household on a pond of one member, else a guest, with members counted each turn.
  Room voice and the voice child ask it for every unrecognised voice; scheduled tasks ask it for
  every run.

### Tests

| Where | Asserts |
|---|---|
| `memory_consolidation.rs` | no batch holds two owners' memories; a merge and a split keep their sources' owner; a merge across members, and a prune, recategorisation or merge naming a memory outside the batch, are refused |
| `sqlite_memory.rs` | `0081` gives a member's merges back to her through a later merge, follows a split to every piece, archives a merge of two members' facts, and leaves memories it did not write |
| `pond-api` `member_memory_and_session_scope.rs` | through the router: a member's phone lists her memories and the household's only, cannot change or delete another's, saves as her own unless shared; a phone paired to nobody saves nothing and sees nothing; another member's conversation is neither listed, deleted nor continued on any of the three chat routes |
| `chat.rs` | a voice nobody recognises is a guest on a pond of two, the household on a pond of one, a guest when members cannot be counted; such a voice turn runs at that scope, not the loop's |

On a copy of the nano's store, made and deleted on the nano, `0081` gave 16 of 17 consolidated rows
back to their member and left the one household-only merge shared; active ownerless memories fell
from 13 to 4.

### Still open

- A conversation with no owner was readable by any device, a guest's included. Closed in section 4j.
- Schedules have no owner. They have since section 4i; one for the household still runs without
  personal memories, on purpose.
- A member's `forget`, and a long task's step, which holds the whole `giap-memory` group, could delete
  a household memory. Closed in section 4h: only the owner may.

All three were checked again on 2026-12-23 and hold.

## 4g. What belongs to a member is changed by them or the owner (2026-12-22)

4d and 4f settled who may read a member's conversations and memories. Writing was left behind: the
routes below checked only that the caller was paired.

### What the pond did

- `DELETE /sessions/{id}/user` released any conversation. Released, it is nobody's, which every
  device may read, so one call opened a member's conversation to the household.
- Rename, compact, retitle, message feedback and message deletion took any session id.
- Any paired phone could replace or delete another member's face samples and voice prints, change
  their face threshold, and read and change their preferences, a birthday and accessibility needs
  among them.

### What changed

- `member_access.rs` holds the rule in one place. A member manages their own face, voice and
  preferences, and the owner anyone's (`may_manage_member`). The pond's own screen acts as the main
  member. In a household of one, a caller linked to nobody can only be that member. A refusal is a
  `403` naming the owner.
- A conversation is changed by its own member, or on the device it was started on, so a shared
  screen goes on with the conversation a face identified. Assigning and releasing it are for its
  member alone. The owner gets no exception: a member's conversation is not the owner's to read or
  change. A refusal is the `404` of a missing conversation, so an id cannot be probed.
- `GET /profiles` and `GET /profiles/{id}` leave `preferences` out for a caller who does not manage
  that member. Names, roles and avatars are still everyone's.
- Every refusal is logged, as `member_data_refused` or `session_change_refused`.

On a pond of several members, a dashboard on another computer that is linked to nobody no longer
changes anyone's face, voice or preferences. Linking it to a member restores that.

### Tests

`pond-api` `member_owned_writes.rs`, through the router with an owner, a member, a guest and an
unlinked tablet. All five fail on the code before this change. Not yet run on hardware.

### Still open

Nothing. A conversation's own member counting as proof of who is asking, and conversations with no
owner, were left here; both are closed in section 4j.

## 4h. Every route says who it is for (2026-12-22)

4g fixed the routes somebody had noticed. Nothing stopped the next one from forgetting to ask, and
of the router's 494 routes 190 had handlers that never looked at the caller.

### What the pond did

- Any paired device read the logs, live, as rows or as a file. They hold every member's day.
- A guest could register an extension, which runs a command on the pond; set or delete stored keys;
  rewrite prompts, instructions and skills; delete models; trust a mesh peer; and empty the
  household's event log.
- Anyone who knew a session id read that conversation's per-turn figures.
- Any member could delete a memory the household shares, from the phone or by asking Goose.

### What changed

- `audience.rs` lists the routes for the owner and those for any member but a guest, and refuses
  everyone else in front of the handlers. Its tests list the rest: routes whose handler checks the
  caller, and routes for anyone paired. A route in no list, or in two, fails
  `every_route_names_its_audience`. A route said to check the caller whose handler never takes one
  fails `a_handler_said_to_check_the_caller_takes_the_caller`; that proves it can look, not that it
  looks correctly.
- The logs and a test Pond's debug switch are the owner's (decided 2026-12-22).
- A memory with no member is deleted only by the owner, over HTTP and through `forget_memory`
  (decided 2026-12-22). A member still deletes their own.
- A session's telemetry follows the conversation's own rule, so another member's reads as missing.
- Refusals are logged as `route_refused` and `shared_memory_delete_refused`, with the device.

In a home of several members, a phone or dashboard linked to nobody counts as a guest here. The
pond's own screen does not: it acts as the primary member. Deleting that member empties the setting,
which `scripts/live-test.sh` found; the screen then keeps the owner's permissions, or nobody there
could set the household up again, but it is nobody, so it reads and changes no member's own data.

### Tests

`pond-api` `route_audiences.rs`, through the router with an owner, a member, a guest and an unlinked
tablet, and `pond-mcp-server` `only_the_owner_has_a_shared_memory_forgotten`. Not yet run on
hardware.

### Still open

- Any member may still reword or re-tier a shared memory, which can empty it of its meaning.
- Every paired device, a guest's included, reads the household's event log (`GET /activity`).
  **2026-12-24:** closed (4p).

**2026-12-23:** both still open, and both need a decision (section 4n).

## 4i. A schedule or rule is its maker's and the owner's to change (2026-12-22)

### What the pond did

- Nothing recorded who made a schedule or rule. Any paired device, a guest's included, could make,
  rewrite, pause or delete any of them.
- A private reminder could be set only by voice, and its own member's phone could not show what it
  said.
- Deleting a member left their private reminders running for nobody. Only that member may change
  one, so they could never be removed.

### What changed

- `Schedule.made_by` is the member who made it, over HTTP, in chat, or from an idea. It is never read
  from a request's body. Older schedules and timers have none and stay the household's.
- `may_change_schedule`: the maker or the owner edits, pauses, resumes and deletes; with no maker,
  any member. Any member runs one. A guest does none of it, over HTTP or in chat, not even to one they
  made before they were a guest. A device linked to nobody in a home of several does none of it over
  HTTP. In chat, a speaker nobody recognises may be a member, so they still make one and change one
  with no maker; anyone stops a timer.
- **A household schedule does not run as its maker.** Its reply is spoken aloud and kept where
  everyone reads it, so running it with one member's memories would tell them to the room. A member
  who wants their own memories used makes it private: it runs as them and reaches only their phones.
- A member's device can set a private reminder, for that member alone, and reads its own in full.
  Nobody else reads or changes one, the owner included.
- Deleting a member deletes their private reminders, counted in the answer. Reminders left by a
  member deleted earlier go as the pond starts.
- A private reminder's missed run is asked about only on its member's phones: the question names it.
  Chat never says a private one's name while looking for another.
- A private run's conversation is its member's. It was nobody's, so any device with its id could read
  it, and the tools it called took the member for a guest.

### Tests

`pond-api` `schedule_owners.rs`, through the router and the real scheduler; `pond-mcp-server`
`private_reminder_tests`; `pond-server` `system_notices` and `schedule_executors`;
`pond-infra-scheduler`
`who_made_a_schedule_survives_a_restart_and_older_ones_have_nobody`. Not yet run on hardware.

### Still open

- A run's history and its live event are still everyone's to read for a household schedule.
  **2026-12-23:** still true (`ScheduleUse::Read`, `schedule_events_sse`).
- Found 2026-12-23: what a guest can still ask for in chat (section 4n).

## 4j. A conversation never says who is asking for it (2026-12-22)

### What the pond did

- A conversation with no owner was open to every paired device: listed, read, continued, deleted. That
  is what is said in the room, at the pond's own screen, on a shared tablet, and before surfaces were
  recorded.
- The chat routes took the conversation's stored member as evidence of who was asking. An unlinked
  phone that named a member's conversation was that member: it continued it, and the tools behind the
  turn read that member's other conversations, mail and calendar. `/proposals`, `/context/*`,
  `/suggestions` and `/reminders` did the same.
- `POST /recipes/{name}/run` never looked at the conversation it was given.
- Those same reading routes claimed an unowned conversation for the member whose device named it, so
  a guest's phone could take one by looking.
- A device could write a member's name on its own conversation and be believed.
- Following or stopping a run the pond had started itself was open to every device.
- The household was told, by broadcast, that a cut turn had been answered, with a link to a
  conversation only one member could open.

### What changed

- `SessionReader::reads` is the rule. A member's conversation is theirs. Nobody's is read by any member
  who is not a guest, by the pond's own screen, and by the device it began on. A guest, or a device
  linked to nobody in a home of several, reads no other: a device that was never recorded matches
  nobody's.
- The caller comes from their device and never from the conversation. One exception, for a shared
  screen: a device linked to nobody, in a conversation begun on it that a **face** identified, goes on
  as that member (`identified_here`). A device's own word (`PUT /sessions/{id}/user`) counts only on
  the pond's own screen. A voice match never counts: only the room writes one, in a conversation no
  screen began. Once the member's own phone takes a turn in such a conversation, it holds what they
  said there too, and the screen stops being able to go on with it.
- Who is asking is settled once per turn, by the check that lets it in (`TurnSpeaker`). It used to be
  read again after a recording or document had been prepared, seconds later, when the conversation
  could have come to name somebody else. `resolve_turn_scope` then refuses a turn whose conversation
  became another member's in that time, before anything is saved (`turn_conversation_taken`), and it
  is checked again after a compaction or a model starting has been waited for; the refused question is
  taken back out, or a restart would have it answered as the new member's.
- A turn the pond runs by itself, for a late answer or after a stop, goes by the conversation's member
  (`stored_speaker`), except where that is only a device's own word for who was using it. The pond's
  own dashboard is a device too, so a cut turn there is answered as nobody's when its member was only
  said, not proved.
- A member's Goose thread is theirs from its first row, whoever's turn made it, and one left as
  nobody's is claimed for them the next time the pond writes in it.
- The engine's own session is found only through the pairing the pond recorded. A conversation id that
  matched one of Goose's (`20261222_3`) used to be handed that session, whoever's it was.
- A pond that can't read whose conversation it is, or who is asking, says so with a `503`. The apps let
  go of a conversation on a `404`.
- A run the pond started itself is nobody's to follow once its conversation is deleted.
- The pond's own screen stays the household's when its main member is made a guest.
- Every route that runs a turn checks the conversation first (`turn_session`), recipes included. An id
  the pond has never seen is a new conversation, except its own `goose-` and `sched-` ones: beginning a
  member's Goose thread would have taken it. A member may begin their own again.
- Only a turn claims a conversation. Reading, and naming one to a list, claims nothing.
- A locked phone's turn goes on only in what began on that phone and is nobody's, on
  `/agent/chat/stream` too, which ignored `device_locked`.
- A guest is told what the room is doing, not what is said in it, by whom, or in which conversation.
- A cut turn in a phone's unowned conversation is answered as nobody's. Only a locked phone, or one
  linked to nobody, leaves one there, and which it was is not kept.
- An answered cut turn is told to its member, else to the device it began on, else to the household.
- An interview and an idea's research are their member's from the first line, not from the first reply.

Refusals are the `404` of a missing conversation, logged as `session_change_refused`.

### Tests

`pond-api` `unowned_conversations.rs`, through the router with an owner, a member, a guest and an
unlinked tablet, a conversation taken mid-turn included; `session_read_scope.rs`, `locked_phone_turns.rs`, `cut_turns.rs` and
`proposal_surface.rs`. Not yet run on hardware.

### Still open

- Deleting a member releases their conversations, which any other member can then read.
- A device that pairs again as itself keeps the conversations it began, whoever holds it now.
- Whether a member may hear, live, what another says to the room. Today they may.
- `GET /usage/summary` counts tokens over every conversation. Totals only, no words or ids.
- Ownerless memories, reminders, notes and long tasks are the household's, a guest with a profile
  included.
- Deleting a member does not sign their devices out. In a home that leaves with one member, their old
  phone counts as that member's, as any unlinked device in a home of one does.

**2026-12-23:** all six still open. The last needs a decision (section 4n). **2026-12-28:** the last is
closed (4q).

## 4k. A phone knows its role (2026-12-23)

### What the pond did

- A phone could not tell what it would be refused. The role in `GET /profiles` is the stored one; the
  route checks read the main member's seat, and take a phone linked to nobody as the owner in a home
  of one and as nobody in a larger one.
- A device command refused to a guest came back as a success with a sentence in it, so the phone's
  switch went back without a word.

### What changed

- `GET /devices/self` carries `role`, worked out by the code the route checks use (`seated_role`,
  `caller_role`). It is `null` for a phone linked to nobody in a home of several.
- A refused device command is an error (`not_done` in `device_control.rs`), so `POST /tools/invoke`
  answers `success: false`. The sentence the model reads is unchanged.
- The phone app reads the role when it opens, on each return to it, and every five minutes
  (`useCallerReader`). `refusalFor` then has each screen leave a control out, or show it read only
  with a line saying who may change it. Until the pond has said, nothing is hidden, and the pond still
  decides. That half is in goose-on-the-go, branch `feat/phone-knows-its-role` (`624f2652`).

### Tests

`pond-api` `pairing_member_capture.rs`: `a_phone_reads_the_role_its_requests_are_checked_against`
pairs an owner's, a member's, a guest's and an unlinked phone, and
`an_unclaimed_phone_in_a_household_of_one_reads_as_the_owner` covers a home of one. The guest refusal
test in `device_control.rs` asserts the error. On the Orin, 2026-12-23: the owner's phone was shown
every control on the 18 pages opened. No member's or guest's phone has run it.

### Still open

- The role matches the checks for a phone, but not for the pond's own screen when that is linked to
  nobody in a home of several. `caller_role` answers `owner` for it; the handlers that ask
  `resolve_role_from_principal` know nobody and refuse it: `DELETE /devices/{id}`, `PUT /settings` with
  a chat model, `activate_model`, `DELETE /profiles/{id}`, `PUT /profiles/{id}/role`,
  `PUT /rooms/{id}/guest-access` and `/profiles/{id}/devices`.
- The chat tools and the direct tool dispatcher read the stored role, not the seat. Handing the seat
  on rewrites both (`hand_ownership_to`), so they differ only if one of those writes is lost.
- The phone offers Switch back on the Models page to the owner alone, though a member may roll back.

## 4l. The member's language reaches replies (on its own branch, not landed here)

Branch `fix/language-reaches-the-profile` (`66f972109`), cut from main. As read there on 2026-12-23:

- The dashboard's language step is saved on the main member's profile, which the prompt already reads.
- `PATCH /profiles/{id}` merges: a key left out is kept, an empty value removes its key. **Here it
  still replaces the whole map**, though `docs/api.md` says it merges.
- In a home of one, a turn from a screen linked to nobody follows that member's language.

Its own open points: a room voice nobody recognises ignores the language, and nothing changes the
language after setup. The phone's half should ship first or together: an older phone cannot clear a
birthday on a pond that merges.

## 4m. The owner's phone enrolls for remote access (on its own branch, not landed here)

Here, in a home of several, every phone is refused enrollment, the owner's included. `register_phone`
looks the role up by the coordinator's hash of the device id, and no member is linked to a hash. A home
of one never showed it, since an unlinked device there is the owner.

Branch `fix/remote-access-owner-lookup` (`fc954b75d`), cut from main, looks it up by the id the phone
paired with, and logs a refusal with its role. Its test enrolls against two members: the owner's phone
passes the check; a member's and an unlinked one do not. Recovery still checks no role (section 4n).

## 4n. Open, and each needs a decision (2026-12-23)

Each was read in the code on 2026-12-23. Five were also reproduced that day on a scratch pond on the
Mac, and say so. The rest were only read. Six were closed later that day and one on 2026-12-24, and say
so; the other four are open.

- **A guest's timer acts for the household.** `set_timer` asks who is speaking only for a private
  one, and `create_schedule` refuses only a guest the pond can name, not a voice or phone it does
  not recognise. Both make a household prompt (`prompt_kind`), and `DeviceControlMcpServer::caller` gives
  a schedule's run the owner's say over devices. So a guest refused a device can ask for it in a
  minute's time. **2026-12-23:** closed for a guest the pond knows (4o). **2026-12-28:** closed for a
  voice or phone it does not recognise (4r).
- **Device names reach guests.** `list_registered_devices` narrows only for a speaker nobody
  recognises; an invited guest has a profile, so sees every device. The "No device matches" reply
  names them all to any guest (reproduced), and `GET /devices` is open to every paired device.
  **2026-12-23:** closed in chat (4o). `GET /devices` is unchanged. **2026-12-28:** a guest, and a
  phone linked to nobody in a home of several, no longer gets other people's phones and dashboards from
  `GET /devices`, `GET /rooms/{id}/devices` or `list_registered_devices`, and cannot send a heartbeat or
  mark one offline for them: when a phone was last online tells when its owner is about. The home's own
  devices are still listed to every paired device over REST. Tests: `visitors_see_no_household.rs` and
  `device.rs`. Not yet run on hardware.
- **A guest can move a device into a room guests may use.** `PUT /devices/{id}` sets the room of
  anything that is not a paired phone or dashboard, for any paired device (`device_edit::may_edit`).
  A phone linked to nobody may use what is in those rooms, so it can give itself a device. Reproduced:
  refused a lamp, it moved the lamp and was no longer refused. **2026-12-23:** closed (4o).
- **`POST /profiles` and `POST /recipes` check no role.** Any paired device adds a member
  (reproduced) or an agent. `create_recipe` looks at the caller only to record whose it is. A second
  member also ends an unlinked device's standing as the owner. **2026-12-23:** closed (4o).
- **`PUT /settings` is open to guests**, apart from `chat_model` and `chat_provider`. That leaves them
  `security_policy_mode`, `network_mode` and `mic_enabled`. Reproduced for a guest's phone and one
  linked to nobody. **2026-12-23:** closed (4o).
- **A guest can name themself main member while the pond has none.**
  `refuse_primary_profile_change_by_a_non_owner` allows anyone until one is set, even when a member is
  already the owner. The pond's own screen then acts as that guest and is refused `GET /logs`.
  Reproduced. **2026-12-23:** closed (4o).
- **A member may roll the model back but not choose one.** `POST /models/rollback` is any member's;
  `activate_model` is the owner's.
- **A shared memory can be reworded or re-tiered by any member**, and by a guest with a profile:
  `update_memory` checks only that the caller can read it. Deleting one is the owner's. **2026-12-27:** no
  longer by a guest, who is not shown it (4p).
- **Every paired device reads `GET /activity`**, a guest's included. **2026-12-24:** closed (4p).
- **Removing a member does not sign their phones out.** `delete_profile` revokes no token; the phone
  stays paired and linked to nobody. **2026-12-28:** closed (4q).
- **Recovering remote access checks no role.** `recovery::request` asks for the home network, a valid
  token and an enrollment to replace. The approval, at the pond or by the recovery PIN, is the only
  check on who it is.

## 4o. A guest does not set up the home (2026-12-23)

### What the pond did

Six of the points in 4n. A guest's phone, or one linked to nobody, could change the home's settings,
add members and agents, move a device into a room guests may use, and name itself main member. A
guest could set a timer to do what they were refused. Chat named every device to a guest.

### What changed

- `PUT /settings`, `POST /profiles` and `POST /recipes` are any member's (`may_change_household`). For
  settings that is the whole patch; the model and the main member stay the owner's.
- So is all else that changes the home: its location from a phone (`PUT /location/device`), the wake
  phrase, the running voice, the Voice agent, a suggested agent and a registered device. A connector
  the whole home shares (a setting, a sign-in, the web search key, a marketplace extension) is
  connected and disconnected through the same check; an account of one's own is not. A sign-in is
  refused at `POST /oauth/authorize` too, since each one is kept for the whole home.
- `GET /agents/suggestions` offers a guest none, as they may turn none on.
- The pond's Wi-Fi and Bluetooth (`may_change_connections`) are changed by a member's phone, no longer
  by any phone linked to somebody: an invited guest's is linked too, and so may be the phone that set
  the pond up. They may still look.
- `GET /settings` gives a guest's phone, or one linked to nobody in a home of several, the address of
  every camera and doorstep microphone without its login, as `GET /vision/status` gives everyone (`redact_source`). A login among the
  address's settings (`?usr=…&pwd=…`) is hidden too; one that is a plain part of the path cannot be told
  from the stream's name. A form that sends the address back keeps the stored login. One edited while
  its login is hidden is refused, or the login would be lost. The activity list, which any
  member reads (4p), records that the address changed and never what to, for older entries too
  (`without_withheld_values`).
- In chat, a known guest changes neither the camera settings (`configure_vision_bus`) nor the
  microphone and speaker (`set_audio_device`). They may still ask what those are. Since 2026-12-28
  neither does a voice it does not recognise (4r).
- **First-run setup is unchanged.** Three rules carry it, each older than this section. With no member
  or one, a phone linked to nobody counts as the owner. The pond's own screen acts as the main member,
  or keeps the owner's say while there is none. And `is_the_setup_wizard` lets the phone that claimed
  the pond, or the pond's own screen where none has, go on until setup is over, in a home that already
  holds several.
- A phone's own row stays its own to change, whoever holds it. A shared row is any member's
  (`device_edit::may_edit`), since its room decides which guests may use it.
- Once a member is the owner, only the owner names the first main member. Setup never meets this: its
  first member is made the owner, and the phone setting up counts as the owner.
- **A run does no more than the guest who set it.** A timer now records who set it. When a schedule's
  maker is a guest now, its run's device commands and the devices it is told of are checked as that
  guest's (`asker.rs :: device_caller`), and only those: it still runs with nobody's memories (4i), in a
  home of one too, where a household run otherwise passes for its one member (`schedule_executors.rs ::
  run_scope`, `run_say.rs`). So it changes none of their schedules or private reminders, reads none of
  their lists, personal context or setup interview, and starts no long task. A run is held as a guest's,
  too, when its schedule cannot be read, when it was gone before the run started (one removed during a
  run leaves it the household's say in a home of one, and a guest's in a home of several), and when it
  was set as a timer, whether or not it repeats now, by somebody since removed, though that leaves a
  home of one. The pond's own long tasks and reviews have no schedule; a schedule somebody named like
  them is still its maker's. Turning the Schedules extension off changes none of this, as schedules go
  on running.
- **What a run sets is its maker's** (`asker.rs`). A timer set by a guest's run is that guest's, and so
  is held as the first was; the run makes no schedule, rewords none of the household's and starts
  none. A run whose maker cannot be told sets nothing.
- "Undo that" asks again whether the member may use the device, who may have become a guest since.
- A timer stays nobody's to keep (`Schedule::keeper`): anyone who hears it stops it, any member
  changes it, and no route says who set it. A guest rewords no timer but their own, or its run would
  say the guest's words with a member's say, and makes none repeat.
- `DeviceReach` is what a caller may use. The command, `list_registered_devices`, and the replies for a
  name that matches nothing or several things all ask it.
- A command for a device that does not exist is an error, as a refusal is, for everyone.
- A refusal's reason and who to ask are two sentences.

### Tests

`pond-api` `device_routes_before_onboarding.rs` walks both apps' setup in the order they send it, alone
and with members added part way, and refuses a second phone that is not the one setting up;
`household_access.rs`, `connections_routes.rs`, `route_audiences.rs` and `schedule_owners.rs`. `pond-mcp-server`
`device_control.rs`, `device.rs`, `vision.rs` and `private_reminder_tests`. Not yet run on hardware.

### Still open

- **Closed 2026-12-28 (4r).** A timer or schedule set by a voice or phone the pond does not recognise
  recorded nobody, so its run had the household's say over devices. Such a speaker could also reword one,
  and change the camera settings, the microphone and the speaker.
- A household schedule made by a guest who has since been removed runs with the household's say, as any
  removed member's does. Nothing keeps what they were.
- A routine or rule that switches a device itself, without asking the model, is not checked against its
  maker. A guest can make none; one who became a guest later keeps those they made.
- A dashboard on another computer, linked to nobody in a home of several, no longer saves settings.

## 4p. A guest is not shown the home (2026-12-24)

### What the pond did

Seen on a real phone linked to nobody, in a home of several: the live camera, event pictures with the
owner's name, every household notice (the owner's Daily Brief and "My Pond unlocked" among them) and the
activity list. A new chat greeted it by the owner's first name, and `get_user_profile` told the model the
speaker was the owner. The owner decided that neither a guest's phone nor one linked to nobody may see
any of it.

### What changed

"Lives here" is what `is_member` already meant: a member, the owner, a developer, the pond's own screen,
and in a home of one a phone linked to nobody. First-run setup is unchanged: the phone setting the pond up
is let through (`member_access::lives_here`).

- **Cameras, activity, sensor history.** `audience.rs :: MEMBERS` lists every read that shows the home:
  pictures, streams, camera events and dismissing one, the camera list and status, the enrolled faces, the
  activity list and its summary, a sensor's readings, and the results of schedules as they finish. Anyone
  else gets the usual 403 naming the owner, or 503 when the pond cannot tell who asks. An open stream is
  checked again every 5 s and ends (`stream_ended_for_visitor`).
- **One's own face and voice stay one's own to look at.** A guest reads their own enrolment
  (`require_household_or_self`), and `GET /voice/prints` lists only theirs.
- **The room's voice stream** opens without words for a visitor, as before. One a member has open now ends
  when they become one; asking again opens it without the words.
- **Notices.** A visitor's phone is sent, woken for, shown and counted only what is addressed to its member
  or to it. How a copy is told apart, and what happens to those stored already, is in
  [notifications](../notifications.md).
- **Chat.** `AgentRequest::from_visitor` marks such a turn. The camera and sensor-history groups are
  withheld from it (`groups_denied_to_visitors`), it is not told what the house has been doing, and
  `VISITOR_RULE` tells the model not to take the speaker for the main member, whose name is in the house's
  own prompt. A run nobody is present for gets `VISITOR_RUN_RULE` instead, which names nobody as asking.
- **Who is asking.** `get_user_profile` answered every member with `settings.user_name`, the main member's
  name; a member who asked "Who am I" was told he was the owner. It names the member the turn is for now, a
  guest with a profile included, and says "not known" to a phone linked to nobody (`system.rs ::
  who_is_asking`). A locked phone is told "not known" too, the main member's own included, since nothing
  says who holds it (`DelegationAuthority::device_locked`). The main member's name is the answer only for a
  turn no phone sent: a voice in the room, or a run with nobody present. The
  voice's "Hi {name}" on starting names nobody in a home of several.
- **Runs left behind.** A guest's own reminder runs as them, so until now it read the cameras and sensors
  their chat may not. The starter's role now decides, at each run: a reminder's, and a schedule's whose
  maker is a guest, are a visitor's turn, and a long task's helpers hold no camera or sensor tool
  (`run_say.rs :: held_to_a_guest`, `long_task_authority`). A role that cannot be read is a guest's.
- **Goose's own look around the house.** A guest is never the one a review is written for, however recently
  they spoke (`audience_for_review`), as its brief says what the cameras saw. A job left waiting for a
  member who has become a guest does not fire on a camera or sensor, and looks nothing up.
- **To-do hooks.** A guest is offered no camera or sensor to hang a to-do on, and giving one such a
  hook is refused, a source left off the list included (`home_hook_refused`). One made while they were a
  member stays, can still be edited, and does not fire (`TodoHookEngine::pass`). Hooks on a time, a place or their own
  arrival work as before.
- **Agents.** An agent whose owner is a guest now does not start on a camera, sensor or device event
  (`agent_activations.rs :: queue`), and a run it starts at a time is not told who is home.
- **When a rule fired.** A rule on a camera fires when the camera sees something, so `last_fired` and
  `last_run` were a list of its sightings. A visitor reads neither (`withhold_firings`), and a guest who
  made the rule as a member no longer reads its runs.
- **Context and recall.** What a camera or sensor source kept for a guest is read by nobody while they are
  one, and no household notice is recalled into a guest's turn (`notice_reach.rs`).
- **What a schedule said** (`GET /schedules/{id}/runs`) is read by those who live here and by its maker.
- **My Pond.** A guest's phone is refused with `admin_members_only` before a passcode is read, and an unlock
  or a kept key stops counting the moment its member becomes a guest. The same phone is refused
  `POST /pairing/recovery-pin/recover` before the card is read. A phone linked to nobody still may offer
  the card there, on purpose: it is the household's last way back in, and the main member's replacement
  phone may not be linked yet.
- `GET /settings` leaves `user_name` blank for them, which is what the apps greet by.

**2026-12-27: what the household wrote and set up.** The same two callers could still read the household's
prompts, webhook addresses, agents, skills and notes, where the home is, and a live token for its music
account. `member_access::is_a_visitor` is `lives_here` turned round, and the one place that decides it over
HTTP. A caller whose role cannot be read is told to ask again (503, `cannot_tell`) by every read that would
give a visitor a blank, since a member shown one could save it over their own words. In a chat turn, where
nothing is saved back, they are a visitor. There it is `session_meta::turn_is_a_visitors`, from the same
`from_visitor`, which a helper the turn starts now carries too (`TaskSpec::from_visitor`,
`ChildSessionLease::with_visitor`).

- **The music account.** `GET /player/user-token` hands out the household's live Spotify token, so it is
  `MEMBERS` now, and so is `GET /connections/bluetooth/devices`, where phones are named after their owners.
- **What the pond hears and speaks through.** `GET /audio/devices` and `POST /audio/devices/test` name the
  household's Bluetooth headphones and speakers, so they are `MEMBERS` too; no visitor's app asks for them.
  `set_audio_device` refuses a visitor before it lists any.
- **Whose phone is home** (2026-12-28). A phone is linked for presence by a name its caller sends, so a guest
  who sent a member's could follow that member. `phone_presence.rs` lets a guest unlink and nothing else, the
  probe asks no guest's link (`SqlitePhoneLinks::guests_devices`), and an address that is already another
  member's phone is refused (`store_link`).
- **Schedules and rules.** One the visitor did not make keeps its name, its time and whether it is paused;
  its prompt, webhook address and the words of its actions are blank, and `made_by` and `last_run` null
  (`Schedule::withhold_words`, called in `withhold_firings`). `list_schedules` and the list of what is coming
  up that a turn is given do the same, and say only paused or active of any rule (`ScheduleReader`).
  `schedule_action` and `create_schedule` match a visitor's words against no more than that, or a right guess
  would say what a schedule does, and a refusal names its maker to nobody who is visiting (`why_not_theirs`).
- **Agents.** `GET /recipes` gives a visitor the agents they own, and an unlinked phone none. Since a recipe's
  prompt is sent as the caller's own message, `POST /recipes/{name}/run` answers 404 for another's, and
  `delegate` finds no such agent. `GET /agents/prefills` lists the shipped agents and theirs, and
  `GET /agents/voice` shows the shipped one. A guest's long task is planned with the shipped helpers and
  their own agents. `POST /recipes/validate` checks a draft's names against the agents its caller is shown, as
  a near miss is answered with the name it is near.
- **Prompts and assistant notes.** `GET /prompts` and `GET /prompts/{name}` give a visitor the shipped text of a
  built-in the household edited, `soul` among them, and no text for one of its own making. `is_customized` stays
  true, so nobody takes the shipped text for the one in use, and `updated_at` is blank, so an app that keeps a
  draft by it starts again once its member is shown the real one. `GET /agent/extras` gives each note's key and
  whether it is on, with `instruction` blank.
- **Saved cards.** A card a member shared is the household's, so a guest does not list, open, search or watch it
  (`sqlite_saved_item.rs :: visible`, which `saved_items` reads through too).
- **Settings.** `GET /settings` leaves `custom_system_prompt`, `prompt_addendum`, `assistant_personality`, the
  camera's address and the coordinates blank as well. The coordinates are withheld, not rounded: the pond
  fetches the forecast itself. `PUT /settings` refuses a visitor every key, so no blank is written back.
- **The weather.** A failed forecast is told and logged without the address asked, which holds the coordinates
  (`reqwest::Error::without_url`), and a home set by coordinates alone is called "Home", not its position
  (`Location::weather_target`).
- **Blanks sent back.** A guest made a member while a page is open may send back what it was shown. A routine whose
  notice says nothing and a skill with blank content are refused, as a rule or prompt schedule without words is.
- **Skills.** `GET /skills` and `load_skill` give a visitor the name and what it is for. The pond ships no
  skill and records no origin, so every skill's text is the household's.
- **What nobody owns.** A long task or a note with no owner is the household's: a visitor does not list, open,
  stop, extend or remove it (`long_task_queue::Viewer`, `sqlite_agent_notes.rs :: reached_by`). Nor does a
  guest's recall bring back the household's reports or what a member shared (`sqlite_vector_index.rs ::
  scope_sql`).

What was kept back is logged once for an answer that held some of it (`household_words_withheld`), and a
refusal as `route_refused`.

**Other callers are untouched.** The REST chat routes set `from_visitor` from the device that sent the
turn, and the schedule executor sets it on a run a guest, or since 2026-12-28 an unknown voice (4r), left
behind. A voice the room does not recognise, the household's own schedules, one a member made and any other unattended turn have no visitor behind them,
so it stays false and they may do what they could before; what an unknown voice may do is 4r. So may a member's locked phone, and a
member a face named on a shared screen. A turn a restart cut off is a visitor's when the conversation was
begun on a visitor's phone.

### Tests

`pond-api` `visitors_see_no_household.rs`, through the router with an owner, a member, a guest and an
unlinked phone: each read, a role changed or a phone linked later, an open stream, notices sent and stored,
chat on every route, and a home of one. `pond_admin_routes.rs` and `schedule_owners.rs` for My Pond and
what a schedule said. `pond-infra` `notice_reach.rs`, `sqlite_context.rs`, `sqlite_vector_index.rs` and the
queue, history and recipients tests. `pond-core` `tool_selection.rs`, `run_say.rs`, `long_task_runner` and
`proactive_review.rs`, `todo_hooks` and `agent_activations`, `pond-server` `schedule_executors.rs`,
`intention_runner` and `agent_activations`, `pond-mcp-server`
`session_meta.rs` and `system.rs`,
`pond-adapters-goose` `goose_agent.rs`. `scripts/live_checks.py ::
section_what_each_phone_may_do` asks the same of a running pond.

For 2026-12-27: `visitors_see_no_household.rs` (settings, agents, a draft's names, skills, prompts and
notes, saved cards, audio devices, long tasks, a role that cannot be read, a home of one and the pond's own
screen), `schedule_owners.rs`, `household_access.rs`, `pond-adapters-weather` `open_meteo.rs`, `pond-core`
`location.rs` and `skill.rs`, `pond-infra` `sqlite_saved_item.rs`,
`pond-core` `schedule.rs`, `long_task_queue.rs`, `child_sessions.rs` and `orchestration.rs`, `pond-infra`
`sqlite_agent_notes.rs` and `sqlite_vector_index.rs`, `pond-mcp-server` `schedule.rs`, `device.rs`,
`orchestrator.rs`, `long_task.rs` and `session_meta.rs`, and the same live check. For 2026-12-28:
`visitors_see_no_household.rs`, `pond-api` `phone_presence.rs` and `pond-infra` `sqlite_phone_presence.rs`.

**Shared memories, decided by the owner 2026-12-27.** A guest reads their own memories and none the
household shared; a phone linked to nobody still reads none. The rule is in the two places every read
goes through, `sqlite_memory.rs :: scope_sql` and the Memory arm of `sqlite_vector_index.rs :: scope_sql`,
so `GET /memories`, `recall_memories`, what a turn is told and a change by id all follow it, and it reads
the role each time. To a guest a shared memory answers `404`, so they can no longer reword one either.
Tests: `a_guest_reads_their_own_rows_and_none_the_household_shared` and
`a_visitor_is_not_shown_what_the_household_remembers`.

### Still open

- A visitor still reads the rooms, devices and their states, the members' names, which device and signal
  each rule watches (a camera's among them), and the names and times of the household's schedules.
- A guest may still save a memory as shared (`POST /memories` with `shared`). It is then the household's,
  so their own list no longer shows it.
- A visitor still reads the names of the household's own prompt templates, assistant notes and skills, and
  what each skill is for.
- `configure_vision_bus` in chat refuses a known guest, and not yet a phone linked to nobody
  (`Asker::why_not_a_setting`).
- `GET /musickit/developer-token` gives any paired phone Jarida's Apple developer token. It opens nobody's
  account.
- `POST /faces/identify` and `/faces/identify-burst` still name whom a picture shows, for a shared screen
  linked to nobody.
- `GET /settings` shows a visitor each camera's id and address, the extra ones and the doorstep microphone
  included, without its login, though `GET /cameras` and `GET /vision/config` are refused them.
- `GET /connections/bluetooth/devices` names every device paired with the pond over Bluetooth to any paired
  phone, a member's phone that tells the pond they are home included, and whether it is connected.
- `GET /settings` gives every member `user_name`, the main member's. The phone greets by its own member's
  name first; the dashboard, which is the pond's own screen, greets by this one.
- `GET /lane` tells any paired phone how long ago somebody last used the pond, and `GET /usage/summary` the
  tokens every conversation has used. Neither names anyone or says what was asked.
- `POST /camera/events` and `POST /sensors` take a reading from any paired device, a guest's phone too, so a
  guest can set off the household's rules with one that never happened. It shows them nothing.
- What a member was told before they became a guest stays theirs to read: the suggestions, notices and answers
  in their own Goose thread, some of which say what a camera saw.

## 4q. Removing a member signs their phones out (2026-12-28)

### What the pond did

`delete_profile` touched no device. The foreign key unlinked the member's phones and left their tokens
good. In a home of two that gave access instead of taking it: with one member left, an unlinked device
resolves to `ProfileScope::Household`, and so to `Role::Owner`.

### What changed

- **One transaction.** `ProfileRepository::delete` returns the devices it signed out. The SQLite adapter
  takes the write lock, picks the member's paired clients (a phone, a dashboard, or anything that ever
  held a session), revokes their tokens, consumes the unused pairing codes made for the member, deletes
  their waiting and accepted pairing requests, and deletes the device rows, the picture and the member. A
  refresh under way commits first and is revoked, or comes after and is refused. A lamp carrying a
  member's id is only unlinked.
- **Remote access first.** Each device's network revocation is queued before anything is deleted. If one
  cannot be, the answer is `503 revocation_unavailable` and nothing has changed.
- **Open streams.** Every stream asks every five seconds whether its device is still signed in
  (`audience.rs :: while_signed_in`). Turns the devices had running are stopped.
- **Pairing is one step too.** Using up the code, or collecting an accepted request, writing the device row
  and issuing the tokens are one transaction (`complete_pairing`, `claim_request`). It comes before the
  removal, which then signs the phone out, or after it and is refused. A device row that cannot be written
  ends the pairing: no token is issued, and the code or request can be used again. Before this, a phone
  that proved its code during the removal got live tokens and no device row, so nobody could see or remove
  it, and in a home of two it counted as the owner's.
- **Presence.** A phone that was home is announced as gone, once. An answer the phone gives after that, to a
  question already asked, does not bring its member back (`PresenceTracker::begin_round`).
- **Told.** The household's other phones get the notice a removed device already sent. The answer names
  the devices under `signed_out`, and counts under `unlinked_devices` those linked to nobody.
- **The dashboard.** One whose session was ended signs itself back in with the host credential, linked to
  nobody, clears what the member had open, and says so in one line. It asks for a code bound to nobody:
  without that, the pond would give a removed member's dashboard to the one member left. It does this only
  when the pond refuses its current refresh token: its requests share one renewal, a session another tab
  has stored is used instead, and a renewal that gets no answer is an error, tried again later.
- **A lost renewal is not a sign-out.** A phone that never heard the answer to its renewal still holds the
  refresh token it used up. The pond takes that token again within two minutes of the renewal, while
  neither token of the newest pair it made has been used, and replaces that pair (`rotate_refresh`). The
  replaced pair's refresh token stays good on the same terms, so a late copy of the request does not sign
  out a phone that heard the first answer. After a removal, a sign-out or a new pairing all are refused.
  What a stolen token can do in that window is in `docs/auth-network-posture.md`.

### Tests

`pond-infra/tests/removing_a_member_signs_out.rs`, `pond-api/tests/member_removal_signs_out.rs`, and the
unit tests of `audience.rs`, `runs.rs`, `phone_presence.rs`, `sqlite_handshake.rs` and its
`pairing_lock.rs`. In the dashboard,
`PondApiClient.test.ts`, `AppContext.viewer.test.tsx` and `SignedOutNotice.test.tsx`.

**Not proved.** The tests and `scripts/live-test.sh` pass on the Mac. Nothing here has run on the Orin or
against a real phone.

### Still open

- A phone linked to nobody stays signed in, since the pond cannot know whose it is.
- Whoever can use the pond's own computer account keeps the dashboard, whatever their membership.
- `POST /handshake`, the host-only legacy pairing, still issues tokens without writing a device row.

---

## 4r. A voice Goose does not recognise sets timers and schedules only (2026-12-28)

Decided by the owner 2026-12-28: such a voice may set timers and schedules, and change no setting. It may
be a member the pond failed to recognise, so it is not refused everything, and it may be anyone, so what it
leaves behind has a guest's reach.

### What the pond did

What it set recorded nobody, which reads as the household's, so its run switched any device and read the
cameras. "In a minute, turn the hall light on" did what the same voice was refused when it asked outright.
It could reword and run the home's schedules, heard what each member's said, was told that a private
reminder was there, and could change the camera settings, the microphone, the speaker and the list Goose
checks on its own. The prompt told it that no tool of a schedule was in reach, though they were.

### What it does now

- **Kept with the schedule.** `Schedule::by_unknown`, apart from `made_by`, which stays null: nobody is
  named, and the two are not the same (`PersistedTask`, defaulting to false). `say_of` reads it before
  anything else, so its runs are a guest's by the path 4o and 4p already built.
- **Who is unknown.** An attended turn that reaches nobody's data and is not a visitor's
  (`turn_is_an_unknown_voices`). The turn decides, not whom its conversation names
  (`speaking_member`, and `scope_for` for personal context), so claiming a conversation while its turn runs gives that turn nothing. A phone that is locked counts too. An unlinked phone keeps the rules of 4p, and what it
  makes or changes in chat is held the same way. It may change only a task Goose does: a routine's or a
  webhook's run does not read the mark.
- **What it may do with each schedule** is the table in
  [scheduling.md](../scheduling.md#who-made-it-and-who-may-change-it). It is not told that a private
  reminder is there, by a list, by name or by id, and no refusal names a member.
- **Settings.** `configure_vision_bus`, `set_audio_device` and `add_to_heartbeat` refuse it.
- **Given back to the home** by a member whose save carries its words (`PUT /schedules/{id}`; a kind whose
  runs do not read the mark needs none, nor does `PUT /rules/{id}`), or who changes its words in chat. A
  save without them, or one that is refused, leaves the mark. A new time alone does not, since nobody need have read the words, and words
  sent back unchanged beside it are not a change. The
  dashboard says "Set by someone Goose did not recognise" on its card.
- **What the model is told.** `UNKNOWN_VOICE_RULE` for a voice in the room or the pond's own screen, when
  the turn holds a `giap-schedule` tool or can load one (`schedules_in_reach`); `UNKNOWN_SPEAKER_RULE`
  stays for every other such turn, and for a phone that is locked or linked to nobody. No tool description changed.

Logged as `schedule_refused` and `setting_refused` with `by = "unknown_voice"`, `schedule_held_changed`,
and `schedule_changed` or `schedule_edit_failed` for a save over REST.

### An unrecognised follow-up changes no setting (2026-12-29)

Decided by the owner 2026-12-29. After Grace's recognised wake, a follow-up in a voice Voice Match does not
recognise goes on as hers, because a short one is often too little to recognise even her. Anyone may have
said it, so it no longer changes a setting; the rest of her reach stays.

- **The mark.** The ear hands it over beside the words (`VoiceInput::take_unrecognised_follow_up`), judged on
  each recording by its own voice. A request with a wake of its own is never marked. Words over a reply are
  judged as a follow-up is, since the loop keeps the waker it had, unless they hold the wake word in that
  waker's recognised voice (`woken_by` in `worker.rs`): Grace may do as the refusal says before it has
  finished. An unrecognised wake over a reply, or Halima's, does not clear the mark. `ChatService` sets
  `AgentRequest::unknown_follow_up` from it only where `unrecognised_turn_scope` is nobody's: in a home of
  one, saying the wake word again would allow the change anyway.
- **Who reads it.** `DelegationAuthority::unknown_follow_up`, then `turn_is_an_unknown_follow_up`. A helper
  carries it (`TaskSpec`, `ChildSessionRegistry`). A long task keeps no mark: none of its runs may hold a tool
  that changes a setting. No typed turn and no run of a schedule has it.
- **What is refused.** `configure_vision_bus`, `set_audio_device` and `add_to_heartbeat`; reading the camera
  settings and listing the speakers still work. The reply says the voice was not recognised that time, and to
  say the wake word and ask again, or use the app. In a guest's own conversation `configure_vision_bus` and
  `set_audio_device` give the guest's reply; `add_to_heartbeat` does not refuse a guest, so it gives this one.
- **What it costs.** It will sometimes refuse Grace herself.

Logged as `setting_refused` with `by = "unknown_follow_up"`, and `voice_unknown_follow_up` for each such turn.
Tests: `pond-adapters-ear` `tests.rs`; `pond-core` `chat.rs`, `orchestration.rs`, `child_sessions.rs` and
`long_task_runner/tests.rs`; `pond-mcp-server` `asker.rs`, `session_meta.rs`, `device.rs`, `vision.rs`,
`todo_tools.rs`, `schedule.rs` and `device_control.rs`. They are Mac tests only; nothing has run on the Orin or
with a real voice.

### Tests

`pond-mcp-server` `schedule.rs` (`what_an_unknown_voice_may_do_with_each_schedule` holds every row),
`asker.rs`, `session_meta.rs`, `device_control.rs`, `device.rs`, `vision.rs` and `todo_tools.rs`;
`pond-core` `run_say.rs`, `schedule.rs` and `prompt_builder.rs`; `pond-infra-scheduler`
`cron_scheduler.rs` for older files; `pond-server` `schedule_executors.rs`; `pond-api`
`schedule_owners.rs`; and the dashboard's `Schedules.test.tsx`. They and
`scripts/live-test.sh` pass on the Mac (2026-12-28); nothing has run on hardware.

### Still open

- One an unknown voice set before this cannot be told from the home's own, and keeps the household's say.
- A routine that switches a device itself is not checked against its maker (4o), so such a voice cannot
  change or start one, but may resume one that is paused.
- An unrecognised follow-up still sets the waker's reminders, saves and reads their memories, sets schedules
  recorded as theirs and switches their devices. That is the decision above, not an oversight. So it can
  set a task for Goose to do in a minute, whose run is the waker's or the home's and may change a setting.
- Another enrolled member whose voice cuts into a reply is recognised, so nothing marks the turn, and it runs
  as the member who woke the loop.
- A phone linked to nobody may still start, pause or delete a household schedule from chat, which REST
  refuses it.
- **A decision is needed:** a guest the pond does recognise may still add to the list Goose checks on its own,
  though not change the cameras or the speaker.

---

## 5. Invariants

1. Profile context stays in `<system-context>` on the user message. Never the system prefix.
2. A scope-widening default is a bug. Where tool selection widens on failure, access narrows.
3. `identification_source` is never dropped on the floor — a decision made on a 0.6 face match must
   be distinguishable in the audit log from one made on a paired token.
4. `Household` is a positive classification, never a synonym for `NULL`.
5. Deleting a member never deletes `Household` data.

---

## 6. Deliberate deferrals

- **Speaker identification.** Real work, separate crate, biometric-consent implications. PAI-1 makes
  it additive.
- **Per-profile PINs or passwords.** Household members are not adversaries in the threat model; the
  boundary protects against accidental disclosure and cross-contamination of memory, not against a
  determined member with physical access. If that changes, `Principal` is the place to add it.
- **Per-profile model or prompt-style selection.** Interesting, not load-bearing.

---

## 7. Verification

### What P1 and P2 actually ran (2026-08-04)

`cargo fmt --check`; `pond-core` 720 lib tests; `pond-infra` 181; `pond-mcp-server` 176; `pond-api`
105 lib plus all 17 integration targets; `pond-adapters-goose` 103; `cargo check -p pond-server`;
and a live server run against a real data directory.

New tests, and what each would have to be broken for:

| Where | Asserts |
|---|---|
| `session.rs` domain | every source round-trips; an unrecognised stored source degrades to `Unknown` and never upward; the rank order; a face match cannot take over a paired-device session; equal strength still supersedes so re-identification works |
| `sqlite_session_storage.rs` | a new session is unattributed; identity round-trips including the face confidence; writing to a session that does not exist is `SessionNotFound`; reading one is not; **deleting a member with a live session succeeds and releases it**; identity cannot name a profile that does not exist |
| `agent_data_integration_test.rs` | the same, over HTTP -- and specifically that a binding survives the process that made it, which is what the deleted in-memory map could never do |

The integration tests go through the router rather than the repository on purpose. What P2 replaced
was a map that no layer below HTTP ever saw, so a test beneath that boundary would have passed
against the old code too.

The `pond-api` integration targets had to be run **one target at a time**, deleting each ~600 MB
test binary before building the next. Seventeen of them link Goose statically and together exceed
this container's disk allowance. `cargo test -p pond-api` as a single invocation fails with
`No space left on device`, which surfaces as a linker `Bus error` and reads exactly like a code
fault. It is not one.

### What P9 actually ran (2026-08-10)

`cargo fmt --check`; `cargo clippy -p pond-core -p pond-infra`; `cargo test -p pond-core` and
`cargo test -p pond-infra`. **No live server run, and it is owed**: P9 adds a migration, which
section 2.4 of `00-checklist.md` names as one of the four things that require one. The migration was
instead driven by hand with the `sqlite3` CLI against a database with 0001–0042 applied and rows in
it — which covers "does it work on a populated database" and does **not** cover startup ordering or
route registration. The live run belongs to whoever holds the server this round.

New tests, and what each would have to be broken for:

| Where | Asserts |
|---|---|
| `ports/device_attribution.rs` | a blank profile id is refused by name rather than answered; a real one passes through unrewritten (trimming it would make the lookup disagree with the write) |
| `sqlite_device_attribution.rs` | a device starts unattributed, can be claimed and released; a profile yields its devices *and their push tokens*; an unattributed device is in neither answer; deleting a member's row succeeds, releases the device, keeps the push token and leaves `pragma_foreign_key_check` empty; attributing an unregistered device, an unknown member, or a blank id all fail |
| `sqlite_handshake.rs` | the whole rung through the real two-phase pair — a code issued for Liz produces a device that is Liz's and nobody else's; an ordinary code produces an unattributed device; **a pairing body carrying `profile_id: "jerry"` still pairs as Liz**; re-pairing with an ordinary code releases. **2026-12-28:** a code made for a member who is then deleted pairs nobody (`tests/removing_a_member_signs_out.rs`) |
| `tests/device_profile_rung_is_not_wired_yet.rs` | nothing in `main.rs` or `routes.rs` reaches the rung, and every `paired_device_profile` in `routes.rs` is still `None` |

The handshake tests go through `init_handshake` + `verify_handshake` with a client-computed MAC
rather than writing `devices.profile_id` directly, deliberately. `ProfileScope::Owner` was inert for
a whole phase because every fixture that produced an owned row set the column by hand and no
production path did: **a test whose fixture production cannot produce tests a system that does not
exist.**

### What the 2026-11-02 scoping ran (section 4d)

On the Orin, with the branch deployed (E4B QAT), against the live pond, which then had two
members of its own:

* Two test members, each with a phone paired from a member-bound code, and a third phone paired to
  nobody. Each member saved a code through `save_memory`, and each row carried that member's id.
  Each member's turn then called `recall_memories`: it returned their own memory (read from
  `memory_events`) and never the other's, in the events or the reply. A's conversation read back
  for A's phone, and gave B's phone and the unattributed phone the same 404 as a missing
  conversation. A conversation from the unattributed phone stayed readable by both members.
* Asked to recall with every tool offered, E4B called `giap-context__recall` both times, so the
  `recall_memories` turns ran with `tool_group_allowlist` set to `giap-memory`.
* Every test session, memory, device, token and member was deleted; the memory count and the
  settings were as found.
* Tests on the Orin, release profile: `pond-core` (2,453 lib tests and its 14 integration
  targets, the source readers included), `pond-infra` (575 and its 12), `pond-mcp-server` (342), and
  `pond-api`'s `session_read_scope`, `reminder_surface`, `agent_suggestions_routes`,
  `member_notes_routes` and `stream_handler_parity`. `pond-api`'s
  `only_first_party_pages_may_send_requests` fails under `--release` by design (the Vite origin is
  trusted in debug builds only) and passes in CI. CI ran the whole fast-crate suite,
  `cargo check -p pond-server -p pond-adapters-goose --all-targets` and `scripts/live-test.sh`.
  The orchestrator test that a running child resolves to its plan's scope is compiled there and
  was not run: `pond-adapters-goose`'s tests build Goose.
* `scripts/live-test.sh --no-build` on the deployed release binary: 192 and 35 checks, none
  failed. A first run failed only the four memory-vector checks, because a fresh scratch pond on
  the Orin was still downloading its models when they looked; the passing run seeded the scratch
  directory with copies of the pond's embedding, Kokoro, vision and face models.

New tests, and what each would have to be broken for:

| Where | Asserts |
|---|---|
| `pond-mcp-server` `memory.rs` | recent, keyword and semantic recall each return a member's own and shared rows and never another member's, with a household control that reaches all three; a helper recalls at the scope it was bound with; no `_meta`, an unknown or ended turn, and a guest each refuse recall, save and forget alike, and nothing is written; a member's save carries their id and a household save stays shared; another member's row cannot be forgotten by id or by its words, or retired by `supersedes`, while the member's own can |
| `sqlite_memory.rs` | `get_in_scope` reaches a member's own and shared rows, never another's, the household reaches all, a guest none |
| `session.rs` domain | a member's conversation is readable by them and the household only; an unattributed one by every scope; a member named without evidence still narrows the read |
| `child_sessions.rs`, orchestrator tests | a child resolves to its scope only while its lease lives, and a running child resolves to its plan's scope |
| `pond-api` `session_read_scope.rs` | through the router with real tokens: a member reads their own and shared conversations and gets 404 for another's, identical to a missing one; a phone paired to nobody reads only unattributed ones; pictures follow their messages |

### What the 2026-12-22 and 2026-12-23 stages ran (sections 4g to 4k)

On the Mac, on the code of section 4k:

* `pond-api` and `pond-mcp-server`: 1,776 tests in 105 programs, none failed.
* `scripts/live-test.sh`: 269 checks, then 49 after the restart, none failed. That run then stopped
  before the part without the loopback bypass: its server was waiting on a model download. That part
  was run on its own afterwards and passed.
* `section_what_each_phone_may_do` in `scripts/live_checks.py`, added on top: an owner's, a member's, a
  guest's and an unlinked phone each ask 42 routes from the network, not from the pond's own address.
  With it the first pass is 329 checks, none failed. The pass after the restart was not run with it.

On the Mac, on the code of section 4o:

* `pond-core`, `pond-mcp-server` and `pond-api`: 5,231 tests in 121 programs, none failed.
  `pond-adapters-goose`: 373, none failed. The changes in 4o were taken out, a few at a time, and the
  tests written for them failed.
* `scripts/live-test.sh`: 342 checks, then 49 after the restart, none failed. The role section now asks 53
  routes, eleven of them 4o's. The part without the loopback bypass was run on its own, with the Kokoro
  model copied in, and passed; inside the script it still gives up waiting for that download on a slow link.
* The first pass with the role section is long enough for the pond to run a long-task step of its own,
  which failed "a job that never ran still says so". That check now asks the database which jobs ran.

The code of section 4p (2026-12-24 and 2026-12-27) passed its tests and `scripts/live-test.sh` on the Mac on 2026-12-27 (471 live checks, with a guest's, a member's and an unlinked phone). It has not run on the Orin.

**Not proved.** No run yet on the Orin with two linked phones and a guest. Until then these sections
rest on tests and on a scratch pond on the Mac. 4l and 4m are on other branches and are not covered.

> **ORIN RESULT, TWO LINKED PHONES AND A GUEST: PENDING.** Put the date, the commit, and what each
> phone was allowed and refused here.

### The plan

- **Unit** — `ProfileScope` read/write matrix: `Owner(a)` cannot see `Owner(b)`; both see
  `Household`; `Guest` sees neither.
- **Regression** — a test asserting no production call site passes a "everything" scope, in the
  spirit of `every_settings_field_is_dispositioned`: grep-based, build-breaking.
- **Integration** — two profiles, two sessions, a memory written in each; assert isolation through
  the REST API, not just the repository.
- **End to end** — pair a phone as member A, ask it to recall something only member B told the pond,
  assert refusal plus one `Auth` audit event with `ok = false`.
- **Migration** — restore a pre-`0037` database, confirm every legacy memory resolves as
  `Household` and no row is attributed to the primary member.
