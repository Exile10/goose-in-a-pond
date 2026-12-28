# Notifications

How a notice from the Pond reaches a household member's phone. The routes themselves are in
[api.md](../api.md#devices-matter-and-notifications).

A notification is `Notification {id, target, category, title, body, timestamp, data}`
(`crates/pond-core/src/mcp/ports/notification.rs`). `category` is `alert`, `info` or
`action_required`; `target` is a device id or `"broadcast"`; `data` is an optional JSON object
that may carry an `open` route hint (see [Route hints](#route-hints-2026-11-04)) or an `action`
payload (see [rides and maps](rides-and-maps.md)). Every producer goes through the `NotificationSender`
port, implemented by `BroadcastNotificationSender` (`crates/pond-infra/src/broadcast_notification_sender.rs`),
which caps the title at 200 characters and the body at 2000.

## Route hints (2026-11-04)

What a tap on a notice opens. The Pond writes `data.open` only through `OpenScreen`
(`crates/pond-core/src/mcp/ports/notification.rs`), so the set of screens is closed:

| `open` | Extra keys | Opens |
|---|---|---|
| `schedule` | `schedule_id`, and `run_id` for a run's result | the schedules list at that schedule (`ScheduleDetail`, without `run_id`, is the missed-run question) |
| `chat` | `session_id` when the notice is about a conversation | that conversation; the chat screen when there is no `session_id` |
| `devices`, `models`, `extensions`, `remote_access` | none | that screen |
| `my_pond` (2026-11-08) | none | the phone's My Pond screen; the "My Pond unlocked" notice carries it. The dashboard has no such screen and offers no action |
| `check_in` (2026-12-23) | none | the phone's health check-in screen ([My Goose, 1c](my-goose-hub.md#1c-health-check-ins)). The notice names neither health nor a question. The dashboard has no such screen and offers no action |
| `reliability` (2026-12-24) | none | how well the Pond has been staying up: the phone's Reliability screen, and the Reliability card under the dashboard's list of notices. The power and internet cuts carry it |
| `vision_events` (2026-12-24) | `camera_id` when the rule names one camera: the free-text camera name from settings ("Back yard") | what the cameras saw, at that camera's events; the notice of a rule on a camera carries it. The dashboard opens Activity on its cameras |
| `watch`, `todos`, `news`, `cart` | `watch_id`, `todo_id`, `digest_id` (each left out when the notice is about none in particular); `cart_id` | one web watch, or the watches; My Goose's to-dos, news and cart, which only the phone has |
| `idea_cards` | `card_id` when the notice is about one | My Goose's idea cards |
| `notifications` (2026-12-24) | none | the list of notices; the quiet-hours summary carries it when no one notice leads. The dashboard lists the summary on that page already and offers no action |
| `goose_activity` (2026-11-12) | none | My Goose's list of what Goose did by itself; the notice of what an intention found when it looked something up carries it |
| `anchor`, `deliverable`, `questions` | `anchor_id`; `deliverable_id`; `anchor_id` and `batch_id` | My Goose: one anchor with what was made for it; one deliverable at its body; the questions Goose is waiting on. The [idea engine](idea-engine.md) raises them |

**The id rides beside the screen, never instead of it.** A client that does not read an id still
opens the right screen, and a client that cannot open the id opens the screen alone. Each client
validates both: `open` against its own allow-list (an unknown value opens nothing, and the app
stays where it was), and an id against the shape the Pond mints (`[A-Za-z0-9_-]{1,128}`); a
malformed id is dropped and the screen kept. `camera_id` is the exception: it is the name the
household typed, not an id the Pond mints, so it is trimmed and must then be 1 to 128 characters with
no control characters, and one that is not usable opens nothing rather than every other camera. A
conversation that is gone, or is another member's,
is answered as missing by `GET /sessions/{id}/messages`; the client then opens the chat screen
alone. Nothing about a hint can crash a client or open anything outside its allow-list.

**Which notices name a conversation.** Before 2026-11-04 every `chat` hint was bare, so "Open
chat" on "Task done: ..." landed on the chat list, not the conversation the task reported to.

| Notice | `session_id` is | When there is none |
|---|---|---|
| long task done or stopped (`long-task-{id}`) | the task's `origin_session_id`, the conversation it was started from and reports back to | the conversation was deleted (the column is cleared), or the task was started outside one |
| an agent's run (`agent-run-{id}`) | the same, for the task the agent ran | as above |
| proposal (`proposal-{id}`) from a reminder | the conversation the reminder was heard in (the trigger's `source_id`, `reminder_session_id` in `user_data/services/reminder_proposal.rs`) | the proposal came from the proactive reviewer (a sensor, a camera, a device): no conversation is behind it, and the trigger's `source_id` (a device id) is never sent as one |

Schedule results keep `open: "schedule"`. A scheduled prompt runs in a `sched-{id}-{time}`
session the scheduler creates, but its turn is not written to `session_messages`, so that
conversation would open empty; the run's own result is on the schedules screen.

The phone keeps its own route name for a conversation, `conversation` (its notice that a reply
finished); it turns a Pond `chat` hint with a `session_id` into that route on arrival. The Pond
never sends `conversation`, so a phone from before 2026-11-04 opens its chat tab for these notices,
exactly as it did.

**A notice opens what it is really about, or nothing (2026-12-24).** Each client takes the most
exact destination the data names, and a notice with no screen of its own shows no arrow or button, is
not announced as one, and a press only marks it read. The readers settle these cases the same way,
so notices stored before a change lead to the right place too:

| Notice | Opens |
|---|---|
| `chat` with a `proposal_id` | where suggestions are answered, at that one, whether or not it also names a conversation: the conversation does not show the question |
| `chat` with a `session_id` | that conversation |
| `chat` with a `long_task_id` and no conversation (an agent's run) | the task's own report, by that id; before, the bare list of chats |
| `action: pairing_request` | the page that answers it, not the devices list beside it; nothing once the request has lapsed, ten minutes after the notice |
| `action: agent_offer` | My Goose's specialists, where the switch is |
| `action: device_link` (a dashboard asks to become a member's) | on the phone, Devices, where it is answered; nothing on a dashboard, which has no page to answer one, whatever its `open` says |
| `kind` `pond_lost_power` or `pond_lost_internet` with no `open` (sent before `reliability`) | as `reliability` |
| "N notices from quiet hours" (id `quiet-...`) | nothing from the list, which already shows what it stands for; the list from the phone's shade. One led by a single notice (`leads_morning`) opens what that notice does. A summary from an older Pond carries a copy of one held notice's data, so its `open` is not trusted. `quiet_pass` alone marks no summary: other notices carry it |

What a rule or a routine says (its `Notify` action) opens what set it off: `vision_events` for a
camera rule, `devices` for a sensor or device rule, and the schedule for a routine
(`rule_notice_screen` in `pond-server/src/schedule_executors.rs`). A rule on any camera names none,
because the event that fired it does not reach the executor. Before 2026-12-24 these notices carried
no `data` at all, so a stored one leads nowhere.

These carry no hint on purpose: a private reminder (the notice is the whole reminder, and a one-off
is gone once it fires), the `send_notification` tool's words, and "Pond reset" from a factory reset.

## Delivery classes

Each producer picks how far its notice goes, through one `NotificationSender` method:

| Method | Reaches | Queued and pushed to phones | In the household's history |
|---|---|---|---|
| `publish_live` | screens connected right now | never: transient status (the model warming up) | never; marked `data.transient = true` |
| `broadcast` | the household: connected screens, and every paired phone's own copy, a visitor's aside (below) | yes | every device of those who live here |
| `broadcast_except(device)` | every paired phone but `device`, which caused it | yes; no live broadcast copy, since the stream would hand that to `device` too | the same, but `device` |
| `send` | one device | yes | that device |
| `MemberNotifier::notify_member` | one member's own devices, never a broadcast | yes | that member's devices at the time |

Before 2026-10-27 the warm-up status ("Pond is getting ready", "Pond is ready") went through
`broadcast`, so once broadcasts became durable every restart queued and pushed both to every paired
phone. It is `publish_live` now; a test pins that a warm-up is never queued for a phone.

## A visitor's phone gets only its own (2026-12-24)

A guest's phone, and one linked to nobody in a home of several, is a visitor's. It gets a notice
addressed to its own member (their reminder, their agent's answer) or to itself (a reply to a
conversation begun on it), and none of the household's.

- **Sending.** `SqliteNotificationRecipients` leaves visitors' phones out of a broadcast, so no copy is
  queued and no push wakes them. A household notice held for quiet hours is dropped for a phone that
  became a visitor's meanwhile, and no second wake is sent for one.
- **Reading.** `pending`, the history, marking read and the stream all ask who the caller is now
  (`member_access::notice_reach`), and the stream asks again for each notice. A household copy stored
  while the phone was a member's stays stored and is not served; made a member again, it is.
- **Telling the two apart on the Pond.** The history says whom a queued copy was for: a copy is
  the phone's own only when the history has it as addressed to that device (`notice_reach.rs` in
  `pond-infra`). One it does not know is taken for the household's. A notice recorded for one device
  under an id that ends in `:{device_id}` is a copy of household words.
- **The quiet-hours summary** is in no history, since the notices it repeats are, so its id says it. One
  that repeats any household notice is `quiet-{time}:{device_id}` and is not served to a visitor's phone.
  One that repeats only what was the phone's own is `quiet-own-{time}-{device_id}`
  (`OWN_SUMMARY_PREFIX`) and is.
- **Telling the two apart on the phone.** Every copy of a household notice, queued, streamed or in the
  history, carries `data.audience = "household"`, the quiet-hours digest too when it repeats one. A
  notice addressed to a member or a device carries no such key. So a phone that becomes a visitor's can
  hide what it already holds: a notice is the household's when `data.audience` is `"household"` or its
  `target` is `"broadcast"`. `BroadcastNotificationSender` sets the key; producers do not. Copies queued
  before 2026-12-24 have none, and go with the queue's 30 days. The push that wakes a phone carries
  neither the key nor the notice's words.
- **What opens a camera or the reliability report** (`vision_events`, `reliability`) is always a
  household broadcast, so none of it reaches a visitor, the quiet-hours summary a power cut leads
  included. The screens refuse a visitor as well: `/activity`, the camera routes and
  `/admin/reliability` answer `403`.
- A live-only status (the warm-up) does not reach a visitor's open stream either.
- A caller the pond cannot place gets `503`, never an empty list.

The low-battery alert used to be queued for each paired phone by itself. It is a household broadcast
now, so it follows these rules and reaches the dashboard's history.

## How a notice reaches a phone (2026-10-20)

A **targeted** notice (one device, or a member's devices through `MemberNotifier`) is queued in
`notifications` for each device, relayed through the push relay, and published live.

A **household** notice goes through `NotificationSender::broadcast()`. Before 2026-10-20 that only
published to the stream subscribers connected at that moment, so a phone that was asleep never saw
it, and nothing was queued or relayed. Now `broadcast()` also gives every **paired phone**
(`device_type = "gotg"` with an unrevoked session token, `NotificationRecipients`) its own copy,
queued and relayed exactly like a targeted notice. That copy's id is
`"{notification_id}:{device_id}"` (`per_device_notification_id`). Desktops and other clients get the
live broadcast copy only.

**One notice, one id per phone.** The stream skips a broadcast when the device it serves has its
own queued copy (the copy arrives on its own, and stays undelivered until the phone acks it). The
push wake's `notification_id`, the stream and `/pending` therefore all carry the same per-device id,
and a client that dedupes by `id` shows the notice once however it arrived. A copy that fails to
queue has no row, so the stream still sends that phone the broadcast copy.

## Who marks a notice delivered (2026-10-20)

For a **phone** (`device_type = "gotg"`) only `POST /notifications/{id}/ack` does; the stream never
does, on connect or live. A write into a connection the phone abandoned without closing (Wi-Fi and
data turned off) succeeds on the Pond's side for as long as the kernel buffers it, so before this
change such a notice was stamped delivered while the phone was offline, and the push wake's
`/pending` then came back empty. Each new stream connection therefore re-sends every copy the phone
has not acked; the app dedupes by `id` and acks each item after presenting it. The keep-alive does
not close that gap: it too is a write that succeeds into a half-open connection, and only TCP
retransmission timeouts end one. **Any other device** (a desktop, a speaker) has no ack path, so the
stream marks what it sends delivered, as before. `notifications_stream_flushed` logs each connect's
re-send count and whether the device acks.

An app build from before the ack route never acks, so its queued copies stay undelivered: each
reconnect and wake offers them again (it shows each id once per run, by its own dedupe), until the
pruning pass below removes them at 30 days or beyond the newest 500 for that phone. The table stays
bounded either way.

## Retention

The pruning pass (every 6 h) deletes delivered rows after 7 days, every row after 30 days, and
anything beyond a device's newest 500 (`NOTIFICATIONS_*` in `crates/pond-infra/src/pruning.rs`).

The household's history (below) keeps the same 30-day and 500-row caps, counted over the whole
household rather than per device.

## The household's history and the dashboard (2026-10-28)

Before 2026-10-28 the dashboard's notification centre listed only schedule runs: it subscribed to
`/schedules/events` and nothing else, so every notice in the catalogue below reached the phones and
never the dashboard. The queue could not serve it either: it holds per-phone copies only, none at
all for a household without a paired phone, and none for a member's notice to a member without one.

**The history.** `BroadcastNotificationSender::with_history` records every durable notice once,
under its household id, in `notification_history` (migration `0079`), through the
`NotificationHistory` port (`crates/pond-core/src/mcp/ports/notification_history.rs`, SQLite adapter
`crates/pond-infra/src/sqlite_notification_history.rs`). Who may read a row is its
`HistoryAudience` (`crates/pond-core/src/mcp/domain/notification_history.rs`), decided when the
notice is raised and following the queue's own scoping: a household notice is every device's
except the one that caused it (`broadcast_except`), and a member's notice (a proposal, a ride link)
belongs to the devices it was queued for at the time, in `notification_history_recipients`, so a
member's notice never reaches another member's device or an unattributed shared screen. A device
that changes member, or whose member is deleted, drops those rows (migration `0080`). Read state
is per device (`notification_history_reads`), so marking a notice read on the dashboard leaves it
unread on a phone. A failed history write is logged (`notification_history_record_failed`) and the
notice is still delivered. The `chat` process's member notifier (rides) records too.

**Live-only status is not history.** A `publish_live` notice (the warm-up) is never recorded, and
carries `data.transient = true` on the stream so a centre can leave it out. It is not listed even
transiently: the dashboard's warm-up banner (`/warmup`) already shows that state, and a list entry
saying "Pond is ready" would only be stale by the time anyone read it.

**The dashboard.** `AppContext` runs two fetch-based streams (`state/liveFeeds.ts`; an
`EventSource` cannot send the session token, and the old one on `/schedules/events` was refused by
every Pond without the loopback bypass) that reconnect with a growing pause (2 s up to 60 s):

1. On every (re)connect, `GET /notifications/history`, which also names the dashboard's own device
   id; then `GET /notifications/stream?device_id=` for that id.
   It starts over, from an empty list, when the dashboard becomes someone else's: on being linked to
   a member or having its role changed, which a visible page notices within about a minute. The
   schedule pop-ups go with it. The open page starts over only when it held what the next viewer may
   not have (`useViewerRestarts` in `GuiMode` and `Hub`): a visitor who becomes a member keeps the
   page and what they were writing, and what had been held back is read again. An edit begun on a
   text that was held back closes, since they were never shown what it would replace. Home and the
   earlier runs, when they cannot be read after the change, are asked for again after 2, 5 and 15
   seconds and then each minute (`untilRead`). A chat message being typed always stays. A role that could not be read changes nothing, and nor does learning it
   later. A visitor's page says that notices meant for the household are not shown on it.
2. Every notice is merged by household id (`state/householdNotices.ts`): a copy addressed to this
   device carries `"{id}:{device_id}"` and is mapped back, so the live copy and the history row are
   one entry. A notice read on either side stays read.
3. A schedule-result notice (`open: "schedule"`) whose run already has a card in the centre is
   folded into that card, which keeps its "View on Canvas"; one whose run has no card is listed.
4. Each notice is styled by its category (`info`, `alert`, `action_required`), and
   `noticeTarget` (`pond-desktop/src/state/householdNotices.ts`) decides what a press on it opens:
   - `schedule`: that schedule's history on Schedules, with the run it reports on open. A one-off is
     off the list once it has run, so its run is shown by itself while the Pond keeps it; with
     neither left there is no action (`useGoneSchedules`).
   - `chat` with a suggestion: Home's waiting suggestions, at that one. With no conversation open the
     dashboard lists and answers them under a random stand-in session id, since the Pond knows whose
     they are by the caller. A suggestion no longer waiting is said to be gone, and one that could not
     be read is said so with "Try again"; either line holds the column open on a wide window.
   - `chat` otherwise: the conversation (the chat screen asks the Pond for it first, and stays on its wall
     when the Pond has none for this dashboard); with a task only, that task's report, in place of
     the list.
   - `anchor`, `deliverable`, `questions`, `idea_cards`, `goose_activity` and the Budget offer: My
     Goose at that plan, that text, those questions, that card, the Activity or the Specialists tab. A card or questions no longer
     there are said to be gone.
   - `vision_events`: Activity, on the last week's camera events, of the one camera when named.
     Its events are looked for among the latest 1000 camera events, and the page says so when there
     are older ones.
   - `reliability`: the Reliability card under the list, read again on every press. It covers 30 days
     for a notice six days old or more, since the cut is older than its notice, and 7 for a newer one.
     `watch`: that watch, or the watches.
   - A phone asking to pair: the Pair a device page, with the request at the top. The page says
     when that request is no longer waiting, and who can answer when this screen cannot.
   - `remote_access`: Settings, Connections. `devices`, `models`, `extensions`: their sections.
   - `my_pond`, `todos`, `news`, `cart`, `check_in`, `notifications`, a dashboard asking to become a
     member's (`action: device_link`) and an unknown hint: no action. The dashboard has no such screens.

   The page asks for the one thing with `REQUEST_PLACE` (`REQUEST_CONVERSATION` and `REQUEST_WATCH`
   for those two) and the screen takes it once (`useRequestedPlace`). The hub shell hands a notice
   about a schedule, a camera, a conversation, a lapsed sign-in or remote access to the classic shell, whose screens
   hold them. A row with no action takes no focus and shows no pointer; "Mark read" on it does from
   the keyboard what a click does.
5. "Mark all read", or opening one notice, marks it read at once and on the Pond with
   `POST /notifications/history/read`; a failure says so on the page. Schedule-run cards keep their
   in-memory read state. The bell counts unread runs plus unread listed notices.

A history read that fails (a dashboard with no paired device, such as one on loopback under
`POND_DEV_ALLOW_LOOPBACK`, gets `403`) shows "could not be loaded" on the page and keeps retrying.

## Setting up push

Without a key the Pond still queues every notice, and a phone receives it the next time it opens
the app, but nothing wakes a sleeping phone. To wake Android phones through Firebase Cloud
Messaging:

1. In the Firebase console for the app's project, create a service-account key (Project settings,
   Service accounts, Generate new private key). It downloads as a JSON file.
2. Put it on the Pond at `<data_dir>/secrets/fcm-service-account.json`, or point
   `POND_FCM_KEY_PATH` at it, and make it readable by the Pond's user only:
   `chmod 600 <data_dir>/secrets/fcm-service-account.json`.
3. Restart the Pond. Startup logs `kind="push_relay_fcm"` when the key is in use, and a WARN
   `kind="push_relay_stubbed"` with the `expected_path` when there is no key or it cannot be read.
   Only the path is logged, never the key.

The wake is data-only (`notification_id`, `category`, `wake: "1"`): no title or body passes through
Google. The phone reads the content from `/pending` or the stream.

To wake iPhones through the Apple Push Notification service:

1. In the Apple Developer account, create a key with Apple Push Notifications service (APNs)
   enabled (Certificates, Identifiers & Profiles, Keys). It downloads once, as a `.p8` file, and
   the page shows its Key ID.
2. Put a JSON file on the Pond at `<data_dir>/secrets/apns-key.json`, or point
   `POND_APNS_KEY_PATH` at it, readable by the Pond's user only:

   ```json
   {
     "team_id": "the 10-character Team ID",
     "key_id": "the key's 10-character Key ID",
     "bundle_id": "io.jarida.gooseonthego",
     "private_key": "-----BEGIN PRIVATE KEY-----\n...the .p8 file's lines...\n-----END PRIVATE KEY-----\n",
     "sandbox": false
   }
   ```

   `sandbox` is `true` for an app built for development, whose tokens belong to Apple's sandbox.
3. Restart the Pond. Startup logs `kind="push_relay_apns"` when the key is in use, and a WARN
   `kind="push_relay_stubbed"` with `reason="no_apple_key"` or `"apple_key_unusable"` otherwise.

iOS throttles silent pushes and drops them for an app the person swiped away, so the iPhone wake is
a visible alert. It says one fixed line, "Something new from your Pond.", and carries the same
`notification_id`, `category` and `wake: "1"`: no notice's title or body passes through Apple.
Repeat wakes for one notice share an `apns-collapse-id`, so they replace each other on the phone.

A Pond with one key wakes that kind of phone only. `pond-server reliability` says which keys are
present, and how many notices were woken, fetched and never fetched.

## What became of a notice

Each queued copy records more than whether it was acknowledged (migration 0102):

| Column | Stamped when |
|---|---|
| `wakes`, `woken_at` | a push wake really left the Pond for this copy, each time |
| `fetched_at` | the phone asked `/pending` for it, or acknowledged it |
| `delivered_at` | the phone acknowledged it (`POST /notifications/{id}/ack`) |
| `shown_at` | the acknowledgement said `{"shown": true}`: the phone put it in front of the person |
| `opened_at` | the phone said the person opened it (`POST /notifications/{id}/opened`) |
| `spoken_at` | the Pond said it in the room because no phone fetched it |

A copy no phone has fetched is woken again after 2 minutes, then at doubling gaps up to an hour,
six wakes in all and for a day at most. A due reminder (`data.speak_if_unfetched`) nobody fetched
within five minutes is said once in the room, outside quiet hours, when
`speak_unfetched_reminders` is on.

## Quiet hours

While the household's quiet hours last and `notices_wait_in_quiet_hours` is on, a copy that is
neither an `alert` nor marked `data.quiet_pass` is held (`held = 1`): no wake, nothing on an open
stream, not listed by `/pending`. When quiet hours end, each phone's held copies become one notice,
"N notices from quiet hours", with a line for each thing that happened: its title and the start of
its text, without its Markdown. Repeats share a line with their count and the last one's time and text
("Late night gate alert, 8 times, last at 03:08: Camera c920 saw someone."), so an alert that went
off all night leaves room for the rest; `action_required` ones share a line only when they say the
same, since "A suggestion" and "Reminder" title unrelated things. Six lines at most, then "and N more". Before 2026-12-24 it
listed titles alone, and a night of one alert read as its name six times. A notice held alone is
handed over as it was raised, with its own id, category and time. Neither is recorded in the
history again (`NotificationSender::hand_over`): what was held is there already, under the time it
happened. A held notice that says why the Pond was
out of reach (`pond_lost_power`, `pond_lost_internet`, marked `data.leads_morning`) leads that notice
instead: its own title, body and tap, with the others listed under "Also from quiet hours". Before
2026-11-22 it was one title in the list, so the length of a night's power cut never reached the
phone. A due reminder and an answer to something
the person just asked for (a form to confirm, a ride offer, a link sent to the phone) are marked to
pass. Unreadable quiet-hour bounds hold nothing.

## Catalogue (2026-10-27)

Every notice the Pond raises on its own. Titles and bodies are English, like every other producer's:
the Pond has no i18n framework yet. `{x}` is filled in. Categories: `info`, `alert`,
`action_required`. "Open" is the `data.open` route hint. System notices also carry `data.kind`, the
name in the first column.

### Household and member notices that existed before

| Kind | Trigger | Title / body | Category | Open | Audience | De-dup |
|---|---|---|---|---|---|---|
| schedule result | a schedule or rule run finishes (`ScheduleResultEvent`) | `Schedule: {label}` / the run's result or error | `info`, `alert` when it failed | `schedule` + ids | household | none per run; skipped when `schedule_result_notify` is off, and when a rule with a `Notify` action completed (that action already spoke); a failure is always announced |
| rule `Notify` action | a sensor, camera or device rule fires, or a routine runs | the rule's own title / body | `alert` | `vision_events` (with `camera_id` for a rule on one camera), `devices` for a sensor or device rule, `schedule` with `schedule_id` for a routine (2026-12-24) | household | the rule's `cooldown_secs` |
| `send_notification` tool | the model calls it | the tool's title / body | the tool's | none | household | none |
| proposal | the proactive reviewer makes a proposal (a reminder from conversation did from 2026-10-27; it is offered as a to-do instead from 2026-11-09) | `A suggestion` / the proposal's summary | `action_required` | `chat`, with the reminder's conversation (2026-11-04) | that member's devices only | one per proposal (`proposal-{id}`); the shared daily proposal cap |
| long task | a member's long task (deep research included) finishes or stops | `Task done: {goal}` / `Task stopped: {goal}`, the answer or the reason | `info` / `alert` | `chat`, with the conversation it was started from (2026-11-04) | the task's owner's devices only | one per task (`long-task-{id}`) |
| agent run | one of a member's agents finished a run with something to say | the agent's name in words (`late-night-gate-alert` is "Late night gate alert") / its summary | `info` | `chat`, with the task's conversation (2026-11-04) | the task's owner's devices only | one per task (`agent-run-{id}`) |
| pairing | a device pairs, or a pairing verification fails | `New device paired` / `Failed pairing attempt` | `info` / `alert` | `devices` | household | failures: one per 10 minutes |
| dashboard link | an unlinked dashboard asks to become a member's (`pond-api/src/device_link.rs`) | `A dashboard asks to be yours` / which one, and where to approve it; the main member is told whose it would become | `action_required` | `devices` with `action: device_link` and `request_id`; passes quiet hours | that member's devices, and the main member's | one each per request; the request lapses after ten minutes |
| dashboard linked by PIN | the recovery PIN linked a dashboard, with no approval | `A dashboard was linked with the recovery PIN` / whose conversations it shows, and what to do if nobody here did it | `alert` | `devices`, where it can be removed | as above | one each per link |
| health check-in | the time a member set for their questions (`pond-core/src/user_data/services/check_ins.rs`) | `Goose has a question for you` / `Open Goose to answer.` | `action_required` | `check_in`; passes quiet hours | that member's devices only | one per time they set; none when already answered, or late |
| cut turn answered | the Pond was stopped in the middle of a reply and finished it on starting again (`answer_cut_turns`, pond-api) | `Goose answered after restarting` / why it is late | `info` | `chat` with that conversation; passes quiet hours | the conversation's member, else the device it was begun on, else the household when it was begun at the Pond | one per message (`cut-turn-{message_id}`) |
| cut turn not repeated | the Pond was stopped in the middle of a reply to a message sent under the phone's own id (`mark_cut_sends`, `tell_of_cut_sends`, pond-api) | `Goose was interrupted` / that part of it may be done | `info` | `chat` with that conversation; passes quiet hours | as for a cut turn answered | one per conversation, for its newest cut message (`cut-turn-{message_id}`) |
| Matter | device added, device left, pairing failed, controller unreachable / back, first-run set-up started / finished | see `pond-adapters-matter/src/notify.rs` | `info` / `alert` | `devices` | household | alerts one per 10 minutes per kind; "back" only after an announced outage; a removal the Pond asked for is silent |
| ride links and offers | `giap-travel` | see [rides and maps](rides-and-maps.md) | | `action` payload | the member who asked | |
| web watch | a watch finds a match (`A match on {watch}`), cannot check its page three times in a row, or the daily digest at 18:00 | the change lines | `info` | `watch` (with `watch_id`; none for a digest across several) | the watch's owner's devices only | one per check with a match; one digest a day. A match is also said aloud to an owner who opted in ([web watches](web-watch-and-exploration.md)) |
| POST form | `read_web_page` is asked for a POST form | `Send this form to {site}?` / its fields and values | `action_required` | `action: form_confirm` with `id` | the member who asked | one per ask; it lapses unsent after 15 minutes |
| to-do reminder | a hook of a reminder (or of a to-do Goose need not ask about) fires: a time, a repeat, a place, a Pond event or a connector event (`pond-server/src/hooks_runner.rs`) | `Reminder: {text}` / the notes, else the hook's sentence (`When you get home`) | `info` | `todos` with `todo_id` | the to-do's owner's devices only | one per to-do per pass; an event hook stays quiet 10 minutes after firing |
| to-do check-in | a hook of a to-do with `ask` fires, or its follow-up after a not-yet comes (at the snooze, else 09:00 member time) | Goose's question (`Did you call the garage about the Fielder?`) / how to answer | `action_required` | `action: todo_checkin` with `todo_id`, `text`, `label`, and `todos` | the to-do's owner's devices only | at most three asks per to-do, then it stays open unasked |
| to-do offer | memory extraction lifted a dated mention from a member's chat (`reminders`) | `Add '{text}' to your to-dos for {day}?` / what they said and the time Goose worked out | `action_required` | `action: todo_offer` with `reminder_id`, `text`, `when_said`, `due_at`, `label`, and `todos` | that member's devices only | one per mention (`todo-offer-{reminder_id}`); counts toward the shared daily proposal cap |
| deliverable ready | the idea engine settles a deliverable `ready` (a first version, or a refresh that changed something) or `unsure` (`pond-server/src/engine_runner/notices.rs`) | `Ready: {title}`, `Updated: {title}` or `Ready, not fully checked: {title}` / its first sentence, or what the refresh changed | `info` | `deliverable` with `deliverable_id` | the anchor's owner's devices only | one per version (`deliverable-{id}-{version}`); said in the room when no phone fetches it; also a line in their Goose thread |
| questions | a batch of questions about an anchor passed its check | `Questions about {anchor}` / the first question, and how many more | `action_required` | `questions` with `anchor_id` and `batch_id` | the anchor's owner's devices only | one per batch (`questions-{batch_id}`) |
| interest questions | the engine's tick finds guessed interests seen on three separate days, or liked, that were never asked about (`engine_runner/interests.rs`) | `Things you keep coming back to` / `You keep coming back to {topic}. Should I follow it for you?`, and how many more | `action_required` | `questions` with `batch_id` | that member's devices only | one per batch (`questions-{batch_id}`); one batch a day, four questions at most; an interest is asked about once |
| Budget offer | a member holds three money pictures while their Budget agent is off (`engine_runner/capture.rs`) | `Keep a record of what you spend?` / how many receipts they sent, and that a no deletes them | `action_required` | none; `action: agent_offer` with `agent: budget` and `label`, answered with `PUT /me/agents/budget` | that member's devices only | once: the switch moves to `offered` and is never offered again |

### System notices (2026-10-27)

Raised through `SystemNotices` (`crates/pond-core/src/mcp/services/system_notices.rs`); the wording is
`SystemEvent::notification` (`crates/pond-core/src/mcp/domain/system_notice.rs`), and where each is
noticed is `crates/pond-server/src/system_notices.rs` unless the table says otherwise.

| Kind | Trigger | Title / body | Category | Open | De-dup |
|---|---|---|---|---|---|
| `model_downloaded` | a model or picture add-on download finishes (`model_acquisition::run`, pond-api) | `Model downloaded` / `"{model}" finished downloading and is ready to use.` (add-on: `Picture support downloaded` / `"{model}" can now read pictures.`) | `info` | `models` | one per transfer; two requests for one file share one transfer |
| `model_download_failed` | a download ends in error | `Model download failed` / `{what} did not finish downloading: {reason}. Try again from the Models screen.` | `alert` | `models` | one per transfer; a pause or a cancel is the household's own doing and says nothing |
| `startup_problems` | `serve` started, but speech recognition, spoken replies, or a saved extension did not | `The Pond started with problems` / one sentence per failed part | `alert` | `extensions` when an extension failed, else `models` | once per distinct set of failed parts a day, across restarts (`<data_dir>/.startup_notice.json`); a clean start forgets it. An extension the household adds later and that fails is shown to them where they added it, not pushed |
| `disk_low` | free space on the data directory's disk below the larger of 2 GB and 5 % of the disk, for two readings 5 minutes apart | `The Pond is running out of space` / `Only {free} of {total} is free on the Pond's disk. ...` | `alert` | `models` | recovers only 1 GB above the mark; a new low within 6 hours of the last announcement waits out the 6 hours |
| `disk_recovered` | free space back above the mark plus 1 GB, after an announced `disk_low` | `The Pond has space again` / `{free} is free on the Pond's disk again.` | `info` | `models` | only after an announced outage |
| `remote_access_down` | remote access on and registered, and the helper not `Running` for 5 minutes | `Remote access stopped` / `This Pond cannot be reached from outside the home. ...` | `alert` | `remote_access` | one per outage; a restart blip under 5 minutes is silent; a new outage within an hour of the last announcement waits out the hour |
| `remote_access_sign_in` | as above, with the helper in `NeedsLogin` or `NeedsMachineAuth` | `Remote access needs signing in` / `... Sign it in again ...` | `action_required` | `remote_access` | as above |
| `remote_access_restored` | `Running` again after an announced outage | `Remote access is working again` | `info` | `remote_access` | only after an announced outage; switching remote access off during one forgets it silently |
| `pond_lost_power` | `serve` started after a run that never reached its graceful stop, on a new boot id (`.pond_running` left behind; `pond-infra/src/host_run.rs`) | `Your Pond lost power` / `Your Pond lost power and was off for about {N}. It is running again.` (no coordinator answer: `... and has started again.`) | `info` | `reliability` (2026-12-24) | once per start; waits up to 15 minutes for the remote-access coordinator's account of how long it was off ([remote access](../remote-access.md#why-the-pond-is-offline)), then goes without a duration |
| `pond_lost_internet` | the remote-access coordinator answers a status report with a `network_loss` outage of 2 minutes or more that ended during this run (`InternetCuts`, `network/domain/pond_status.rs`) | `Your Pond lost its internet connection` / `Your Pond could not reach the internet for about {N}, so it could not be reached from outside the home. It is connected again.` | `info` | `reliability` (2026-12-24) | once per outage, as the coordinator timed it; the first answer of a run only records what is already known; shorter drops are silent |
| `device_removed` | `DELETE /devices/{id}` removed a device that held a session (pond-api `unregister_device`) | `Device removed` / `"{name}" was removed from this Pond and can no longer reach it. ...` | `alert` | `devices` | one per removal; every paired phone but the one that removed it (`broadcast_except`); the removed device's access is revoked first; a device with no session is not news |
| `sign_in_expired` | an account provider refused the Pond's saved refresh token, and the Pond forgot it (OAuth refresh tick) | `Sign in to {provider} again` / `{provider} refused this Pond's saved sign-in ...` | `action_required` | `extensions` (2026-12-24) | once: the forgotten token is never refreshed again |

Notes on the remote-access notices: a phone away from home reaches the Pond only through remote
access, so while it is down the push wake arrives but `/pending` cannot be fetched; the notice is
read once the phone is home or remote access is back. Members at home see it at once.

Notes on the outages: both carry `ended_at_unix` and `lasted_secs`, the coordinator's times, when it
timed them, and each leaves a `pond_outage` line with the same in the event log even when the household
has these notices off (2026-12-24). The reliability report's list of cuts (`GET /admin/reliability`)
is built from those lines and the notice history, and takes a cut's end from `ended_at_unix`, never
from when the row was written, unless the row is from before rows said.

A power cut the coordinator has not timed is still announced on the same schedule, with
`ended_at_unix: null` and a `pond_outage_untimed` line. Its `pond_outage` line follows once its end is
known (`take_dated_power_cut` in `network/services/pond_status_reports.rs`): from the coordinator if
it answers after all, else, once the kernel says the clock is synchronised
(`pond-server/src/host_clock.rs`, Linux only), as that clock less the host's uptime. With remote access
on, that second way first gives the coordinator 4 more minutes. A Pond that stops before then does not
record the cut.

### Switches

- `schedule_result_notify` (dashboard: "Tell me when a task finishes"): off, no schedule or rule
  run reaches the phones. Before 2026-10-27 nothing read it.
- `system_notices_enabled` (dashboard: "Tell me when something needs attention"): off, no system
  notice is sent except `device_removed`, which is a security notice and always sent. A failed
  settings read sends the notice.

### Not notified, by design

- Camera and vision events: a motion or face event is for a rule to act on. A household that wants
  one on the phone writes a vision automation with a `Notify` action. A default notice would push
  every passer-by.
- Suggestions composed from memories: questions served when someone opens the app, not news.
- Sensor readings and device state changes: through rules only.
- What a camera saw or heard, a parcel or a delivery at the door included: through rules, agents and
  to-dos only. The rule's notice opens that camera's events, an extra camera's by its own name.
- A camera that stops answering, and one that is back: in the log only (`supervisor.rs`,
  `pond-adapters-vision`), so there is no notice to open anything.
- A device signing itself out: the device did it.
- Updates: the Pond has no update channel.

### Open product decision

`device_removed` goes to every paired phone in the household (except the actor), the conservative
default. Whether only the removed device's owner, or only household admins, should hear it is open.

### The app

The phone validates `open` against its own allow-list (`services/notification-link.ts` in
goose-on-the-go) and ignores a value it does not know, opening where it was. A `chat` hint with a
`session_id` opens that conversation from goose-on-the-go `fix/notification-popup-and-open` on. `models`, `extensions`
and `remote_access` open the app's Models, Extensions and Remote access screens from
goose-on-the-go `feature/notification-open-system-screens` on; an older app ignores them.
`my_pond` opens My Pond from goose-on-the-go `fix/unlock-notice-opens-my-pond` on; before it the
unlock notice opened Devices. `reliability` and `vision_events` are ignored by an app older
than they are.
