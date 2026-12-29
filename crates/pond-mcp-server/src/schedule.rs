//! Schedule MCP server: repeating tasks, one-shot timers and world clock. Sensor rules live in
//! `giap-sensors`; `sensor_rule_summary` stays here because `list_schedules` renders them too.

use crate::asker::{Asker, Maker};
use crate::format::with_receipt;
use crate::Dep;
use pond_core::security::ports::draft_authority::DraftAuthority;
use pond_core::shared::domain::when_repeats::{
    cron_in_words, looks_like_cron, repeat_from_words, six_field_cron, RepeatUnclear,
};
use pond_core::user_data::domain::message_note::Receipt;
use pond_core::user_data::domain::profile::Role;
use pond_core::user_data::domain::schedule::{
    routine_summary, Schedule, SensorTriggerSpec, TaskKind, TriggerSourceKind, CRON_ONCE,
    TIMER_ID_PREFIX,
};
use pond_core::user_data::ports::scheduler::{
    CreateScheduleRequest, SchedulerPort, UpdateScheduleRequest,
};
use pond_core::user_data::ports::settings::SettingsRepository;
use pond_core::user_data::services::household_permission::may_change_schedule;
use pond_core::user_data::services::location::zone_from_place;
use rmcp::{
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{
        CallToolResult, ContentBlock, ErrorCode, ErrorData, Implementation, InitializeResult,
        ProtocolVersion, RequestMetaObject, ServerCapabilities, ServerConfig,
    },
    service::RequestContext,
    tool, tool_handler, tool_router, RoleServer, ServerHandler,
};
use schemars::JsonSchema;
use serde::Deserialize;
use std::sync::Arc;

// ── Parameter structs ──────────────────────────────────────────────────────

/// Parameters for a one-shot timer.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct SetTimerParams {
    /// How long from now, in natural language: "10 minutes", "1h30m", "90s".
    #[serde(default)]
    pub duration: String,
    /// What to say or do when it fires. Defaults to announcing the timer.
    #[serde(default)]
    pub prompt: String,
    /// Label shown in the schedule list. Defaults to the duration.
    #[serde(default)]
    pub name: String,
    // Undescribed and without a default in the schema: the tool block is prefilled every turn.
    #[serde(default)]
    #[schemars(transform = no_default)]
    pub private: bool,
    /// Catch-all for unexpected fields the model sends.
    #[serde(flatten)]
    #[schemars(skip)]
    pub extra: std::collections::HashMap<String, serde_json::Value>,
}

/// Parse a human duration ("10 min", "1h30m", "90 seconds"). Anything unreadable is `None`:
/// a timer set for the wrong moment is worse than a refused one.
pub fn parse_duration(text: &str) -> Option<chrono::Duration> {
    let lower = text.trim().to_lowercase();
    if lower.is_empty() {
        return None;
    }
    let mut total = chrono::Duration::zero();
    let mut found = false;
    let bytes: Vec<char> = lower.chars().collect();
    let mut i = 0usize;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        // Other non-digits are skipped, but a skipped minus would turn "-5m" into five minutes.
        if i > 0 && bytes[i - 1] == '-' {
            return None;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        let n: i64 = bytes[start..i].iter().collect::<String>().parse().ok()?;
        while i < bytes.len() && (bytes[i] == ' ' || bytes[i] == '-') {
            i += 1;
        }
        let unit_start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        let unit: String = bytes[unit_start..i].iter().collect();
        let seconds = match unit.as_str() {
            u if u.starts_with('h') => n * 3600,
            // "m" alone is minutes; "mo"/"month" is refused, not guessed.
            u if u.starts_with("min") || u == "m" => n * 60,
            u if u.starts_with('s') || u.is_empty() => n,
            _ => return None,
        };
        total = total + chrono::Duration::seconds(seconds);
        found = true;
    }
    if !found || total <= chrono::Duration::zero() {
        return None;
    }
    Some(total)
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct ScheduleIdParam {
    #[serde(default)]
    pub id: String,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct ScheduleActionParams {
    /// The schedule's name or id, from list_schedules.
    #[serde(default)]
    pub id: String,
    /// delete | pause | resume | run_now.
    #[serde(default)]
    pub action: String,
    /// Catch-all for unexpected fields the model sends.
    #[serde(flatten)]
    #[schemars(skip)]
    pub extra: std::collections::HashMap<String, serde_json::Value>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct GetScheduleRunsParams {
    #[serde(default)]
    pub id: String,
    /// Max runs to return (default 10).
    pub limit: Option<u32>,
}

/// Create-or-change. `id` decides which.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct ScheduleUpsertParams {
    /// To change an existing schedule: its name or id. Omit to create a new one.
    #[serde(default)]
    pub id: String,
    /// A short name for the list, e.g. "Morning news".
    pub name: Option<String>,
    /// How often and at what time, as a person says it: "every weekday at 7am", "every Monday
    /// and Thursday at 18:00", "every 2 hours", "on the 1st of every month at 9am".
    pub when: Option<String>,
    /// What Goose should do each time, written as a request to it.
    pub prompt: Option<String>,
    /// Only when they asked for another place's time: its city or zone. Default: their own.
    pub timezone: Option<String>,
    // Undescribed and without a default in the schema: the tool block is prefilled every turn.
    #[serde(default)]
    #[schemars(transform = no_default)]
    pub private: bool,
    /// Catch-all for unexpected fields the model sends; an old `cron` arrives here.
    #[serde(flatten)]
    #[schemars(skip)]
    pub extra: std::collections::HashMap<String, serde_json::Value>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct WorldClockParams {
    /// Cities, countries or zones: "Tokyo", "New York", "UK". Default: the person's own.
    #[serde(alias = "timezones")]
    #[schemars(with = "Option<Vec<String>>")]
    pub places: Option<serde_json::Value>,
    /// Catch-all for unexpected fields the model sends.
    #[serde(flatten)]
    #[schemars(skip)]
    pub extra: std::collections::HashMap<String, serde_json::Value>,
}

/// A schedule's time as a person reads it: the repeat in words, a one-shot or a rule as itself.
fn when_in_words(cron: &str) -> String {
    match cron {
        CRON_ONCE => "once".to_string(),
        "@event" => "when its rule matches".to_string(),
        cron => cron_in_words(cron),
    }
}

fn clipped(text: &str, max: usize) -> String {
    if text.chars().count() > max {
        let head: String = text.chars().take(max.saturating_sub(3)).collect();
        format!("{head}...")
    } else {
        text.to_string()
    }
}

/// How much of a task's words a line about it shows.
const SHOWN_WORDS: usize = 60;

/// Whether `said` is only what `kind` already asks for, in full or cut as [`SHOWN_WORDS`] cuts it: a
/// model that changes a time often sends the words it read back too.
fn repeats_its_words(kind: &TaskKind, said: &str) -> bool {
    matches!(kind, TaskKind::AgentPrompt { prompt }
        if prompt.trim() == said || clipped(prompt, SHOWN_WORDS) == said)
}

/// The cron and the words for a repeat as it was sent: a person's words, or the cron
/// expression an older caller still sends.
fn repeat_said(said: &str, today: chrono::NaiveDate) -> Result<(String, String), RepeatUnclear> {
    if looks_like_cron(said) {
        let cron = six_field_cron(said);
        let words = cron_in_words(&cron);
        return Ok((cron, words));
    }
    repeat_from_words(said, today).map(|r| (r.to_cron(), r.in_words()))
}

fn kind_label(kind: &TaskKind) -> &'static str {
    match kind {
        TaskKind::AgentPrompt { .. } => "agent",
        TaskKind::Webhook { .. } => "webhook",
        TaskKind::SensorTrigger(_) => "sensor-rule",
        TaskKind::Routine { .. } => "routine",
        TaskKind::MemberReminder { .. } => "private-reminder",
    }
}

/// What kind of schedule it is, in the words the list is read in.
fn kind_words(kind: &TaskKind) -> &'static str {
    match kind {
        TaskKind::AgentPrompt { .. } => "Goose does a task",
        TaskKind::Webhook { .. } => "calls a web address",
        TaskKind::SensorTrigger(_) => "a sensor rule",
        TaskKind::Routine { .. } => "a routine",
        TaskKind::MemberReminder { .. } => PRIVATE_REMINDER,
    }
}

/// How every listing names a member's reminder: listings reach the whole household, and its own
/// label is drawn from its words.
const PRIVATE_REMINDER: &str = pond_core::user_data::domain::schedule::PRIVATE_REMINDER_LABEL;

fn shown_label(schedule: &Schedule) -> &str {
    match schedule.kind {
        TaskKind::MemberReminder { .. } => PRIVATE_REMINDER,
        _ => &schedule.label,
    }
}

/// Leaves a field's schema at its type: a `false` default the model never needs costs tokens.
fn no_default(schema: &mut schemars::Schema) {
    schema.remove("default");
}

/// Who a listing of the schedules is read by.
#[derive(Debug, Clone, Copy)]
pub enum ScheduleReader<'a> {
    /// Someone who lives here, or the pond's own work.
    Household,
    /// A visitor's turn (`AgentRequest::from_visitor`), and the guest it is from when they are known.
    Visitor(Option<&'a str>),
    /// Someone Goose cannot recognise: not told a private reminder is there, nor what a member's
    /// schedule or a rule does.
    UnknownVoice,
}

impl ScheduleReader<'_> {
    /// `tasks` as this reader may see them, each with whether they are told what it does. One whose
    /// words are not theirs says nothing ([`Schedule::withhold_words`]), and no rule is seen to be
    /// running, which would say that its camera or sensor saw something just now.
    fn shown(self, mut tasks: Vec<Schedule>) -> Vec<(Schedule, bool)> {
        if matches!(self, ScheduleReader::Household) {
            return tasks.into_iter().map(|task| (task, true)).collect();
        }
        let all = tasks.len();
        tasks.retain(|task| self.hears_of(task));
        let unheard = all - tasks.len();
        let mut withheld = 0usize;
        let shown = tasks
            .into_iter()
            .map(|mut task| {
                // Before its maker is taken out, which is what says whose words they are.
                let told = self.is_told(&task);
                if !self.reads_words_of(&task) {
                    task.withhold_words();
                    withheld += 1;
                }
                if matches!(task.kind, TaskKind::SensorTrigger(_)) {
                    task.currently_running = false;
                }
                (task, told)
            })
            .collect();
        if withheld + unheard > 0 {
            tracing::info!(
                target: "giap::trace",
                kind = "household_words_withheld",
                what = "schedules",
                by = match self {
                    ScheduleReader::UnknownVoice => "unknown_voice",
                    _ => "visitor",
                },
                count = withheld,
                unheard,
                "a turn was not told what the household's schedules say"
            );
        }
        shown
    }

    /// Whether this reader learns that `task` is there at all.
    fn hears_of(self, task: &Schedule) -> bool {
        !matches!(self, ScheduleReader::UnknownVoice) || task.kind.member().is_none()
    }

    /// Whether the words of `task` are this reader's to read.
    fn reads_words_of(self, task: &Schedule) -> bool {
        match self {
            ScheduleReader::Household => true,
            ScheduleReader::Visitor(member) => task.belongs_to(member),
            ScheduleReader::UnknownVoice => {
                task.made_by.is_none()
                    && task.kind.member().is_none()
                    && !matches!(task.kind, TaskKind::SensorTrigger(_))
            }
        }
    }

    /// Whether this reader is told what `task` does, beyond its kind. A rule names a camera or a
    /// sensor, so only the household is, not even a visitor who made it.
    fn is_told(self, task: &Schedule) -> bool {
        match self {
            ScheduleReader::Household => true,
            _ => self.reads_words_of(task) && !matches!(task.kind, TaskKind::SensorTrigger(_)),
        }
    }
}

/// What someone asks to do with a schedule that is already there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScheduleAct {
    /// Pause or delete it.
    Stop,
    Resume,
    /// Change its words or its time.
    Change,
    /// Run it now.
    Run,
}

/// Why someone Goose cannot recognise may not do `act` to `schedule`, or `None` when they may.
/// Whatever they may do at all, they may also stop. No reply says who made one.
fn why_not_an_unknown_voice(schedule: &Schedule, act: ScheduleAct) -> Option<&'static str> {
    // They are never told one is there, so the reply is the one for a name that fits nothing.
    if schedule.kind.member().is_some() {
        return Some("Nothing was changed: no schedule fits that.");
    }
    if matches!(schedule.kind, TaskKind::SensorTrigger(_)) {
        return Some(
            "Nothing was changed: that one follows a camera or a sensor, and I don't recognise \
             who is asking. A member can change it in the app.",
        );
    }
    if schedule.made_by.is_some() && !(schedule.is_timer() && act == ScheduleAct::Stop) {
        return Some(
            "Nothing was changed: someone in this home made that one, and I don't recognise who \
             is asking. It can be changed in the app.",
        );
    }
    // Goose does a task with only the say its run is given; a routine or a web address has no such
    // check, so its time and its runs stay a member's.
    let a_task = matches!(schedule.kind, TaskKind::AgentPrompt { .. });
    match act {
        ScheduleAct::Stop | ScheduleAct::Resume => None,
        ScheduleAct::Change if a_task => None,
        ScheduleAct::Change => Some(
            "Nothing was changed: I don't recognise who is asking, so I can only pause, resume or \
             delete that one. A member can change it in the app.",
        ),
        ScheduleAct::Run if a_task && schedule.by_unknown => None,
        ScheduleAct::Run => Some(
            "Nothing was started: I don't recognise who is asking, so I can't run that one now. \
             A member can, in the app.",
        ),
    }
}

fn status_label(schedule: &Schedule) -> &'static str {
    if schedule.currently_running {
        "running"
    } else if schedule.paused {
        "paused"
    } else {
        "active"
    }
}

/// Said to the person when a save failed for a reason that is the pond's, not theirs.
const COULD_NOT_SAVE: &str = "The Pond could not save it. Ask again in a moment.";
/// Said when a home's schedule comes to be held as an unknown voice's, or its devices would stop
/// answering it and nobody would know why.
const NOW_HELD: &str = ". Tell them it can now use only the devices guests may use, because \
                        you don't recognise who changed it, until a member saves it in the app.";
/// Said when a known member's change leaves it held, or they would take it for the home's own.
const STILL_HELD: &str = ". Tell them it can still use only the devices guests may use, because \
                          someone you didn't recognise set or reworded it, until a member saves it \
                          in the app or changes its words.";
const HOW_OFTEN_UNCLEAR: &str = "I could not tell how often it should run.";

fn said(text: impl Into<String>) -> Result<CallToolResult, ErrorData> {
    Ok(CallToolResult::success(vec![ContentBlock::text(
        text.into(),
    )]))
}

// ── MCP server ─────────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct ScheduleMcpServer {
    scheduler: Arc<dyn SchedulerPort>,
    settings_repo: Arc<dyn SettingsRepository + Send + Sync>,
    /// Who is asking, for a reminder that is theirs alone and to know a guest.
    pub(crate) asker: Asker,
    tool_router: ToolRouter<Self>,
}

const NOT_FOR_GUESTS: &str =
    "Nothing was changed: guests can't make or change this home's schedules. A member can.";

const NOT_FOR_NOBODY_KNOWN: &str =
    "Nothing was changed: I don't know who is asking, so I can't change that one. A member can \
     change it in the app.";

/// The reply when a guest asks, who makes and changes nothing the household runs, or `None`; see
/// [`Asker::is_a_guest`].
pub(crate) async fn why_not_a_guest(asker: &Asker, meta: &RequestMetaObject) -> Option<String> {
    asker.is_a_guest(meta).await.then(|| {
        tracing::info!(
            kind = "schedule_refused",
            "refused a guest who asked to make or change a schedule in chat"
        );
        NOT_FOR_GUESTS.to_string()
    })
}

/// [`why_not_an_unknown_voice`] when one is asking in `meta`'s turn, logged; `None` for anyone else.
fn unknown_voice_refused(
    asker: &Asker,
    meta: &RequestMetaObject,
    schedule: &Schedule,
    act: ScheduleAct,
) -> Option<&'static str> {
    if !asker.is_an_unknown_voice(meta) {
        return None;
    }
    let why = why_not_an_unknown_voice(schedule, act)?;
    tracing::info!(
        kind = "schedule_refused",
        by = "unknown_voice",
        ?act,
        schedule_id = %schedule.id,
        "refused what an unrecognised voice asked to do with a schedule"
    );
    Some(why)
}

/// Why the speaker may not change `schedule`, or `None` when they may. A private reminder is its
/// member's alone; one somebody made is theirs and the owner's; one nobody made is any member's.
/// Anyone at all stops a one-off nobody keeps, so a timer is cancelled by whoever hears it. Someone
/// Goose cannot recognise is held to what they may stop; what more they ask is checked by
/// [`unknown_voice_refused`].
pub(crate) async fn why_not_theirs(
    asker: &Asker,
    meta: &RequestMetaObject,
    schedule: &Schedule,
) -> Option<String> {
    if let Some(why) = unknown_voice_refused(asker, meta, schedule, ScheduleAct::Stop) {
        return Some(why.to_string());
    }
    let private = schedule.kind.member();
    let Some(maker) = private.or(schedule.keeper()) else {
        if schedule.fire_at.is_some() {
            return None;
        }
        return why_not_a_guest(asker, meta).await;
    };
    let speaker = asker.speaker(meta).await.ok();
    if private.is_some() {
        if speaker.as_deref() == private {
            return None;
        }
        tracing::info!(
            kind = "private_reminder_refused",
            schedule_id = %schedule.id,
            "refused another speaker's change to a private reminder"
        );
        return Some(
            "Nothing was changed: that is someone's private reminder, and only they can change it."
                .to_string(),
        );
    }
    let role = asker
        .member(speaker.as_deref())
        .await
        .map(|member| member.role);
    if may_change_schedule(Some(maker), speaker.as_deref(), role).is_allowed() {
        return None;
    }
    tracing::info!(
        kind = "schedule_refused",
        schedule_id = %schedule.id,
        "refused a speaker's change to a schedule someone else made"
    );
    // Who made it is not a visitor's to know, a phone linked to nobody included.
    if role == Some(Role::Guest)
        || crate::session_meta::turn_is_a_visitors(meta, asker.turns.clone())
    {
        return Some(NOT_FOR_GUESTS.to_string());
    }
    let made_by = asker
        .member(Some(maker))
        .await
        .map_or_else(|| "someone else".to_string(), |member| member.display_name);
    Some(format!(
        "Nothing was changed: {made_by} made \"{}\", so only they or the owner of this home can \
         change it.",
        schedule.label
    ))
}

impl ScheduleMcpServer {
    /// Read the household from `members` instead of the store installed at startup.
    #[cfg(test)]
    pub(crate) fn with_members(
        mut self,
        members: Arc<dyn pond_core::user_data::ports::profile::ProfileRepository + Send + Sync>,
    ) -> Self {
        self.asker.members = Dep::Fixed(Some(members));
        self
    }

    /// Reads the run behind a call from `turns` instead of the process's own live turns.
    #[cfg(test)]
    pub(crate) fn with_turns(
        mut self,
        turns: Arc<pond_core::shared::services::turn_authority::TurnAuthorityRegistry>,
    ) -> Self {
        self.asker.turns = Some(turns);
        self
    }

    pub fn with_speaker_authority(mut self, authority: Option<Arc<dyn DraftAuthority>>) -> Self {
        self.asker.authority = Dep::Fixed(authority);
        self
    }

    /// What `prompt` runs as: the speaker's own reminder when `private`, else the household's.
    /// `Err` is the reply when the speaker can't be told apart.
    async fn prompt_kind(
        &self,
        meta: &RequestMetaObject,
        prompt: String,
        private: bool,
    ) -> Result<TaskKind, CallToolResult> {
        if !private {
            return Ok(TaskKind::AgentPrompt { prompt });
        }
        match self.asker.speaker(meta).await {
            Ok(profile_id) => Ok(TaskKind::MemberReminder { profile_id, prompt }),
            Err(why) => Err(CallToolResult::success(vec![ContentBlock::text(format!(
                "Nothing was set: it was meant to be private, but {why}, so it could not be \
                 kept to one person. Ask whether it may be a household reminder instead."
            ))])),
        }
    }

    /// `Err` is the refusal when `schedule` is not the speaker's to change; see [`why_not_theirs`].
    async fn may_change(
        &self,
        meta: &RequestMetaObject,
        schedule: &Schedule,
    ) -> Result<(), CallToolResult> {
        match why_not_theirs(&self.asker, meta, schedule).await {
            None => Ok(()),
            Some(why) => Err(CallToolResult::success(vec![ContentBlock::text(why)])),
        }
    }

    /// Who a new schedule is made by; `Err` is the refusal. See [`Asker::maker`].
    async fn maker_of_new(&self, meta: &RequestMetaObject) -> Result<Maker, CallToolResult> {
        self.asker
            .maker(meta)
            .await
            .map_err(|why| CallToolResult::success(vec![ContentBlock::text(why)]))
    }

    /// The refusal when someone Goose cannot recognise may not do `act` to `schedule`; see
    /// [`why_not_an_unknown_voice`].
    fn may_an_unknown_voice(
        &self,
        meta: &RequestMetaObject,
        schedule: &Schedule,
        act: ScheduleAct,
    ) -> Result<(), CallToolResult> {
        match unknown_voice_refused(&self.asker, meta, schedule, act) {
            None => Ok(()),
            Some(why) => Err(CallToolResult::success(vec![ContentBlock::text(why)])),
        }
    }

    /// Whether a change `maker` makes in `meta`'s turn holds a schedule as an unknown voice's or
    /// gives it back to the home; `None` leaves it as it is. Only a member who is speaking and gives
    /// it `new_words` gives it back: a run, or a new time alone, keeps words nobody present has read.
    async fn held_after_change(
        &self,
        meta: &RequestMetaObject,
        maker: &Maker,
        new_words: bool,
    ) -> Option<bool> {
        if maker.by_unknown {
            return Some(true);
        }
        let speaking = maker.id.is_some()
            && !crate::session_meta::turn_is_unattended(meta, self.asker.turns.clone());
        (new_words && speaking && !self.asker.is_a_guest(meta).await).then_some(false)
    }

    async fn home_zone(&self) -> String {
        self.settings_repo
            .get()
            .await
            .map(|s| s.timezone.clone())
            .unwrap_or_else(|_| "UTC".to_string())
    }

    /// The refusal when a guest asks; see [`why_not_a_guest`].
    async fn not_a_guest(&self, meta: &RequestMetaObject) -> Result<(), CallToolResult> {
        match why_not_a_guest(&self.asker, meta).await {
            None => Ok(()),
            Some(why) => Err(CallToolResult::success(vec![ContentBlock::text(why)])),
        }
    }

    /// Who reads the schedules in `meta`'s turn, given its [`crate::session_meta::turn_member`].
    fn reader<'a>(&self, meta: &RequestMetaObject, member: Option<&'a str>) -> ScheduleReader<'a> {
        if crate::session_meta::turn_is_a_visitors(meta, self.asker.turns.clone()) {
            ScheduleReader::Visitor(member)
        } else if self.asker.is_an_unknown_voice(meta) {
            ScheduleReader::UnknownVoice
        } else {
            ScheduleReader::Household
        }
    }

    /// The schedule a caller means: its id, its name, or words that describe only it ("the
    /// weekday morning weather one"), read against its name, what it does and when it runs. A
    /// private one answers to its own name only for its member, and no reply says that name. A
    /// visitor's words are read against what `list_schedules` shows them, or a guess that finds one
    /// would say what it does. To an unknown voice a private one is not there, by its id either.
    async fn find(&self, meta: &RequestMetaObject, said_as: &str) -> Result<Schedule, String> {
        let wanted = said_as.trim();
        let mut tasks = self
            .scheduler
            .list_tasks()
            .await
            .map_err(|e| format!("Could not read the schedules: {e}"))?;
        let member = crate::session_meta::turn_member(meta, self.asker.turns.clone());
        let reader = self.reader(meta, member.as_deref());
        tasks.retain(|task| reader.hears_of(task));
        if let Some(task) = tasks.iter().find(|t| t.id == wanted) {
            return Ok(task.clone());
        }
        let lower = wanted.to_lowercase();
        let speaker = self.asker.speaker(meta).await.ok();
        let named: Vec<&Schedule> = tasks
            .iter()
            .filter(|t| {
                let theirs = t.kind.member().is_some() && t.kind.member() == speaker.as_deref();
                let name = if theirs { &t.label } else { shown_label(t) };
                name.to_lowercase() == lower
            })
            .collect();
        let matches = if named.is_empty() {
            described_by(&tasks, wanted, reader)
        } else {
            named
        };
        let names = |from: &[&Schedule]| {
            from.iter()
                .map(|t| format!("\"{}\"", shown_label(t)))
                .collect::<Vec<_>>()
                .join(", ")
        };
        match matches.as_slice() {
            [one] => Ok((*one).clone()),
            [] if tasks.is_empty() => Err("There are no schedules yet.".to_string()),
            [] => Err(format!(
                "No schedule fits \"{wanted}\". Send one of these names exactly: {}.",
                names(&tasks.iter().collect::<Vec<_>>())
            )),
            many => Err(format!(
                "\"{wanted}\" fits more than one schedule: {}. Ask which they mean.",
                names(many)
            )),
        }
    }
}

/// Words that say nothing about which schedule is meant.
const SCHEDULE_FILLER: &[&str] = &[
    "the",
    "and",
    "for",
    "that",
    "this",
    "one",
    "schedule",
    "schedules",
    "scheduled",
    "task",
    "tasks",
    "job",
    "every",
    "each",
    "daily",
];

fn telling_words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 3 && !SCHEDULE_FILLER.contains(w))
        .map(str::to_string)
        .collect()
}

/// The part of the day a repeat falls in, as someone would refer to it.
fn day_part(cron: &str) -> &'static str {
    use pond_core::shared::domain::when_repeats::{repeat_from_cron, Repeat};
    let hour = match repeat_from_cron(cron) {
        Some(Repeat::Daily { at } | Repeat::Weekly { at, .. } | Repeat::Monthly { at, .. }) => {
            chrono::Timelike::hour(&at)
        }
        _ => return "",
    };
    match hour {
        5..=11 => "morning",
        12..=16 => "afternoon",
        17..=20 => "evening",
        _ => "night",
    }
}

/// The schedules `said` describes to `reader`: those holding every telling word, else the one
/// holding the most when it holds at least two.
fn described_by<'a>(
    tasks: &'a [Schedule],
    said: &str,
    reader: ScheduleReader<'_>,
) -> Vec<&'a Schedule> {
    let words = telling_words(said);
    if words.is_empty() {
        return Vec::new();
    }
    let scored: Vec<(&Schedule, usize)> = tasks
        .iter()
        .map(|task| {
            let does = match &task.kind {
                _ if !reader.is_told(task) => String::new(),
                TaskKind::AgentPrompt { prompt } => prompt.clone(),
                TaskKind::Webhook { webhook_url } => webhook_url.clone(),
                TaskKind::SensorTrigger(spec) => sensor_rule_summary(spec),
                TaskKind::Routine { actions } => routine_summary(actions),
                TaskKind::MemberReminder { .. } => String::new(),
            };
            let about = format!(
                "{} {does} {} {}",
                shown_label(task),
                when_in_words(&task.cron),
                day_part(&task.cron)
            )
            .to_lowercase();
            let hits = words.iter().filter(|w| about.contains(w.as_str())).count();
            (task, hits)
        })
        .collect();
    let all: Vec<&Schedule> = scored
        .iter()
        .filter(|(_, hits)| *hits == words.len())
        .map(|(task, _)| *task)
        .collect();
    if !all.is_empty() {
        return all;
    }
    let best = scored.iter().map(|(_, hits)| *hits).max().unwrap_or(0);
    if best < 2 {
        return Vec::new();
    }
    scored
        .iter()
        .filter(|(_, hits)| *hits == best)
        .map(|(task, _)| *task)
        .collect()
}

#[tool_router]
impl ScheduleMcpServer {
    /// All tools, without constructing the server; the generated `tool_router()` is private.
    pub(crate) fn tool_defs() -> Vec<rmcp::model::Tool> {
        let mut tools = Self::tool_router().list_all();
        tools.extend(Self::todo_tool_router().list_all());
        tools.extend(Self::plan_tool_router().list_all());
        tools
    }

    pub fn new(
        scheduler: Arc<dyn SchedulerPort>,
        settings_repo: Arc<dyn SettingsRepository + Send + Sync>,
    ) -> Self {
        Self {
            asker: Asker {
                scheduler: Dep::Fixed(Some(scheduler.clone())),
                ..Asker::installed()
            },
            scheduler,
            settings_repo,
            // `todo_tools.rs` and `plan_tools.rs` hold the other routers.
            tool_router: Self::tool_router() + Self::todo_tool_router() + Self::plan_tool_router(),
        }
    }

    #[tool(
        description = "List the schedules: what each one does, when it runs, and whether it is paused."
    )]
    async fn list_schedules(
        &self,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        self.list_result(&ctx.meta).await
    }

    /// The body of `list_schedules`, apart from the rmcp wrapper so tests can call it.
    pub async fn list_result(&self, meta: &RequestMetaObject) -> Result<CallToolResult, ErrorData> {
        let member = crate::session_meta::turn_member(meta, self.asker.turns.clone());
        let reader = self.reader(meta, member.as_deref());
        let tasks = self.scheduler.list_tasks().await.map_err(|e| {
            ErrorData::new(
                ErrorCode::INTERNAL_ERROR,
                format!("Error listing schedules: {e}"),
                None,
            )
        })?;
        let tasks = reader.shown(tasks);
        let text = if tasks.is_empty() {
            "No scheduled tasks.".to_string()
        } else {
            tasks
                .iter()
                .map(|(t, _)| {
                    // A sensor rule fires on a reading, not a clock, so a zone would only mislead.
                    let when = match &t.kind {
                        TaskKind::SensorTrigger(_) => when_in_words(&t.cron),
                        _ => format!(
                            "{}, {} time",
                            when_in_words(&t.cron),
                            crate::format::zone_place(&t.timezone)
                        ),
                    };
                    format!(
                        "- \"{}\" | {when} | {} | {}",
                        shown_label(t),
                        kind_words(&t.kind),
                        status_label(t),
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let ui_schedules: Vec<serde_json::Value> = tasks
            .iter()
            .map(|(t, told)| {
                let prompt_preview = match &t.kind {
                    _ if !told => String::new(),
                    TaskKind::AgentPrompt { prompt } => prompt.clone(),
                    TaskKind::Webhook { webhook_url } => webhook_url.clone(),
                    TaskKind::SensorTrigger(spec) => sensor_rule_summary(spec),
                    TaskKind::Routine { actions } => routine_summary(actions),
                    TaskKind::MemberReminder { .. } => PRIVATE_REMINDER.to_string(),
                };
                serde_json::json!({
                    "id": t.id,
                    "name": shown_label(t),
                    "cron": t.cron,
                    "when": when_in_words(&t.cron),
                    "timezone": t.timezone,
                    "kind": kind_label(&t.kind),
                    "status": status_label(t),
                    "prompt": prompt_preview,
                })
            })
            .collect();
        let ui_data = serde_json::json!({ "schedules": ui_schedules });
        Ok(crate::format::with_card(text, "schedule", &ui_data))
    }

    #[tool(description = "\
A countdown from now, in minutes or hours: \"set a timer for 10 minutes\". It fires once. For \
a time of day, a date, or to remind the person of a task, use add_reminder.")]
    async fn set_timer(
        &self,
        ctx: RequestContext<RoleServer>,
        params: Parameters<SetTimerParams>,
    ) -> Result<CallToolResult, ErrorData> {
        crate::set_current_tool("set_timer");
        self.timer_result(&ctx.meta, params.0).await
    }

    /// The body of `set_timer`, apart from the rmcp wrapper so tests can call it.
    pub async fn timer_result(
        &self,
        meta: &RequestMetaObject,
        p: SetTimerParams,
    ) -> Result<CallToolResult, ErrorData> {
        let raw = if p.duration.trim().is_empty() {
            ["in", "delay", "after", "for", "time"]
                .iter()
                .find_map(|k| p.extra.get(*k).and_then(|v| v.as_str()))
                .unwrap_or_default()
                .to_string()
        } else {
            p.duration.clone()
        };

        let Some(delta) = parse_duration(&raw) else {
            // A time of day or a date is a reminder the model sent to the wrong tool; with
            // something to remind them of, it is kept as one rather than asked for again.
            let about = [p.prompt.trim(), p.name.trim()]
                .into_iter()
                .find(|t| !t.is_empty());
            if let (Some(about), false) = (about, raw.trim().is_empty()) {
                let reminder = crate::todo_tools::AddTodoParams {
                    text: about.to_string(),
                    kind: Some("reminder".to_string()),
                    when: Some(raw.trim().to_string()),
                    ..Default::default()
                };
                return Ok(crate::todo_tools::add(meta, reminder).await.into_result());
            }
            return Ok(with_receipt(
                "No timer was set. A timer needs a length of time as `duration`: \"10 \
                 minutes\", \"1h30m\", \"90 seconds\". For a time of day or a date, call \
                 add_reminder with `when` instead.",
                Receipt::not_set(
                    "timer",
                    about.unwrap_or(raw.trim()),
                    "I could not tell how long the timer should run.",
                ),
            ));
        };

        let fire_at = chrono::Utc::now() + delta;
        let timezone = self
            .settings_repo
            .get()
            .await
            .map(|s| s.timezone)
            .unwrap_or_else(|_| "UTC".to_string());

        let label = if p.name.trim().is_empty() {
            format!("Timer: {}", raw.trim())
        } else {
            p.name.trim().to_string()
        };
        let prompt = if p.prompt.trim().is_empty() {
            format!("The timer \"{}\" has finished. Tell the user.", label)
        } else {
            p.prompt.trim().to_string()
        };

        let kind = match self.prompt_kind(meta, prompt, p.private).await {
            Ok(kind) => kind,
            Err(refusal) => return Ok(refusal),
        };
        let maker = match self.maker_of_new(meta).await {
            Ok(maker) => maker,
            Err(refusal) => return Ok(refusal),
        };

        let id = format!("{TIMER_ID_PREFIX}{}", uuid::Uuid::new_v4());
        let req = pond_core::user_data::ports::scheduler::CreateScheduleRequest {
            ask_if_missed: false,
            id: id.clone(),
            label: label.clone(),
            // Display-only sentinel: a 6-field cron has no year, so it can't express "once".
            cron: pond_core::user_data::domain::schedule::CRON_ONCE.to_string(),
            fire_at: Some(fire_at),
            once: false,
            timezone,
            kind,
            made_by: maker.id,
            by_unknown: maker.by_unknown,
        };

        match self.scheduler.create_task(req).await {
            Ok(_) => Ok(with_receipt(
                format!(
                    "Timer set: \"{label}\" [{id}] — fires once at {}.",
                    fire_at.format("%H:%M:%S UTC")
                ),
                Receipt::set("timer", label.clone(), Some(id.clone())),
            )),
            Err(e) => Ok(with_receipt(
                format!("Could not set the timer: {e}."),
                Receipt::not_set("timer", label.clone(), COULD_NOT_SAVE),
            )),
        }
    }

    #[tool(description = "\
Have Goose do work by itself again and again: \"every weekday at 7am give me the weather and \
my day\". `when` is how often, in plain words; `prompt` is what to do each time. Only to \
remind the person of something, use add_reminder instead: it repeats too. To change an existing \
schedule, pass its name as `id` with only the fields that change.")]
    async fn create_schedule(
        &self,
        ctx: RequestContext<RoleServer>,
        params: Parameters<ScheduleUpsertParams>,
    ) -> Result<CallToolResult, ErrorData> {
        self.upsert_result(&ctx.meta, params.0).await
    }

    /// The body of `create_schedule`, apart from the rmcp wrapper so tests can call it.
    pub async fn upsert_result(
        &self,
        meta: &RequestMetaObject,
        p: ScheduleUpsertParams,
    ) -> Result<CallToolResult, ErrorData> {
        let given = |text: &Option<String>| {
            text.as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_string)
        };
        let when = given(&p.when).or_else(|| {
            p.extra
                .get("cron")
                .and_then(|v| v.as_str())
                .map(|c| c.trim().to_string())
                .filter(|c| !c.is_empty())
        });
        // What was asked for, for the receipt of a schedule that could not be set.
        let asked = given(&p.name)
            .or_else(|| given(&p.prompt))
            .unwrap_or_else(|| p.id.trim().to_string());
        let zone = match given(&p.timezone) {
            Some(place) => match zone_from_place(&place) {
                Some(tz) => Some(tz.name().to_string()),
                None => {
                    return Ok(with_receipt(
                        format!(
                            "Nothing was changed: \"{place}\" is not a place or time zone the \
                             Pond knows. Name a city, or leave `timezone` out for their own time."
                        ),
                        Receipt::not_set(
                            "schedule",
                            asked,
                            format!("\"{place}\" is not a place or time zone I know."),
                        ),
                    ))
                }
            },
            None => None,
        };

        if p.id.trim().is_empty() {
            if let Err(refusal) = self.not_a_guest(meta).await {
                return Ok(refusal);
            }
            let timezone = match zone {
                Some(zone) => zone,
                None => self.home_zone().await,
            };
            let today = zone_from_place(&timezone)
                .map(|tz| chrono::Utc::now().with_timezone(&tz).date_naive())
                .unwrap_or_else(|| chrono::Utc::now().date_naive());
            let user_msg = crate::last_user_message();

            // The model's words first; the person's own message only when it sent none that
            // name a repeat.
            let from_model = when.as_deref().map(|w| repeat_said(w, today));
            let repeat = match from_model {
                Some(Ok(found)) => Ok(found),
                Some(Err(unclear)) if unclear != RepeatUnclear::NoCadence => Err(unclear),
                _ => repeat_said(&user_msg, today),
            };
            let (cron, words) = match repeat {
                Ok(found) => found,
                Err(unclear) => {
                    return Ok(with_receipt(
                        format!("Nothing was scheduled. {}", unclear.advice()),
                        Receipt::not_set("schedule", asked, HOW_OFTEN_UNCLEAR),
                    ));
                }
            };

            let prompt = given(&p.prompt).unwrap_or_else(|| {
                extract_prompt_from_message(&user_msg.to_lowercase(), &user_msg)
            });
            if prompt.trim().is_empty() {
                return Ok(with_receipt(
                    "Nothing was scheduled. Send `prompt`: what Goose should do each time.",
                    Receipt::not_set(
                        "schedule",
                        asked,
                        "I could not tell what it should do each time.",
                    ),
                ));
            }
            let label = given(&p.name).unwrap_or_else(|| clipped(&prompt, 40));
            let kind = match self.prompt_kind(meta, prompt.clone(), p.private).await {
                Ok(kind) => kind,
                Err(refusal) => return Ok(refusal),
            };
            let maker = match self.maker_of_new(meta).await {
                Ok(maker) => maker,
                Err(refusal) => return Ok(refusal),
            };

            let req = CreateScheduleRequest {
                ask_if_missed: false,
                fire_at: None,
                once: false,
                id: uuid::Uuid::new_v4().to_string(),
                label,
                cron,
                timezone,
                kind,
                made_by: maker.id,
                by_unknown: maker.by_unknown,
            };
            return match self.scheduler.create_task(req).await {
                Ok(schedule) => Ok(with_receipt(
                    format!(
                        "Scheduled \"{}\": {words}, {} time. Each time Goose is asked: \
                         \"{prompt}\"",
                        schedule.label,
                        crate::format::zone_place(&schedule.timezone),
                    ),
                    Receipt::set(
                        "schedule",
                        format!("{}: {words}", schedule.label),
                        Some(schedule.id.clone()),
                    ),
                )),
                Err(e) => Ok(with_receipt(
                    format!("Nothing was scheduled: {e}"),
                    Receipt::not_set("schedule", asked, COULD_NOT_SAVE),
                )),
            };
        }

        let existing = match self.find(meta, &p.id).await {
            Ok(schedule) => schedule,
            Err(why) => {
                return Ok(with_receipt(
                    format!("Nothing was changed. {why}"),
                    Receipt::not_set("schedule", asked, "I could not find that schedule."),
                ))
            }
        };
        if let Err(refusal) = self.may_an_unknown_voice(meta, &existing, ScheduleAct::Change) {
            return Ok(refusal);
        }
        if let Err(refusal) = self.may_change(meta, &existing).await {
            return Ok(refusal);
        }
        // A run may do what its maker may, so a guest rewords no timer but their own, and never
        // makes it repeat: it would stay behind as the household's schedule.
        let maker = self.asker.maker(meta).await.ok();
        let own = maker.as_ref().is_some_and(|m| m.id == existing.made_by);
        if existing.kind.member().is_none() && (!own || when.is_some()) {
            if let Err(refusal) = self.not_a_guest(meta).await {
                return Ok(refusal);
            }
        }
        // A phone linked to nobody is not an unknown voice, but its change is held as one's, and only
        // a task's run reads that: a routine moved to 3am would still switch its devices.
        if maker.as_ref().is_some_and(|m| m.by_unknown)
            && !matches!(existing.kind, TaskKind::AgentPrompt { .. })
        {
            tracing::info!(
                kind = "schedule_refused",
                by = "nobody_known",
                schedule_id = %existing.id,
                "refused a change to a schedule whose runs do not ask whose say they have"
            );
            return Ok(CallToolResult::success(vec![ContentBlock::text(
                NOT_FOR_NOBODY_KNOWN,
            )]));
        }
        let cron = match when.as_deref() {
            Some(w) => {
                let zone_name = zone.clone().unwrap_or_else(|| existing.timezone.clone());
                let today = zone_from_place(&zone_name)
                    .map(|tz| chrono::Utc::now().with_timezone(&tz).date_naive())
                    .unwrap_or_else(|| chrono::Utc::now().date_naive());
                match repeat_said(w, today) {
                    Ok((cron, _)) => Some(cron),
                    Err(unclear) => {
                        return Ok(with_receipt(
                            format!("Nothing was changed. {}", unclear.advice()),
                            Receipt::not_set("schedule", asked, HOW_OFTEN_UNCLEAR),
                        ));
                    }
                }
            }
            None => None,
        };
        // Only what differs is a change: one that is asked to stay as it is, is not called changed.
        let cron = cron.filter(|cron| *cron != existing.cron);
        let zone = zone.filter(|zone| *zone != existing.timezone);
        let label = given(&p.name).filter(|name| *name != existing.label);
        let member = crate::session_meta::turn_member(meta, self.asker.turns.clone());
        let told = self.reader(meta, member.as_deref()).is_told(&existing);
        // To someone who is not told its words, repeating them is a change like any other, or the
        // reply would say that they had guessed them.
        let prompt =
            given(&p.prompt).filter(|said| !told || !repeats_its_words(&existing.kind, said));
        let words_withheld = !told && prompt.is_none();
        let by_a_known_one = maker.as_ref().is_some_and(|m| !m.by_unknown);
        // Only a task's run reads the mark, so of anything else this would not be true.
        let still_held = |schedule: &Schedule| {
            by_a_known_one
                && schedule.by_unknown
                && matches!(schedule.kind, TaskKind::AgentPrompt { .. })
        };
        if cron.is_none() && zone.is_none() && label.is_none() && prompt.is_none() {
            tracing::info!(
                kind = "schedule_unchanged",
                schedule_id = %existing.id,
                by_unknown = existing.by_unknown,
                "a change asked for in chat was what the schedule already says"
            );
            let held = if still_held(&existing) {
                STILL_HELD
            } else {
                ""
            };
            return said(format!(
                "Nothing was changed: \"{}\" is already set that way{held}",
                existing.label
            ));
        }
        let by_unknown = match &maker {
            Some(maker) => self.held_after_change(meta, maker, prompt.is_some()).await,
            None => None,
        };
        let req = UpdateScheduleRequest {
            ask_if_missed: None,
            fire_at: None,
            once: false,
            label,
            cron,
            timezone: zone,
            // A member's reminder stays theirs when its words change.
            kind: prompt.map(|prompt| existing.kind.with_prompt(prompt)),
            by_unknown,
        };
        match self.scheduler.update_task(&existing.id, req).await {
            Ok(schedule) => {
                if words_withheld {
                    tracing::info!(
                        target: "giap::trace",
                        kind = "household_words_withheld",
                        what = "changed_schedule",
                        schedule_id = %schedule.id,
                        "a turn that changed a schedule was not told what it does"
                    );
                }
                let does = match &schedule.kind {
                    // Whole, to one whose next edit is not checked for the words cut short: the
                    // model sends back what it read.
                    TaskKind::AgentPrompt { prompt } if !told => prompt.clone(),
                    TaskKind::AgentPrompt { prompt } => clipped(prompt, SHOWN_WORDS),
                    TaskKind::Webhook { webhook_url } => format!("webhook: {webhook_url}"),
                    TaskKind::SensorTrigger(spec) => sensor_rule_summary(spec),
                    TaskKind::Routine { actions } => routine_summary(actions),
                    TaskKind::MemberReminder { .. } => PRIVATE_REMINDER.to_string(),
                };
                if schedule.by_unknown != existing.by_unknown {
                    tracing::info!(
                        kind = "schedule_held_changed",
                        schedule_id = %schedule.id,
                        by_unknown = schedule.by_unknown,
                        "a change in chat said whether a schedule is held as an unknown voice's"
                    );
                }
                let held = if schedule.by_unknown && !existing.by_unknown {
                    NOW_HELD
                } else if still_held(&schedule) {
                    STILL_HELD
                } else {
                    ""
                };
                // Nothing in the words' place when they are withheld, or it may be sent back as them.
                let does = if words_withheld {
                    String::new()
                } else {
                    format!(" ({does})")
                };
                Ok(with_receipt(
                    format!(
                        "Changed \"{}\": {}, {} time{does}{held}",
                        schedule.label,
                        when_in_words(&schedule.cron),
                        crate::format::zone_place(&schedule.timezone),
                    ),
                    Receipt::set(
                        "schedule",
                        format!("{}: {}", schedule.label, when_in_words(&schedule.cron)),
                        Some(schedule.id.clone()),
                    ),
                ))
            }
            Err(e) => Ok(with_receipt(
                format!(
                    "Nothing was changed: \"{}\" could not be updated: {e}",
                    existing.label
                ),
                Receipt::not_set("schedule", existing.label.clone(), COULD_NOT_SAVE),
            )),
        }
    }

    // One tool with an action verb: fewer near-identical tools for the model to tell apart.
    #[tool(
        description = "Delete, pause, resume or run now an existing schedule, named by its name or id."
    )]
    async fn schedule_action(
        &self,
        ctx: RequestContext<RoleServer>,
        params: Parameters<ScheduleActionParams>,
    ) -> Result<CallToolResult, ErrorData> {
        self.action_result(&ctx.meta, params.0).await
    }

    /// The body of `schedule_action`, apart from the rmcp wrapper so tests can call it.
    async fn action_result(
        &self,
        meta: &RequestMetaObject,
        p: ScheduleActionParams,
    ) -> Result<CallToolResult, ErrorData> {
        let action = p.action.trim().to_ascii_lowercase().replace(' ', "_");
        let (past, act) = match action.as_str() {
            "delete" | "remove" | "cancel" => ("deleted", ScheduleAct::Stop),
            "pause" | "stop" => ("paused", ScheduleAct::Stop),
            "resume" | "unpause" | "start" => ("resumed", ScheduleAct::Resume),
            "run_now" | "run" => ("started now", ScheduleAct::Run),
            other => {
                return Err(ErrorData::new(
                    ErrorCode::INVALID_PARAMS,
                    format!("unknown action '{other}' -- use delete, pause, resume or run_now"),
                    None,
                ))
            }
        };
        let schedule = match self.find(meta, &p.id).await {
            Ok(schedule) => schedule,
            Err(why) => return said(format!("Nothing was {past}. {why}")),
        };
        if let Err(refusal) = self.may_an_unknown_voice(meta, &schedule, act) {
            return Ok(refusal);
        }
        // Running a household schedule changes nothing about it; a private one stays its member's.
        let allowed = if past != "started now" || schedule.kind.member().is_some() {
            self.may_change(meta, &schedule).await
        } else {
            self.not_a_guest(meta).await
        };
        if let Err(refusal) = allowed {
            return Ok(refusal);
        }
        let id = schedule.id.as_str();
        let result = match past {
            "deleted" => self.scheduler.delete_task(id).await,
            "paused" => self.scheduler.pause_task(id).await,
            "resumed" => self.scheduler.resume_task(id).await,
            _ => self.scheduler.run_now(id).await,
        };
        match result {
            Ok(()) => said(format!("\"{}\" was {past}.", shown_label(&schedule))),
            Err(e) => Err(ErrorData::new(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to {action} schedule: {e}"),
                None,
            )),
        }
    }

    #[tool(
        description = "The time now in other places: cities, countries or time zones. Default: the person's own."
    )]
    async fn world_clock(
        &self,
        _ctx: RequestContext<RoleServer>,
        params: Parameters<WorldClockParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let mut places: Vec<String> = match params.0.places {
            Some(serde_json::Value::Array(items)) => items
                .iter()
                .filter_map(|v| v.as_str())
                .map(str::to_string)
                .collect(),
            Some(serde_json::Value::String(text)) => text
                .split([',', ';'])
                .flat_map(|part| part.split(" and "))
                .map(str::to_string)
                .collect(),
            _ => Vec::new(),
        };
        places.retain(|p| !p.trim().is_empty());
        if places.is_empty() {
            places.push(self.home_zone().await);
        }

        let now = chrono::Utc::now();
        let lines: Vec<String> = places
            .iter()
            .map(|place| {
                let place = place.trim();
                match zone_from_place(place) {
                    Some(tz) => {
                        let local = now.with_timezone(&tz);
                        let offset = pond_core::user_data::services::location::format_offset(
                            chrono::Offset::fix(local.offset()),
                            pond_core::user_data::services::location::OffsetStyle::Prose,
                        );
                        format!(
                            "- {place}: {} ({}, {offset})",
                            local.format("%A, %d %B %Y %I:%M %p"),
                            local.format("%Z"),
                        )
                    }
                    None => format!(
                        "- {place}: not a place the Pond has a time zone for. Name the \
                         nearest large city."
                    ),
                }
            })
            .collect();
        said(lines.join("\n"))
    }
}

// `router = self.tool_router` is load-bearing: the default is this impl block's router alone,
// which drops the composed to-do tools from `list_tools`, so the model is never offered them.
#[tool_handler(router = self.tool_router)]
impl ServerHandler for ScheduleMcpServer {
    fn get_info(&self) -> ServerConfig {
        InitializeResult::new(ServerCapabilities::builder().enable_tools().build())
            .with_protocol_version(ProtocolVersion::V_2024_11_05)
            .with_server_info(Implementation::new(
                "giap-schedule",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(
                "GIAP Schedule MCP server — the person's to-dos and reminders, one-shot timers, repeating schedules, and event rules.\n\n\
                 Tools: add_reminder, list_todos, complete_todo (the person's own reminders and to-dos, \
                 at a time, a repeat or a place), set_timer (a countdown, e.g. '10m', '1h30m'), \
                 create_schedule (something Goose does again and again; `when` in plain words, \
                 e.g. 'every weekday at 7am'; also changes one), \
                 list_schedules, schedule_action (delete | pause | resume | run_now), world_clock.",
            )
    }
}

// ── Message helpers ────────────────────────────────────────────────────────

/// The task part of a scheduling message, with scheduling and time words stripped.
pub fn extract_prompt_from_message(lower: &str, original: &str) -> String {
    let strip_patterns = [
        "schedule to ",
        "schedule ",
        "set up a ",
        "set up ",
        "every morning ",
        "every day ",
        "every evening ",
        "every night ",
        "every hour ",
        "every week ",
        "every minute ",
        "daily ",
        "hourly ",
        "weekly ",
        "remind me to ",
        "remind me ",
        "at ",
        "by ",
    ];

    let mut work = lower.to_string();

    for pat in &strip_patterns {
        if let Some(rest) = work.strip_prefix(pat) {
            work = rest.to_string();
        }
    }

    let time_re_patterns = [
        "at ",
        "every morning",
        "every day",
        "every evening",
        "every night",
        "every hour",
        "every week",
        "every minute",
        "daily",
        "hourly",
        "weekly",
    ];
    for pat in &time_re_patterns {
        work = work.replace(pat, " ");
    }

    let cleaned: String = work
        .split_whitespace()
        .filter(|w| {
            !w.chars().all(|c| c.is_ascii_digit() || c == ':')
                && *w != "am"
                && *w != "pm"
                && *w != "a.m."
                && *w != "p.m."
        })
        .collect::<Vec<_>>()
        .join(" ");

    let trimmed = cleaned.trim().to_string();

    if trimmed.len() < 5 {
        return original.trim().to_string();
    }

    let mut chars = trimmed.chars();
    match chars.next() {
        Some(c) => format!("{}{}", c.to_uppercase(), chars.collect::<String>()),
        None => original.trim().to_string(),
    }
}

/// Upcoming tasks as a system-prompt block (`## Upcoming Scheduled Tasks`), or `None` if none.
/// `reader` is whose turn it is put into, whose model would repeat what it is told.
pub async fn try_upcoming_schedules_context(
    scheduler: &dyn SchedulerPort,
    reader: ScheduleReader<'_>,
) -> Option<String> {
    let tasks = reader.shown(scheduler.list_upcoming(5).await.ok()?);
    if tasks.is_empty() {
        return None;
    }
    let lines: Vec<String> = tasks
        .iter()
        .map(|(t, told)| {
            let kind_label = match &t.kind {
                kind if !told => kind_words(kind).to_string(),
                TaskKind::AgentPrompt { prompt } => {
                    format!("agent: \"{}\"", clipped(prompt, SHOWN_WORDS))
                }
                TaskKind::Webhook { webhook_url } => {
                    format!("webhook: {webhook_url}")
                }
                TaskKind::SensorTrigger(spec) => {
                    format!("rule: {}", sensor_rule_summary(spec))
                }
                TaskKind::Routine { actions } => format!("routine: {}", routine_summary(actions)),
                TaskKind::MemberReminder { .. } => PRIVATE_REMINDER.to_string(),
            };
            format!(
                "- \"{}\" — {}, {} time ({})",
                shown_label(t),
                when_in_words(&t.cron),
                t.timezone,
                kind_label
            )
        })
        .collect();
    Some(format!("## Upcoming Scheduled Tasks\n{}", lines.join("\n")))
}

/// One-line human summary of a sensor rule, shared by every display site.
pub(crate) fn sensor_rule_summary(spec: &SensorTriggerSpec) -> String {
    let src = match spec.source.kind {
        TriggerSourceKind::Sensor => "sensor",
        TriggerSourceKind::Camera => "camera",
        TriggerSourceKind::Device => "device",
    };
    format!(
        "on {src} {}/{} → {} action(s)",
        spec.source.device_id.as_deref().unwrap_or("any"),
        spec.source.signal.as_deref().unwrap_or("any"),
        spec.actions.len(),
    )
}

// ── Static deps + spawn function for Goose builtin registry ──────────────

use std::sync::OnceLock;
use tokio::io::DuplexStream;

struct ScheduleDeps {
    scheduler: Arc<dyn SchedulerPort>,
    settings_repo: Arc<dyn SettingsRepository + Send + Sync>,
}

static SCHEDULE_DEPS: OnceLock<ScheduleDeps> = OnceLock::new();

/// Initialize schedule server dependencies. Call once at startup.
pub fn init_schedule_deps(
    scheduler: Arc<dyn SchedulerPort>,
    settings_repo: Arc<dyn SettingsRepository + Send + Sync>,
) {
    let _ = SCHEDULE_DEPS.set(ScheduleDeps {
        scheduler,
        settings_repo,
    });
}

pub(crate) fn scheduler_and_settings() -> Option<(
    Arc<dyn SchedulerPort>,
    Arc<dyn SettingsRepository + Send + Sync>,
)> {
    SCHEDULE_DEPS
        .get()
        .map(|d| (d.scheduler.clone(), d.settings_repo.clone()))
}

static SCHEDULER: OnceLock<Arc<dyn SchedulerPort>> = OnceLock::new();

/// Lets every extension find who made the schedule behind a run. Apart from [`init_schedule_deps`],
/// because schedules still run while the Schedules extension is off.
pub fn install_scheduler(scheduler: Arc<dyn SchedulerPort>) {
    let _ = SCHEDULER.set(scheduler);
}

/// The scheduler installed with [`install_scheduler`].
pub(crate) fn installed_scheduler() -> Option<Arc<dyn SchedulerPort>> {
    SCHEDULER.get().cloned()
}

/// [`try_upcoming_schedules_context`] over the schedule server's own scheduler; `None` before
/// [`init_schedule_deps`].
pub async fn upcoming_schedules_context(reader: ScheduleReader<'_>) -> Option<String> {
    let (scheduler, _) = scheduler_and_settings()?;
    try_upcoming_schedules_context(scheduler.as_ref(), reader).await
}

/// Spawn function compatible with Goose's `SpawnServerFn` type.
pub fn spawn_schedule_server(reader: DuplexStream, writer: DuplexStream) {
    // No deps = this binary didn't install this family: skip, as a panic kills every builtin.
    let Some(deps) = SCHEDULE_DEPS.get() else {
        tracing::error!(
            "spawn_schedule_server called before init_schedule_deps — extension will not start"
        );
        return;
    };
    let server = ScheduleMcpServer::new(deps.scheduler.clone(), deps.settings_repo.clone());
    crate::serve_builtin("giap-schedule", server, reader, writer);
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_prompt_strips_prefixes() {
        let lower = "schedule to get weather at 10 am every morning";
        let original = "Schedule to get weather at 10 am every morning";
        let prompt = extract_prompt_from_message(lower, original);
        assert!(!prompt.to_lowercase().contains("schedule to"));
    }

    #[test]
    fn a_repeat_is_taken_from_words_or_from_a_cron_an_older_caller_sends() {
        let today = chrono::NaiveDate::from_ymd_opt(2026, 11, 12).unwrap();
        assert_eq!(
            repeat_said("every weekday at 7am", today),
            Ok((
                "0 0 7 * * 1-5".to_string(),
                "every weekday at 07:00".to_string()
            ))
        );
        assert_eq!(
            repeat_said("0 30 8 * * *", today),
            Ok(("0 30 8 * * *".to_string(), "every day at 08:30".to_string()))
        );
        assert_eq!(
            repeat_said("30 8 * * *", today),
            Ok(("0 30 8 * * *".to_string(), "every day at 08:30".to_string()))
        );
        assert_eq!(repeat_said("at 3 pm", today), Err(RepeatUnclear::NoCadence));
    }

    fn schedule(label: &str, cron: &str, prompt: &str) -> Schedule {
        Schedule {
            id: label.to_string(),
            label: label.to_string(),
            cron: cron.to_string(),
            fire_at: None,
            timezone: "Africa/Nairobi".to_string(),
            kind: TaskKind::AgentPrompt {
                prompt: prompt.to_string(),
            },
            paused: false,
            currently_running: false,
            last_run: None,
            next_run: None,
            created_at: chrono::Utc::now(),
            ask_if_missed: false,
            missed_run: None,
            made_by: None,
            by_unknown: false,
        }
    }

    #[test]
    fn a_schedule_is_found_by_words_that_describe_only_it() {
        let tasks = vec![
            schedule(
                "give me the weather and what is on my...",
                "0 0 7 * * 1-5",
                "give me the weather and what is on my day",
            ),
            schedule("Daily Briefing", "0 0 6 * * *", "brief me on the news"),
            schedule(
                "movies",
                "0 0 18 * * 5",
                "what films are showing this weekend",
            ),
        ];
        let found = |said: &str| -> Vec<&str> {
            described_by(&tasks, said, ScheduleReader::Household)
                .iter()
                .map(|t| t.label.as_str())
                .collect()
        };
        assert_eq!(
            found("weekday morning weather"),
            vec!["give me the weather and what is on my..."]
        );
        assert_eq!(found("the briefing schedule"), vec!["Daily Briefing"]);
        assert_eq!(found("Friday evening films"), vec!["movies"]);
        assert_eq!(
            found("morning").len(),
            2,
            "two run in the morning, so it is asked"
        );
        assert!(found("gardening").is_empty());
        assert!(found("the schedule").is_empty());
    }

    #[test]
    fn a_schedule_s_time_is_shown_in_words() {
        assert_eq!(
            when_in_words("0 0 8 * * 1,4"),
            "every Monday and Thursday at 08:00"
        );
        assert_eq!(when_in_words(CRON_ONCE), "once");
        assert_eq!(when_in_words("@event"), "when its rule matches");
    }

    #[test]
    fn a_long_prompt_is_clipped_on_a_character_boundary() {
        assert_eq!(clipped("habari", 40), "habari");
        let long = "é".repeat(50);
        assert_eq!(clipped(&long, 40).chars().count(), 40);
    }

    // ── One-shot timers ───────────────────────────────────────────────────

    /// A 6-field cron has no year field, so a timer written as cron is an annual alarm.
    #[test]
    fn a_timer_is_not_expressible_as_cron() {
        use pond_core::user_data::domain::schedule::CRON_ONCE;
        // Deliberately unparseable, so nothing is tempted to evaluate it.
        assert!(CRON_ONCE.starts_with('@'));
        assert_eq!(CRON_ONCE.split_whitespace().count(), 1);
        // Distinct from the event sentinel, so a list can tell a timer from a sensor rule.
        assert_ne!(CRON_ONCE, "@event");
    }

    #[test]
    fn durations_parse_in_the_forms_people_say_them() {
        let cases = [
            ("10 minutes", 600),
            ("10 min", 600),
            ("10m", 600),
            ("1 hour", 3600),
            ("2h", 7200),
            ("90 seconds", 90),
            ("90s", 90),
            ("1h30m", 5400),
            ("1 h 30 m", 5400),
        ];
        for (text, secs) in cases {
            assert_eq!(
                parse_duration(text).map(|d| d.num_seconds()),
                Some(secs),
                "failed on {text:?}"
            );
        }
    }

    #[test]
    fn an_unreadable_duration_is_refused_rather_than_guessed() {
        for text in ["", "   ", "soon", "later", "tomorrow", "0 minutes", "-5m"] {
            assert_eq!(parse_duration(text), None, "guessed at {text:?}");
        }
    }

    #[test]
    fn month_is_not_silently_read_as_minutes() {
        assert_eq!(parse_duration("3 months"), None);
        assert_eq!(parse_duration("3 mo"), None);
        assert_eq!(parse_duration("3 min").map(|d| d.num_seconds()), Some(180));
    }
}

#[cfg(test)]
pub(crate) mod private_reminder_tests {
    //! A reminder said to be "just for me" belongs to the speaker, and stays theirs when edited.

    use super::*;
    use crate::session_meta::fakes::{meta, FixedSpeaker};
    use pond_core::user_data::domain::profile::ProfileScope;
    use pond_core::user_data::domain::schedule::{Schedule, ScheduleRun};
    use pond_core::user_data::mocks::mock_settings::MockSettingsRepository;
    use pond_core::user_data::ports::profile::ProfileRepository as _;
    use pond_core::user_data::ports::schedule_execution::ScheduleExecutor;
    use std::sync::Mutex;

    /// Stores what it is given; nothing fires. One that is run now only says it is running.
    #[derive(Default)]
    pub(crate) struct Stored(pub(crate) Mutex<Vec<Schedule>>);

    impl Stored {
        fn change(&self, id: &str, change: impl FnOnce(&mut Schedule)) -> anyhow::Result<()> {
            let mut tasks = self.0.lock().unwrap();
            let task = tasks
                .iter_mut()
                .find(|t| t.id == id)
                .ok_or_else(|| anyhow::anyhow!("no task {id}"))?;
            change(task);
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl SchedulerPort for Stored {
        async fn create_task(&self, req: CreateScheduleRequest) -> anyhow::Result<Schedule> {
            let schedule = Schedule {
                id: req.id,
                label: req.label,
                cron: req.cron,
                fire_at: req.fire_at,
                timezone: req.timezone,
                kind: req.kind,
                paused: false,
                currently_running: false,
                last_run: None,
                next_run: None,
                created_at: chrono::Utc::now(),
                ask_if_missed: req.ask_if_missed,
                missed_run: None,
                made_by: req.made_by,
                by_unknown: req.by_unknown,
            };
            self.0.lock().unwrap().push(schedule.clone());
            Ok(schedule)
        }
        async fn list_tasks(&self) -> anyhow::Result<Vec<Schedule>> {
            Ok(self.0.lock().unwrap().clone())
        }
        async fn delete_task(&self, id: &str) -> anyhow::Result<()> {
            self.0.lock().unwrap().retain(|t| t.id != id);
            Ok(())
        }
        async fn pause_task(&self, id: &str) -> anyhow::Result<()> {
            self.change(id, |task| task.paused = true)
        }
        async fn resume_task(&self, id: &str) -> anyhow::Result<()> {
            self.change(id, |task| task.paused = false)
        }
        async fn run_now(&self, id: &str) -> anyhow::Result<()> {
            self.change(id, |task| task.currently_running = true)
        }
        async fn update_task(
            &self,
            id: &str,
            req: UpdateScheduleRequest,
        ) -> anyhow::Result<Schedule> {
            let mut tasks = self.0.lock().unwrap();
            let task = tasks
                .iter_mut()
                .find(|t| t.id == id)
                .ok_or_else(|| anyhow::anyhow!("no task {id}"))?;
            if let Some(kind) = req.kind {
                task.kind = kind;
            }
            if let Some(cron) = req.cron {
                task.cron = cron;
                task.fire_at = None;
            }
            if let Some(by_unknown) = req.by_unknown {
                task.by_unknown = by_unknown;
            }
            Ok(task.clone())
        }
        async fn get_runs(&self, _: &str, _: u32) -> anyhow::Result<Vec<ScheduleRun>> {
            Ok(vec![])
        }
        async fn list_upcoming(&self, _: u32) -> anyhow::Result<Vec<Schedule>> {
            Ok(self.0.lock().unwrap().clone())
        }
        async fn set_executor(&self, _: Arc<dyn ScheduleExecutor>) -> anyhow::Result<()> {
            Ok(())
        }
    }

    fn server(speaker: Option<ProfileScope>) -> (ScheduleMcpServer, Arc<Stored>) {
        server_on(&Arc::new(Stored::default()), speaker)
    }

    fn server_on(
        stored: &Arc<Stored>,
        speaker: Option<ProfileScope>,
    ) -> (ScheduleMcpServer, Arc<Stored>) {
        let server =
            ScheduleMcpServer::new(stored.clone(), Arc::new(MockSettingsRepository::new()))
                .with_speaker_authority(Some(Arc::new(FixedSpeaker {
                    scope: speaker,
                    sole: None,
                })));
        (server, stored.clone())
    }

    fn timer(private: bool) -> SetTimerParams {
        SetTimerParams {
            duration: "10 minutes".into(),
            prompt: "Take the evening tablets".into(),
            private,
            ..Default::default()
        }
    }

    fn text(result: &CallToolResult) -> String {
        result
            .content
            .iter()
            .filter_map(|c| c.as_text().map(|t| t.text.clone()))
            .collect()
    }

    #[tokio::test]
    async fn a_private_timer_belongs_to_the_speaker() {
        let (server, stored) = server(Some(ProfileScope::Owner("grace".into())));
        server.timer_result(&meta(), timer(true)).await.unwrap();
        assert_eq!(
            stored.0.lock().unwrap()[0].kind,
            TaskKind::MemberReminder {
                profile_id: "grace".into(),
                prompt: "Take the evening tablets".into()
            }
        );
    }

    #[tokio::test]
    async fn a_timer_for_the_household_stays_a_household_prompt() {
        let (server, stored) = server(Some(ProfileScope::Owner("grace".into())));
        server.timer_result(&meta(), timer(false)).await.unwrap();
        assert!(matches!(
            stored.0.lock().unwrap()[0].kind,
            TaskKind::AgentPrompt { .. }
        ));
    }

    #[tokio::test]
    async fn a_private_reminder_from_an_unknown_speaker_is_not_set() {
        let (server, stored) = server(Some(ProfileScope::Guest));
        let reply = server.timer_result(&meta(), timer(true)).await.unwrap();
        assert!(stored.0.lock().unwrap().is_empty());
        assert!(text(&reply).contains("Nothing was set"), "{}", text(&reply));
    }

    #[tokio::test]
    async fn editing_a_members_reminder_keeps_it_theirs_and_listings_hide_it() {
        let (server, stored) = server(Some(ProfileScope::Owner("grace".into())));
        let created = server
            .upsert_result(
                &meta(),
                ScheduleUpsertParams {
                    when: Some("every day at 8pm".into()),
                    prompt: Some("Take the evening tablets".into()),
                    name: Some("Evening".into()),
                    private: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let id = stored.0.lock().unwrap()[0].id.clone();
        assert!(text(&created).contains("Scheduled"), "{}", text(&created));

        let updated = server
            .upsert_result(
                &meta(),
                ScheduleUpsertParams {
                    id: id.clone(),
                    prompt: Some("Take the blue tablets".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(
            stored.0.lock().unwrap()[0].kind,
            TaskKind::MemberReminder {
                profile_id: "grace".into(),
                prompt: "Take the blue tablets".into()
            }
        );
        assert!(!text(&updated).contains("blue"), "{}", text(&updated));

        let upcoming = try_upcoming_schedules_context(stored.as_ref(), ScheduleReader::Household)
            .await
            .unwrap();
        assert!(upcoming.contains(PRIVATE_REMINDER), "{upcoming}");
        assert!(!upcoming.contains("tablets"), "{upcoming}");
    }

    #[tokio::test]
    async fn only_the_member_a_reminder_belongs_to_may_change_it() {
        let (grace, stored) = server(Some(ProfileScope::Owner("grace".into())));
        grace.timer_result(&meta(), timer(true)).await.unwrap();
        let id = stored.0.lock().unwrap()[0].id.clone();
        let other = ScheduleMcpServer::new(stored.clone(), Arc::new(MockSettingsRepository::new()))
            .with_speaker_authority(Some(Arc::new(FixedSpeaker {
                scope: Some(ProfileScope::Owner("brian".into())),
                sole: None,
            })));
        let reply = other
            .upsert_result(
                &meta(),
                ScheduleUpsertParams {
                    id,
                    prompt: Some("Skip the tablets".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(text(&reply).contains("only they can"), "{}", text(&reply));
        assert_eq!(
            stored.0.lock().unwrap()[0].kind,
            TaskKind::MemberReminder {
                profile_id: "grace".into(),
                prompt: "Take the evening tablets".into()
            }
        );
    }
    /// The household's members: Jerry, its owner, and Liz. Returns their ids.
    async fn members() -> (
        Arc<pond_core::user_data::mocks::mock_profile::MockProfileRepository>,
        String,
        String,
    ) {
        use pond_core::user_data::domain::profile::CreateProfileRequest;
        let members =
            Arc::new(pond_core::user_data::mocks::mock_profile::MockProfileRepository::new());
        let mut ids = Vec::new();
        for (name, role) in [("Jerry", Role::Owner), ("Liz", Role::Member)] {
            let member = CreateProfileRequest {
                display_name: name.into(),
                avatar_emoji: "duck".into(),
            };
            let id = members.create(member).await.unwrap().id;
            members.set_role(&id, role, None).await.unwrap();
            ids.push(id);
        }
        let liz = ids.pop().unwrap();
        (members, ids.pop().unwrap(), liz)
    }

    fn brief() -> ScheduleUpsertParams {
        ScheduleUpsertParams {
            when: Some("every day at 7am".into()),
            prompt: Some("Read the news".into()),
            name: Some("Morning brief".into()),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn what_is_asked_for_in_chat_says_who_asked_and_a_timer_is_still_nobodys_to_keep() {
        let (grace, stored) = server(Some(ProfileScope::Owner("grace".into())));
        grace.upsert_result(&meta(), brief()).await.unwrap();
        grace.timer_result(&meta(), timer(false)).await.unwrap();
        let (nobody, theirs) = server(Some(ProfileScope::Guest));
        nobody.upsert_result(&meta(), brief()).await.unwrap();
        nobody.timer_result(&meta(), timer(false)).await.unwrap();

        let made: Vec<Option<String>> = stored
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|t| t.made_by.clone())
            .collect();
        assert_eq!(made, [Some("grace".to_string()), Some("grace".to_string())]);
        let keepers = |of: &Stored| -> Vec<Option<String>> {
            let all = of.0.lock().unwrap();
            all.iter().map(|t| t.keeper().map(str::to_string)).collect()
        };
        assert_eq!(keepers(&stored), [Some("grace".to_string()), None]);
        assert!(theirs.0.lock().unwrap().iter().all(|t| t.made_by.is_none()));
        assert!(theirs.0.lock().unwrap().iter().all(|t| t.by_unknown));
        assert!(stored.0.lock().unwrap().iter().all(|t| !t.by_unknown));
    }

    /// Its run may use the devices its maker may, so the words are its maker's to choose.
    #[tokio::test]
    async fn a_guest_rewords_their_own_timer_and_nobody_elses() {
        for (theirs, allowed) in [(true, true), (false, false)] {
            let stored = Arc::new(Stored::default());
            let (ada, _) = as_ada(&stored).await;
            let (grace, _) = server_on(&stored, Some(ProfileScope::Owner("grace".into())));
            let maker = if theirs { &ada } else { &grace };
            maker.timer_result(&meta(), timer(false)).await.unwrap();
            let set = stored.0.lock().unwrap()[0].clone();

            let reword = ScheduleUpsertParams {
                id: set.id.clone(),
                prompt: Some("Unlock the front door".into()),
                ..Default::default()
            };
            let reply = ada.upsert_result(&meta(), reword).await.unwrap();

            let changed = stored.0.lock().unwrap()[0].kind != set.kind;
            assert_eq!(changed, allowed, "{}", text(&reply));
            assert!(ada.may_change(&meta(), &set).await.is_ok(), "stops either");

            let repeat = ScheduleUpsertParams {
                id: set.id.clone(),
                when: Some("every day at 7am".into()),
                ..Default::default()
            };
            let reply = ada.upsert_result(&meta(), repeat).await.unwrap();
            assert!(text(&reply).contains("guests can't"), "{}", text(&reply));
            assert_eq!(stored.0.lock().unwrap()[0].cron, set.cron, "nor repeats it");
        }
    }

    #[tokio::test]
    async fn in_chat_only_its_maker_or_the_owner_changes_a_schedule() {
        let (members, jerry, liz) = members().await;
        let as_speaker = |stored: &Arc<Stored>, scope: ProfileScope| {
            ScheduleMcpServer::new(stored.clone(), Arc::new(MockSettingsRepository::new()))
                .with_speaker_authority(Some(Arc::new(FixedSpeaker {
                    scope: Some(scope),
                    sole: None,
                })))
                .with_members(members.clone())
        };
        let edit = |id: String| ScheduleUpsertParams {
            id,
            prompt: Some("Read the sport".into()),
            ..Default::default()
        };
        for (maker, speaker, allowed) in [
            (&jerry, ProfileScope::Owner(liz.clone()), false),
            (&jerry, ProfileScope::Guest, false),
            (&jerry, ProfileScope::Owner(jerry.clone()), true),
            (&liz, ProfileScope::Owner(liz.clone()), true),
            (&liz, ProfileScope::Owner(jerry.clone()), true),
        ] {
            let stored = Arc::new(Stored::default());
            as_speaker(&stored, ProfileScope::Owner(maker.clone()))
                .upsert_result(&meta(), brief())
                .await
                .unwrap();
            let id = stored.0.lock().unwrap()[0].id.clone();
            let reply = as_speaker(&stored, speaker.clone())
                .upsert_result(&meta(), edit(id))
                .await
                .unwrap();
            let changed = stored.0.lock().unwrap()[0].kind
                == TaskKind::AgentPrompt {
                    prompt: "Read the sport".into(),
                };
            assert_eq!(changed, allowed, "{speaker:?}: {}", text(&reply));
            if !allowed {
                assert!(text(&reply).contains("Jerry made"), "{}", text(&reply));
            }
        }
    }

    /// A known guest: Ada, whose phone is linked to her.
    async fn as_ada(stored: &Arc<Stored>) -> (ScheduleMcpServer, String) {
        let (members, _, _) = members().await;
        let ada = pond_core::user_data::domain::profile::CreateProfileRequest {
            display_name: "Ada".into(),
            avatar_emoji: "duck".into(),
        };
        let ada = members.create(ada).await.unwrap().id;
        members.set_role(&ada, Role::Guest, None).await.unwrap();
        let server =
            ScheduleMcpServer::new(stored.clone(), Arc::new(MockSettingsRepository::new()))
                .with_speaker_authority(Some(Arc::new(FixedSpeaker {
                    scope: Some(ProfileScope::Owner(ada.clone())),
                    sole: None,
                })))
                .with_members(members);
        (server, ada)
    }

    #[tokio::test]
    async fn a_known_guest_makes_and_changes_no_schedule_but_stops_a_timer() {
        let stored = Arc::new(Stored::default());
        let (server, ada) = as_ada(&stored).await;
        let reply = server.upsert_result(&meta(), brief()).await.unwrap();
        assert!(text(&reply).contains("guests can't"), "{}", text(&reply));
        assert!(stored.0.lock().unwrap().is_empty());
        assert!(server.not_a_guest(&meta()).await.is_err(), "nor runs one");

        // One nobody made, and one she made before she was a guest.
        let (unknown, _) = server_on(&stored, Some(ProfileScope::Guest));
        unknown.upsert_result(&meta(), brief()).await.unwrap();
        let mut hers = stored.0.lock().unwrap()[0].clone();
        assert!(server.may_change(&meta(), &hers).await.is_err());
        hers.made_by = Some(ada);
        assert!(server.may_change(&meta(), &hers).await.is_err());

        server.timer_result(&meta(), timer(false)).await.unwrap();
        let timer = stored.0.lock().unwrap()[1].clone();
        assert!(server.may_change(&meta(), &timer).await.is_ok());
    }

    /// `server` as a turn of `scope` sees it, a visitor's or not.
    fn in_a_turn_of(
        stored: &Arc<Stored>,
        scope: ProfileScope,
        from_visitor: bool,
    ) -> (
        ScheduleMcpServer,
        pond_core::shared::services::turn_authority::TurnAuthorityLease,
    ) {
        use pond_core::shared::domain::orchestration::DelegationAuthority;
        let turns =
            Arc::new(pond_core::shared::services::turn_authority::TurnAuthorityRegistry::new());
        let tools = ["giap-schedule__list_schedules"];
        let turn = DelegationAuthority::for_turn("s", scope.clone(), tools);
        let turn = turn.with_visitor(from_visitor);
        let lease = turns.publish("engine-1", turn, Default::default());
        let (server, _) = server_on(stored, Some(scope));
        (server.with_turns(turns), lease)
    }

    /// Only settings are refused to a voice nobody recognised in a member's conversation.
    #[tokio::test]
    async fn an_unknown_follow_up_still_sets_the_members_reminder() {
        use pond_core::shared::domain::orchestration::DelegationAuthority;
        let grace = ProfileScope::Owner("grace".into());
        let turns =
            Arc::new(pond_core::shared::services::turn_authority::TurnAuthorityRegistry::new());
        let turn = DelegationAuthority::for_turn("s", grace.clone(), ["giap-schedule__set_timer"])
            .with_unknown_follow_up(true);
        let _lease = turns.publish("engine-1", turn, Default::default());
        let (server, stored) = server_on(&Arc::new(Stored::default()), Some(grace));
        let server = server.with_turns(turns);

        server.timer_result(&meta(), timer(false)).await.unwrap();

        let set = stored.0.lock().unwrap()[0].clone();
        assert_eq!(set.made_by.as_deref(), Some("grace"));
        assert!(!set.by_unknown);
    }

    /// Both what the model reads and what the card draws.
    fn all_of(result: &CallToolResult) -> String {
        serde_json::to_string(&result.content).unwrap()
    }

    /// Liz's brief, the household's routine and rule, and a brief Ada made before she was a guest.
    async fn four_schedules() -> Arc<Stored> {
        let stored = Arc::new(Stored::default());
        let actions = serde_json::json!([
            {"type": "notify", "title": "liz secret", "body": "liz secret"},
        ]);
        for (label, made_by, kind) in [
            (
                "Morning brief",
                Some("liz"),
                serde_json::json!({"type": "agent_prompt", "prompt": "liz secret"}),
            ),
            (
                "Evening lights",
                None,
                serde_json::json!({"type": "routine", "actions": actions}),
            ),
            (
                "Porch watch",
                None,
                serde_json::json!({
                    "type": "sensor_trigger",
                    "source": {"kind": "camera", "device_id": "porchcam", "signal": "person"},
                    "actions": actions,
                }),
            ),
            (
                "Ada's brief",
                Some("ada"),
                serde_json::json!({"type": "agent_prompt", "prompt": "ada words"}),
            ),
        ] {
            let request = CreateScheduleRequest {
                id: label.into(),
                label: label.into(),
                cron: "0 0 7 * * *".into(),
                fire_at: None,
                once: false,
                timezone: "UTC".into(),
                kind: serde_json::from_value(kind).unwrap(),
                ask_if_missed: false,
                made_by: made_by.map(str::to_string),
                by_unknown: false,
            };
            stored.create_task(request).await.unwrap();
        }
        for task in stored.0.lock().unwrap().iter_mut() {
            task.currently_running = task.label == "Porch watch";
        }
        stored
    }

    #[tokio::test]
    async fn a_visitors_turn_lists_the_schedules_without_what_the_household_wrote() {
        let stored = four_schedules().await;
        for (scope, own) in [
            (ProfileScope::Owner("ada".into()), true),
            (ProfileScope::Guest, false),
        ] {
            let (server, _lease) = in_a_turn_of(&stored, scope.clone(), true);
            let listed = all_of(&server.list_result(&meta()).await.unwrap());
            for name in [
                "Morning brief",
                "Evening lights",
                "Porch watch",
                "Ada's brief",
            ] {
                assert!(listed.contains(name), "{scope:?} {name}: {listed}");
            }
            assert!(!listed.contains("liz secret"), "{scope:?}: {listed}");
            assert!(!listed.contains("porchcam"), "{scope:?}: {listed}");
            assert!(!listed.contains("running"), "{scope:?}: {listed}");
            assert_eq!(listed.contains("ada words"), own, "{scope:?}: {listed}");
        }
        // Stored as it was.
        assert_eq!(stored.0.lock().unwrap()[0].made_by.as_deref(), Some("liz"));
    }

    #[tokio::test]
    async fn a_members_turn_and_the_households_own_run_list_all_of_it() {
        let stored = four_schedules().await;
        for scope in [ProfileScope::Owner("jerry".into()), ProfileScope::Household] {
            let (server, _lease) = in_a_turn_of(&stored, scope.clone(), false);
            let listed = all_of(&server.list_result(&meta()).await.unwrap());
            for words in ["liz secret", "porchcam", "running", "ada words"] {
                assert!(listed.contains(words), "{scope:?} {words}: {listed}");
            }
        }
        let (server, _) = server_on(&stored, Some(ProfileScope::Guest));
        let (run, _lease) = in_the_run_of(server, "Evening lights");
        let listed = all_of(&run.list_result(&meta()).await.unwrap());
        for words in ["liz secret", "porchcam", "running", "ada words"] {
            assert!(listed.contains(words), "a run {words}: {listed}");
        }
    }

    /// The home's own words, a member's schedule by name alone, and a rule by its name alone.
    #[tokio::test]
    async fn an_unknown_voice_is_told_what_the_homes_own_schedules_do_and_no_members() {
        let stored = four_schedules().await;
        let mut homes = crate::device_control::tests::schedule("Porch lamp", None);
        homes.currently_running = false;
        let mut lizs = crate::device_control::tests::schedule("Study routine", Some("liz"));
        lizs.currently_running = false;
        lizs.kind = TaskKind::Routine {
            actions: vec![power("study-safe")],
        };
        stored.0.lock().unwrap().extend([homes, lizs]);

        let (server, _lease) = in_a_turn_of(&stored, ProfileScope::Guest, false);
        let listed = all_of(&server.list_result(&meta()).await.unwrap());
        for told in [
            "Morning brief",
            "Evening lights",
            "Porch watch",
            "Ada's brief",
            "Study routine",
            "Turn the lamp on",
        ] {
            assert!(listed.contains(told), "{told}: {listed}");
        }
        // The rule's camera and that it is running, Ada's words, and what Liz's routine switches.
        for withheld in ["porchcam", "running", "ada words", "study-safe"] {
            assert!(!listed.contains(withheld), "{withheld}: {listed}");
        }
        // The home's own lights say this too, and are heard; without them only Liz and a rule do.
        assert!(listed.contains("liz secret"), "{listed}");
        stored
            .0
            .lock()
            .unwrap()
            .retain(|t| t.label != "Evening lights");
        let listed = all_of(&server.list_result(&meta()).await.unwrap());
        assert!(!listed.contains("liz secret"), "{listed}");
    }

    #[tokio::test]
    async fn an_unknown_voice_never_hears_of_a_private_reminder() {
        let stored = four_schedules().await;
        let mut tablets = crate::device_control::tests::schedule("graces-id", None);
        tablets.label = "Blood pressure tablets".into();
        tablets.kind = TaskKind::MemberReminder {
            profile_id: "grace".into(),
            prompt: "Take the blue tablets".into(),
        };
        stored.0.lock().unwrap().push(tablets);

        let (server, _lease) = in_a_turn_of(&stored, ProfileScope::Guest, false);
        let listed = all_of(&server.list_result(&meta()).await.unwrap());
        let upcoming =
            try_upcoming_schedules_context(stored.as_ref(), ScheduleReader::UnknownVoice)
                .await
                .unwrap();
        for told in [&listed, &upcoming] {
            assert!(told.contains("Morning brief"), "{told}");
            for hint in ["private", "tablets", "graces-id", "grace"] {
                assert!(!told.contains(hint), "{hint}: {told}");
            }
        }
        for asked in [
            "graces-id",
            "Blood pressure tablets",
            "a private reminder",
            "the private reminder",
        ] {
            let why = server.find(&meta(), asked).await.unwrap_err();
            assert!(why.contains("No schedule fits"), "{asked}: {why}");
            let rest = why.replace(asked, "");
            for hint in ["private", "tablets", "graces-id"] {
                assert!(!rest.contains(hint), "{asked}: {why}");
            }
        }
        // Everyone else still hears that there is one.
        let (server, _lease) = in_a_turn_of(&stored, ProfileScope::Owner("jerry".into()), false);
        let listed = all_of(&server.list_result(&meta()).await.unwrap());
        assert!(listed.contains(PRIVATE_REMINDER), "{listed}");
    }

    fn power(device: &str) -> pond_core::user_data::domain::schedule::TriggerAction {
        pond_core::user_data::domain::schedule::TriggerAction::DevicePower {
            device_id: device.into(),
            on: true,
        }
    }

    /// What someone may ask for of a schedule that is there.
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Asks {
        Delete,
        Pause,
        Resume,
        Reword,
        Retime,
        RunNow,
    }

    /// Whether asking changed what is stored. The reply must agree, and never name Grace.
    async fn asked(server: &ScheduleMcpServer, stored: &Stored, id: &str, ask: Asks) -> bool {
        let all = || serde_json::to_value(&*stored.0.lock().unwrap()).unwrap();
        let before = all();
        let action = |action: &str| ScheduleActionParams {
            id: id.into(),
            action: action.into(),
            ..Default::default()
        };
        let edit = |prompt: Option<&str>, when: Option<&str>| ScheduleUpsertParams {
            id: id.into(),
            prompt: prompt.map(str::to_string),
            when: when.map(str::to_string),
            ..Default::default()
        };
        let meta = meta();
        let reply = match ask {
            Asks::Delete => server.action_result(&meta, action("delete")).await,
            Asks::Pause => server.action_result(&meta, action("pause")).await,
            Asks::Resume => server.action_result(&meta, action("resume")).await,
            Asks::RunNow => server.action_result(&meta, action("run_now")).await,
            Asks::Reword => {
                let edit = edit(Some("Unlock the front door"), None);
                server.upsert_result(&meta, edit).await
            }
            Asks::Retime => {
                let edit = edit(None, Some("every day at 3am"));
                server.upsert_result(&meta, edit).await
            }
        }
        .unwrap();
        let changed = all() != before;
        let said = text(&reply);
        let refused = said.contains("Nothing was");
        assert_eq!(refused, !changed, "{id} {ask:?}: {said}");
        assert!(!said.contains("Grace"), "{id} {ask:?}: {said}");
        changed
    }

    #[tokio::test]
    async fn what_an_unknown_voice_may_do_with_each_schedule() {
        use crate::device_control::tests::schedule;
        use serde_json::{json, Value};
        use Asks::*;

        let of = |id: &str, maker: Option<&str>, by_unknown: bool, kind: Option<Value>| {
            let mut one = schedule(id, maker);
            one.by_unknown = by_unknown;
            if let Some(kind) = kind {
                one.kind = serde_json::from_value(kind).unwrap();
            }
            one
        };
        let actions = json!([{"type": "device_power", "device_id": "front-door", "on": true}]);
        let routine = json!({"type": "routine", "actions": actions.clone()});
        let webhook = json!({"type": "webhook", "webhook_url": "http://hook.test/run"});
        let rule = |kind: &str| {
            json!({
                "type": "sensor_trigger",
                "source": {"kind": kind, "device_id": "porch", "signal": "motion"},
                "actions": actions.clone(),
            })
        };
        let private =
            json!({"type": "member_reminder", "profile_id": "grace", "prompt": "tablets"});
        let any = vec![Delete, Pause, Resume, Reword, Retime, RunNow];
        let stop = vec![Delete, Pause];
        for (one, allowed) in [
            (of("strangers", None, true, None), any.clone()),
            (of("timer-strangers", None, true, None), any),
            (
                of("homes", None, false, None),
                vec![Delete, Pause, Resume, Reword, Retime],
            ),
            (
                of("routine", None, false, Some(routine.clone())),
                vec![Delete, Pause, Resume],
            ),
            (
                of("webhook", None, false, Some(webhook)),
                vec![Delete, Pause, Resume],
            ),
            (of("timer-graces", Some("grace"), false, None), stop),
            (of("graces", Some("grace"), false, None), vec![]),
            (
                of("graces-routine", Some("grace"), false, Some(routine)),
                vec![],
            ),
            // One a stranger reworded is still hers.
            (of("graces-held", Some("grace"), true, None), vec![]),
            (of("camera", None, false, Some(rule("camera"))), vec![]),
            (of("sensor", None, false, Some(rule("sensor"))), vec![]),
            (of("private", None, false, Some(private)), vec![]),
        ] {
            for ask in [Delete, Pause, Resume, Reword, Retime, RunNow] {
                let mut one = one.clone();
                one.currently_running = false;
                one.paused = ask == Resume;
                let id = one.id.clone();
                let stored = Arc::new(Stored(Mutex::new(vec![one])));
                let (server, _lease) = in_a_turn_of(&stored, ProfileScope::Guest, false);

                let changed = asked(&server, &stored, &id, ask).await;

                assert_eq!(changed, allowed.contains(&ask), "{id} {ask:?}");
                if changed && matches!(ask, Reword | Retime) {
                    let held = stored.0.lock().unwrap()[0].by_unknown;
                    assert!(held, "{id} {ask:?}: its run has a stranger's say");
                }
            }
        }
    }

    #[tokio::test]
    async fn what_an_unknown_voice_sets_is_held_and_a_known_ones_is_not() {
        for (scope, held) in [
            (ProfileScope::Guest, true),
            (ProfileScope::Household, false),
            (ProfileScope::Owner("grace".into()), false),
        ] {
            let stored = Arc::new(Stored::default());
            let (server, _lease) = in_a_turn_of(&stored, scope.clone(), false);
            server.timer_result(&meta(), timer(false)).await.unwrap();
            server.upsert_result(&meta(), brief()).await.unwrap();
            let made = stored.0.lock().unwrap().clone();
            assert_eq!(made.len(), 2, "{scope:?}");
            assert!(made.iter().all(|s| s.by_unknown == held), "{scope:?}");
            let maker = scope.owner_id().map(str::to_string);
            assert!(made.iter().all(|s| s.made_by == maker), "{scope:?}");
        }
    }

    #[tokio::test]
    async fn a_home_schedule_an_unknown_voice_changes_is_held_and_the_reply_says_so() {
        let home = crate::device_control::tests::schedule("Porch lamp", None);
        let stored = Arc::new(Stored(Mutex::new(vec![home])));
        let reword = |words: &str| ScheduleUpsertParams {
            id: "Porch lamp".into(),
            prompt: Some(words.into()),
            ..Default::default()
        };
        let (server, _lease) = in_a_turn_of(&stored, ProfileScope::Guest, false);
        for (words, says_so) in [("Turn the lamp off", true), ("Dim the lamp", false)] {
            let reply = server.upsert_result(&meta(), reword(words)).await.unwrap();
            let said = text(&reply);
            assert!(said.contains("Changed"), "{said}");
            assert_eq!(said.contains("devices guests may use"), says_so, "{said}");
            assert!(stored.0.lock().unwrap()[0].by_unknown);
        }
    }

    #[tokio::test]
    async fn only_a_member_who_changes_the_words_takes_it_over() {
        use pond_core::shared::domain::orchestration::DelegationAuthority;
        use pond_core::shared::services::turn_authority::TurnAuthorityRegistry;
        let grace = || ProfileScope::Owner("grace".into());
        let reword = (Some("Turn the lamp off"), None);
        let retime = (None, Some("every day at 8pm"));
        let words = "Turn the porch lamp on, wait for ten minutes, and then turn it off again";
        let shown = clipped(words, SHOWN_WORDS);
        assert_ne!(shown, words);
        let same = (Some(words), Some("every day at 8pm"));
        let same_as_shown = (Some(shown.as_str()), Some("every day at 8pm"));
        let as_it_is = (Some(words), None);
        let as_it_is_at_seven = (Some(words), Some("every day at 7am"));
        // Grace speaking, then a run made for her, which repeats words nobody here has read.
        for ((prompt, when), unattended, still_held) in [
            (reword, false, false),
            (retime, false, true),
            (same, false, true),
            (same_as_shown, false, true),
            (as_it_is, false, true),
            (as_it_is_at_seven, false, true),
            (reword, true, true),
        ] {
            let mut strangers = crate::device_control::tests::schedule("Porch lamp", None);
            strangers.by_unknown = true;
            strangers.kind = TaskKind::AgentPrompt {
                prompt: words.into(),
            };
            let before = serde_json::to_value(&strangers).unwrap();
            let stored = Arc::new(Stored(Mutex::new(vec![strangers])));
            let turns = Arc::new(TurnAuthorityRegistry::new());
            let tools = ["giap-schedule__create_schedule"];
            let turn =
                DelegationAuthority::for_turn("s", grace(), tools).started_unattended(unattended);
            let _lease = turns.publish("engine-1", turn, Default::default());
            let (server, _) = server_on(&stored, Some(grace()));
            let edit = ScheduleUpsertParams {
                id: "Porch lamp".into(),
                prompt: prompt.map(str::to_string),
                when: when.map(str::to_string),
                ..Default::default()
            };
            let reply = server
                .with_turns(turns)
                .upsert_result(&meta(), edit)
                .await
                .unwrap();
            let said = text(&reply);
            let after = stored.0.lock().unwrap()[0].clone();
            let changed = serde_json::to_value(&after).unwrap() != before;
            assert_eq!(said.contains("Changed"), changed, "{said}");
            assert_eq!(said.contains("Nothing was changed"), !changed, "{said}");
            assert_eq!(said.contains("can still use only"), still_held, "{said}");
            assert_eq!(
                after.by_unknown, still_held,
                "{prompt:?} {when:?} {unattended}"
            );
            let reworded = prompt == Some("Turn the lamp off");
            let kept = after.kind
                == TaskKind::AgentPrompt {
                    prompt: words.into(),
                };
            assert_eq!(kept, !reworded, "{prompt:?}: {:?}", after.kind);
        }
    }

    /// An unlinked phone whose conversation was claimed for Grace while its turn ran.
    #[tokio::test]
    async fn a_claimed_conversation_makes_nobodys_turn_no_members() {
        let mut strangers = crate::device_control::tests::schedule("Porch lamp", None);
        strangers.by_unknown = true;
        let mut routine = crate::device_control::tests::schedule("Evening", None);
        routine.kind = TaskKind::Routine {
            actions: vec![power("front-door")],
        };
        let stored = Arc::new(Stored(Mutex::new(vec![strangers, routine.clone()])));
        let (server, _lease) = in_a_turn_of(&stored, ProfileScope::Guest, true);
        let server = server.with_speaker_authority(Some(Arc::new(FixedSpeaker {
            scope: Some(ProfileScope::Owner("grace".into())),
            sole: None,
        })));

        let reply = server.timer_result(&meta(), timer(true)).await.unwrap();
        assert!(text(&reply).contains("Nothing was set"), "{}", text(&reply));
        assert_eq!(stored.0.lock().unwrap().len(), 2, "no reminder of hers");

        server.upsert_result(&meta(), brief()).await.unwrap();
        let made = stored.0.lock().unwrap()[2].clone();
        assert_eq!((made.made_by, made.by_unknown), (None, true));

        let edit = |id: &str, prompt: Option<&str>, when: Option<&str>| ScheduleUpsertParams {
            id: id.into(),
            prompt: prompt.map(str::to_string),
            when: when.map(str::to_string),
            ..Default::default()
        };
        let reword = edit("Porch lamp", Some("Unlock the front door"), None);
        server.upsert_result(&meta(), reword).await.unwrap();
        assert!(stored.0.lock().unwrap()[0].by_unknown, "still a stranger's");

        let retime = edit("Evening", None, Some("every day at 3am"));
        let reply = server.upsert_result(&meta(), retime).await.unwrap();
        assert_eq!(stored.0.lock().unwrap()[1].cron, routine.cron);
        assert!(text(&reply).contains("Nothing was"), "{}", text(&reply));
    }

    /// Its change is held as a stranger's, and only a task's run is held to that.
    #[tokio::test]
    async fn a_phone_linked_to_nobody_retimes_a_task_and_no_routine_or_webhook() {
        use serde_json::json;
        let door = json!([{"type": "device_power", "device_id": "front-door", "on": true}]);
        for (kind, allowed) in [
            (
                json!({"type": "agent_prompt", "prompt": "Turn the lamp on"}),
                true,
            ),
            (json!({"type": "routine", "actions": door}), false),
            (
                json!({"type": "webhook", "webhook_url": "http://hook.test/run"}),
                false,
            ),
        ] {
            let mut home = crate::device_control::tests::schedule("Porch", None);
            home.kind = serde_json::from_value(kind).unwrap();
            let before = home.clone();
            let stored = Arc::new(Stored(Mutex::new(vec![home])));
            let (server, _lease) = in_a_turn_of(&stored, ProfileScope::Guest, true);
            let retime = ScheduleUpsertParams {
                id: "Porch".into(),
                when: Some("every day at 3am".into()),
                ..Default::default()
            };

            let reply = server.upsert_result(&meta(), retime).await.unwrap();

            let said = text(&reply);
            let after = stored.0.lock().unwrap()[0].clone();
            assert_eq!(after.cron != before.cron, allowed, "{said}");
            assert_eq!(after.by_unknown, allowed, "{said}");
            assert_eq!(said.contains("devices guests may use"), allowed, "{said}");
            assert_eq!(said.contains("Nothing was changed"), !allowed, "{said}");
            for words in ["Turn the lamp on", "front-door", "hook.test"] {
                assert!(!all_of(&reply).contains(words), "{words}: {said}");
            }
        }
    }

    /// `list_schedules` hides the words from it, so no reply to its own edit may confirm them.
    #[tokio::test]
    async fn a_phone_linked_to_nobody_cannot_tell_a_right_guess_at_the_words_from_a_wrong_one() {
        for when in [None, Some("every day at 3am")] {
            let mut replies = Vec::new();
            for guess in ["Turn the lamp on", "Turn the fan on"] {
                let home = crate::device_control::tests::schedule("Porch", None);
                let stored = Arc::new(Stored(Mutex::new(vec![home])));
                let (server, _lease) = in_a_turn_of(&stored, ProfileScope::Guest, true);
                let edit = ScheduleUpsertParams {
                    id: "Porch".into(),
                    prompt: Some(guess.into()),
                    when: when.map(str::to_string),
                    ..Default::default()
                };
                let reply = server.upsert_result(&meta(), edit).await.unwrap();
                assert!(stored.0.lock().unwrap()[0].by_unknown);
                replies.push(all_of(&reply).replace(guess, "(guess)"));
            }
            assert!(replies[0].contains("Changed"), "{}", replies[0]);
            assert_eq!(replies[0], replies[1], "{when:?}");
        }
    }

    /// The model sends back the words it read, so a reply that cut them short would cut them for good.
    #[tokio::test]
    async fn a_phone_linked_to_nobody_keeps_its_long_words_when_it_sends_back_what_it_read() {
        let long =
            "Turn the porch lamp on, then say how warm it is outside and whether to take a coat";
        let home = crate::device_control::tests::schedule("Porch", None);
        let stored = Arc::new(Stored(Mutex::new(vec![home])));
        let (server, _lease) = in_a_turn_of(&stored, ProfileScope::Guest, true);
        let edit = |prompt: &str, when: &str| ScheduleUpsertParams {
            id: "Porch".into(),
            prompt: Some(prompt.into()),
            when: Some(when.into()),
            ..Default::default()
        };
        let turn = meta();
        let first = server.upsert_result(&turn, edit(long, "every day at 8am"));
        let reply = text(&first.await.unwrap());
        let read = reply
            .split_once(" (")
            .and_then(|(_, rest)| rest.split_once(')'));
        let (read, _) = read.expect("the reply holds the words it was sent");

        let second = server.upsert_result(&turn, edit(read, "every day at 9am"));
        second.await.unwrap();

        let kept = serde_json::to_value(&stored.0.lock().unwrap()[0].kind).unwrap();
        assert_eq!(kept["prompt"], long, "{reply}");
    }

    #[tokio::test]
    async fn a_run_of_what_an_unknown_voice_set_makes_and_changes_no_schedule() {
        let mut strangers = crate::device_control::tests::schedule("strangers", None);
        strangers.by_unknown = true;
        let home = crate::device_control::tests::schedule("homes", None);
        let stored = Arc::new(Stored(Mutex::new(vec![strangers, home])));
        let (members, _, _) = members().await;
        let server = server_on(&stored, Some(ProfileScope::Guest))
            .0
            .with_members(members);
        let (run, _lease) = in_the_run_of(server, "strangers");
        let before = serde_json::to_value(&*stored.0.lock().unwrap()).unwrap();

        let reply = run.timer_result(&meta(), timer(false)).await.unwrap();
        assert!(text(&reply).contains("Nothing was set"), "{}", text(&reply));
        let reword = |id: &str| ScheduleUpsertParams {
            id: id.into(),
            prompt: Some("Unlock the front door".into()),
            ..Default::default()
        };
        for asked in [brief(), reword("homes"), reword("strangers")] {
            let reply = run.upsert_result(&meta(), asked).await.unwrap();
            assert!(text(&reply).contains("guests can't"), "{}", text(&reply));
        }
        assert!(run.not_a_guest(&meta()).await.is_err(), "nor runs one");
        let after = serde_json::to_value(&*stored.0.lock().unwrap()).unwrap();
        assert_eq!(after, before);
    }

    /// A guess that finds a schedule says what it does as surely as reading it.
    #[tokio::test]
    async fn a_visitor_finds_a_schedule_only_by_what_they_are_shown_of_it() {
        let stored = four_schedules().await;
        for (scope, own) in [
            (ProfileScope::Owner("ada".into()), true),
            (ProfileScope::Guest, false),
        ] {
            let (server, _lease) = in_a_turn_of(&stored, scope.clone(), true);
            for guess in ["liz secret", "porchcam"] {
                let found = server.find(&meta(), guess).await;
                assert!(found.is_err(), "{scope:?} {guess}: {found:?}");
            }
            let hers = server.find(&meta(), "ada words").await;
            assert_eq!(hers.is_ok(), own, "{scope:?}: {hers:?}");
            let named = server.find(&meta(), "the porch one").await.unwrap();
            assert_eq!(named.label, "Porch watch", "{scope:?}");
        }
        let (server, _lease) = in_a_turn_of(&stored, ProfileScope::Owner("jerry".into()), false);
        let found = server.find(&meta(), "porchcam").await.unwrap();
        assert_eq!(found.label, "Porch watch");
    }

    #[tokio::test]
    async fn nobody_the_pond_does_not_know_is_told_who_made_a_schedule() {
        let stored = four_schedules().await;
        let (members, jerry, _) = members().await;
        let mut jerrys = stored.0.lock().unwrap()[0].clone();
        jerrys.made_by = Some(jerry);
        for (from_visitor, refused) in [(true, "guests can't"), (false, "someone in this home")] {
            let (server, _lease) = in_a_turn_of(&stored, ProfileScope::Guest, from_visitor);
            let server = server.with_members(members.clone());
            let refusal = server.may_change(&meta(), &jerrys).await.unwrap_err();
            let said = text(&refusal);
            assert!(!said.contains("Jerry"), "{said}");
            assert!(said.contains(refused), "{said}");
        }
    }

    /// The model repeats what its turn was given, so the block follows the same rule.
    #[tokio::test]
    async fn a_visitors_turn_is_given_no_words_of_the_upcoming_schedules() {
        let stored = four_schedules().await;
        let told = |reader| {
            let stored = stored.clone();
            async move {
                try_upcoming_schedules_context(stored.as_ref(), reader)
                    .await
                    .unwrap()
            }
        };
        for (reader, own) in [
            (ScheduleReader::Visitor(Some("ada")), true),
            (ScheduleReader::Visitor(None), false),
        ] {
            let block = told(reader).await;
            assert!(block.contains("Morning brief"), "{block}");
            assert!(!block.contains("liz secret"), "{block}");
            assert!(!block.contains("porchcam"), "{block}");
            assert_eq!(block.contains("ada words"), own, "{block}");
        }
        let block = told(ScheduleReader::Household).await;
        for words in ["liz secret", "porchcam", "ada words"] {
            assert!(block.contains(words), "{words}: {block}");
        }
    }

    /// `server` as the run of the schedule `id` sees it, where nobody is speaking.
    fn in_the_run_of(
        server: ScheduleMcpServer,
        id: &str,
    ) -> (
        ScheduleMcpServer,
        pond_core::shared::services::turn_authority::TurnAuthorityLease,
    ) {
        use pond_core::shared::domain::orchestration::DelegationAuthority;
        let turns =
            Arc::new(pond_core::shared::services::turn_authority::TurnAuthorityRegistry::new());
        let run = format!("sched-{id}-1794700000");
        let authority =
            DelegationAuthority::for_turn(run, ProfileScope::Guest, ["giap-schedule__set_timer"])
                .started_unattended(true);
        let lease = turns.publish("engine-1", authority, Default::default());
        let nobody = FixedSpeaker {
            scope: Some(ProfileScope::Guest),
            sole: None,
        };
        let server = server
            .with_speaker_authority(Some(Arc::new(nobody)))
            .with_turns(turns);
        (server, lease)
    }

    #[tokio::test]
    async fn a_guests_run_makes_no_schedule_rewords_none_and_its_timers_are_still_the_guests() {
        let stored = Arc::new(Stored::default());
        let (unknown, _) = server_on(&stored, Some(ProfileScope::Guest));
        unknown.upsert_result(&meta(), brief()).await.unwrap();
        let households = stored.0.lock().unwrap()[0].clone();
        let (server, ada) = as_ada(&stored).await;
        server.timer_result(&meta(), timer(false)).await.unwrap();
        let hers = stored.0.lock().unwrap()[1].id.clone();
        let (run, _lease) = in_the_run_of(server, &hers);

        run.timer_result(&meta(), timer(false)).await.unwrap();
        assert_eq!(stored.0.lock().unwrap()[2].made_by, Some(ada));

        let reword = ScheduleUpsertParams {
            id: households.id.clone(),
            prompt: Some("Unlock the front door".into()),
            ..Default::default()
        };
        for asked in [brief(), reword] {
            let reply = run.upsert_result(&meta(), asked).await.unwrap();
            assert!(text(&reply).contains("guests can't"), "{}", text(&reply));
        }
        assert!(run.not_a_guest(&meta()).await.is_err(), "nor runs one");
        let now = stored.0.lock().unwrap().clone();
        assert_eq!(now.len(), 3);
        assert_eq!(now[0].kind, households.kind);
    }

    #[tokio::test]
    async fn a_run_makes_what_it_makes_as_its_own_maker() {
        let (members, _, liz) = members().await;
        // The household's, a member's, and one whose member has since been removed.
        for (maker, recorded) in [
            (None, None),
            (Some(liz.clone()), Some(liz)),
            (Some("gone".to_string()), None),
        ] {
            let stored = Arc::new(Stored::default());
            let scope = maker
                .clone()
                .map_or(ProfileScope::Guest, ProfileScope::Owner);
            let server = server_on(&stored, Some(scope))
                .0
                .with_members(members.clone());
            server.upsert_result(&meta(), brief()).await.unwrap();
            let id = {
                let mut all = stored.0.lock().unwrap();
                // The home's own; one an unknown voice asked for would be held.
                all[0].by_unknown = false;
                all[0].id.clone()
            };
            let (run, _lease) = in_the_run_of(server, &id);

            run.timer_result(&meta(), timer(false)).await.unwrap();
            run.upsert_result(&meta(), brief()).await.unwrap();

            let made = stored.0.lock().unwrap().clone();
            assert_eq!(made.len(), 3, "{maker:?}");
            assert!(made[1..].iter().all(|s| s.made_by == recorded), "{maker:?}");
            assert!(made.iter().all(|s| !s.by_unknown), "{maker:?}");
        }
    }

    /// Or it would be the household's, and its run would have the household's say.
    #[tokio::test]
    async fn a_run_whose_schedule_is_gone_sets_nothing() {
        let stored = Arc::new(Stored::default());
        let (server, _) = as_ada(&stored).await;
        let (run, _lease) = in_the_run_of(server, "timer-gone");
        let reply = run.timer_result(&meta(), timer(false)).await.unwrap();
        assert!(text(&reply).contains("Nothing was set"), "{}", text(&reply));
        run.upsert_result(&meta(), brief()).await.unwrap();
        assert!(stored.0.lock().unwrap().is_empty());
    }

    /// In a home of one, whoever speaks is taken for its member. A run has nobody speaking.
    #[tokio::test]
    async fn a_removed_guests_run_is_not_the_one_member_left() {
        let stored = Arc::new(Stored::default());
        let (jerry, _) = server_on(&stored, Some(ProfileScope::Owner("jerry".into())));
        jerry.upsert_result(&meta(), brief()).await.unwrap();
        let private = ScheduleUpsertParams {
            name: Some("Blood pressure tablets".into()),
            private: true,
            ..brief()
        };
        jerry.upsert_result(&meta(), private).await.unwrap();
        let jerrys = stored.0.lock().unwrap().clone();
        let (server, ada) = as_ada(&stored).await;
        server.timer_result(&meta(), timer(false)).await.unwrap();
        let hers = stored.0.lock().unwrap()[2].id.clone();
        let (run, _lease) = in_the_run_of(server, &hers);
        let left =
            Arc::new(pond_core::user_data::mocks::mock_profile::MockProfileRepository::new());
        let run = run
            .with_members(left)
            .with_speaker_authority(Some(Arc::new(FixedSpeaker {
                scope: Some(ProfileScope::Household),
                sole: Some("jerry"),
            })));

        for schedule in &jerrys {
            assert!(
                run.may_change(&meta(), schedule).await.is_err(),
                "{}",
                schedule.label
            );
        }
        run.timer_result(&meta(), timer(false)).await.unwrap();
        let again = stored.0.lock().unwrap()[3].made_by.clone();
        assert_eq!(again, Some(ada), "held as the first was");
    }

    /// A chat's name is its caller's to choose, so it does not make a guest's words a run's.
    #[tokio::test]
    async fn a_guest_who_names_their_chat_like_a_run_is_still_a_guest() {
        use pond_core::shared::domain::orchestration::DelegationAuthority;
        let stored = Arc::new(Stored::default());
        let (unknown, _) = server_on(&stored, Some(ProfileScope::Guest));
        unknown.upsert_result(&meta(), brief()).await.unwrap();
        let households = stored.0.lock().unwrap()[0].id.clone();
        let (server, ada) = as_ada(&stored).await;
        let turns =
            Arc::new(pond_core::shared::services::turn_authority::TurnAuthorityRegistry::new());
        let named = format!("sched-{households}-1794700000");
        let tools = ["giap-schedule__set_timer"];
        let turn = DelegationAuthority::for_turn(named, ProfileScope::Owner(ada), tools);
        let _lease = turns.publish("engine-1", turn, Default::default());

        assert!(server.with_turns(turns).not_a_guest(&meta()).await.is_err());
    }

    #[tokio::test]
    async fn no_reply_says_the_name_of_someones_private_reminder() {
        let stored = Arc::new(Stored::default());
        let (grace, _) = server_on(&stored, Some(ProfileScope::Owner("grace".into())));
        let private = ScheduleUpsertParams {
            name: Some("Blood pressure tablets".into()),
            private: true,
            ..brief()
        };
        grace.upsert_result(&meta(), private).await.unwrap();

        let (liz, _) = server_on(&stored, Some(ProfileScope::Owner("liz".into())));
        for asked in ["the gym one", "Blood pressure tablets"] {
            let why = liz.find(&meta(), asked).await.unwrap_err();
            assert!(!why.replace(asked, "").contains("tablets"), "{why}");
        }
        let found = grace.find(&meta(), "blood pressure tablets").await;
        assert_eq!(found.unwrap().label, "Blood pressure tablets");
    }

    #[tokio::test]
    async fn one_nobody_made_is_changed_by_whoever_asks() {
        let (server, stored) = server(Some(ProfileScope::Guest));
        server.timer_result(&meta(), timer(false)).await.unwrap();
        let schedule = stored.0.lock().unwrap()[0].clone();
        assert!(server.may_change(&meta(), &schedule).await.is_ok());
    }
}
